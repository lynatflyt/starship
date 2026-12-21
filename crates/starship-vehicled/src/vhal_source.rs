use crate::{
    ipc::Endpoint,
    outbound::{Pending, SessionQueue},
    source::{SourceEvent, SourceFuture, VehicleSource},
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use starship_protocol::{
    protostar::{Adapter, Encoding, Manifest, Signal, SignalKind, WriteMode},
    vehicle_ipc::{Action, CommandStatus},
    vehicle_signals::{area, AccessMode, PropertyKey, PropertyValueKind, VehicleProperty},
    vhal_wire::{
        checked_length, decode, encode, VhalClientMessage, VhalPropConfig, VhalPropStatus,
        VhalPropValue, VhalServerMessage, VhalStatusCode,
    },
};
use std::{
    collections::BTreeMap,
    io,
    pin::Pin,
    task::{Context as TaskContext, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::{TcpStream, UnixStream},
    sync::mpsc,
    time::{interval, sleep, timeout, Duration, Instant, MissedTickBehavior},
};

const IO_TIMEOUT: Duration = Duration::from_secs(2);
const LINK_TIMEOUT: Duration = Duration::from_secs(3);
const REAP_INTERVAL: Duration = Duration::from_millis(100);
const RETRY_INTERVAL: Duration = Duration::from_millis(250);
const DEFAULT_CONTINUOUS_STALE_MS: u32 = 1500;
const MAX_PENDING_SETS: usize = 8;

/// VHAL-compatible vehicle source bridging AOSP-modeled `VehiclePropConfig` / `VehiclePropValue`
/// streams over Unix domain sockets or TCP into `starship-vehicled`.
pub struct VhalSource {
    endpoint: Option<Endpoint>,
    profile: Option<String>,
}

impl VhalSource {
    pub fn new(endpoint: Option<Endpoint>, profile: Option<String>) -> Self {
        Self { endpoint, profile }
    }
}

impl VehicleSource for VhalSource {
    fn name(&self) -> &'static str {
        "vhal"
    }

    fn run<'a>(
        &'a mut self,
        events: mpsc::Sender<SourceEvent>,
        commands: &'a mut SessionQueue,
    ) -> SourceFuture<'a> {
        Box::pin(async move {
            let Some(endpoint) = self.endpoint.as_ref() else {
                eprintln!("VHAL bridge endpoint is not configured");
                return std::future::pending().await;
            };
            run_endpoint(endpoint, self.profile.as_deref(), &events, commands).await
        })
    }
}

enum BridgeStream {
    Unix(UnixStream),
    Tcp(TcpStream),
}

impl AsyncRead for BridgeStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Unix(inner) => Pin::new(inner).poll_read(cx, buf),
            Self::Tcp(inner) => Pin::new(inner).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for BridgeStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Unix(inner) => Pin::new(inner).poll_write(cx, buf),
            Self::Tcp(inner) => Pin::new(inner).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Unix(inner) => Pin::new(inner).poll_flush(cx),
            Self::Tcp(inner) => Pin::new(inner).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Unix(inner) => Pin::new(inner).poll_shutdown(cx),
            Self::Tcp(inner) => Pin::new(inner).poll_shutdown(cx),
        }
    }
}

async fn connect_bridge(endpoint: &Endpoint) -> io::Result<BridgeStream> {
    match endpoint {
        Endpoint::Unix(path) => Ok(BridgeStream::Unix(UnixStream::connect(path).await?)),
        Endpoint::Tcp(addr) => {
            let stream = TcpStream::connect(addr).await?;
            let _ = stream.set_nodelay(true);
            Ok(BridgeStream::Tcp(stream))
        }
    }
}

async fn write_client_msg(stream: &mut BridgeStream, msg: &VhalClientMessage) -> io::Result<()> {
    let frame = encode(msg)?;
    timeout(IO_TIMEOUT, stream.write_all(&frame))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "VHAL write timed out"))?
}

/// Cancel-safe length-prefixed VHAL frame reader.
///
/// Preserves partial header and payload progress across `tokio::select!` cancellations so
/// interleaved outbound commands or periodic ticks never corrupt framing on fragmented TCP
/// or Unix streams.
#[derive(Default)]
struct VhalFrameReader {
    header: [u8; 4],
    header_read: usize,
    payload: Vec<u8>,
    payload_read: usize,
}

impl VhalFrameReader {
    async fn read_next<R: AsyncRead + Unpin>(
        &mut self,
        reader: &mut R,
    ) -> io::Result<VhalServerMessage> {
        while self.header_read < self.header.len() {
            let n = reader.read(&mut self.header[self.header_read..]).await?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "VHAL bridge stream closed",
                ));
            }
            self.header_read += n;
            if self.header_read == self.header.len() {
                let len = checked_length(u32::from_be_bytes(self.header))?;
                self.payload.resize(len, 0);
                self.payload_read = 0;
            }
        }
        while self.payload_read < self.payload.len() {
            let n = reader.read(&mut self.payload[self.payload_read..]).await?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "VHAL bridge stream closed mid-frame",
                ));
            }
            self.payload_read += n;
        }
        let result = decode(&self.payload);
        self.header_read = 0;
        self.payload.clear();
        self.payload_read = 0;
        result
    }
}

async fn run_endpoint(
    endpoint: &Endpoint,
    profile: Option<&str>,
    events: &mpsc::Sender<SourceEvent>,
    commands: &mut SessionQueue,
) -> Result<()> {
    let mut last_error: Option<String> = None;
    loop {
        match timeout(IO_TIMEOUT, connect_bridge(endpoint)).await {
            Ok(Ok(stream)) => {
                last_error = None;
                let result = serve_session(stream, profile, events, commands).await;
                commands.clear();
                let _ = events.send(SourceEvent::Disconnected).await;
                if let Err(error) = result {
                    eprintln!("VHAL bridge disconnected: {error:#}");
                }
            }
            Ok(Err(error))
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) =>
            {
                last_error = None;
            }
            Ok(Err(error)) => {
                let message = error.to_string();
                if last_error.as_deref() != Some(message.as_str()) {
                    eprintln!("VHAL bridge unavailable at {endpoint:?}: {message}");
                    last_error = Some(message);
                }
            }
            Err(_) => {
                let message = "connection timed out".to_owned();
                if last_error.as_deref() != Some(message.as_str()) {
                    eprintln!("VHAL bridge unavailable at {endpoint:?}: {message}");
                    last_error = Some(message);
                }
            }
        }
        sleep(RETRY_INTERVAL).await;
    }
}

#[derive(Clone, Debug)]
struct PropertyBinding {
    wire_name: String,
    key: PropertyKey,
    source_unit: Option<String>,
    stale_after_ms: Option<u32>,
}

#[derive(Default)]
struct VhalSession {
    configured: bool,
    source_ready: bool,
    write_enabled: bool,
    bindings: BTreeMap<PropertyKey, PropertyBinding>,
    hvac_write_area: Option<u32>,
    next_request_id: u64,
    pending_sets: BTreeMap<u64, Pending>,
}

impl VhalSession {
    fn configure(
        &mut self,
        adapter_name: String,
        profile: String,
        firmware_version: String,
        write_mode: WriteMode,
        properties: Vec<VhalPropConfig>,
        expected_profile: Option<&str>,
    ) -> Result<Manifest> {
        ensure!(
            expected_profile.is_none_or(|expected| expected == profile),
            "unexpected VHAL adapter profile"
        );
        let mut signals = BTreeMap::new();
        let mut next_id: u16 = 1;
        self.bindings.clear();
        self.hvac_write_area = None;
        self.write_enabled = write_mode == WriteMode::Enabled;

        for cfg in properties {
            let Some(property) = VehicleProperty::from_aosp_id(cfg.prop) else {
                continue;
            };
            let spec = property.spec();
            let areas: Vec<u32> = if cfg.area_ids.is_empty() {
                if property.area_type() == starship_protocol::vehicle_signals::VehicleAreaType::Global {
                    vec![area::GLOBAL]
                } else {
                    continue;
                }
            } else {
                cfg.area_ids
            };
            let access = cfg
                .access
                .as_deref()
                .and_then(AccessMode::from_str)
                .unwrap_or(spec.access);
            let stale_after_ms = match cfg.stale_after_ms {
                Some(0) => bail!("invalid zero stale_after_ms for {}", spec.name),
                Some(ms) => Some(ms),
                None if spec.requires_freshness => Some(DEFAULT_CONTINUOUS_STALE_MS),
                None => None,
            };

            for area_id in areas {
                let key = PropertyKey::new(property, area_id);
                if !key.is_valid() {
                    continue;
                }
                let wire_name = key.wire_name();
                let signal = manifest_signal_for_property(next_id, property, stale_after_ms);
                next_id = next_id
                    .checked_add(1)
                    .context("too many VHAL properties advertised")?;
                signals.insert(wire_name.clone(), signal);
                let writable = self.write_enabled && access.allows_write();
                if property == VehicleProperty::HvacTemperatureSet
                    && writable
                    && self.hvac_write_area.is_none()
                {
                    self.hvac_write_area = Some(area_id);
                }
                self.bindings.insert(
                    key,
                    PropertyBinding {
                        wire_name,
                        key,
                        source_unit: cfg.unit.clone(),
                        stale_after_ms,
                    },
                );
            }
        }

        self.configured = true;
        self.source_ready = false;
        eprintln!("VHAL bridge connected: {adapter_name}");
        Ok(Manifest {
            protocol_version: "1.0".to_owned(),
            adapter: Adapter {
                name: adapter_name,
                profile,
                firmware_version,
            },
            write_mode,
            signals,
            commands: BTreeMap::new(),
        })
    }

    fn translate_value(&self, raw: VhalPropValue) -> Option<SourceEvent> {
        let property = VehicleProperty::from_aosp_id(raw.prop)?;
        let key = PropertyKey::new(property, raw.area_id);
        let binding = self.bindings.get(&key)?;
        if raw.status != VhalPropStatus::Available {
            return Some(SourceEvent::ClearObservation {
                name: binding.wire_name.clone(),
            });
        }
        let value = decode_vhal_prop_value(property, binding.source_unit.as_deref(), &raw)?;
        Some(SourceEvent::Observation {
            name: binding.wire_name.clone(),
            key: Some(binding.key),
            value,
            stale_after_ms: binding.stale_after_ms,
        })
    }

    fn clear_pending(&mut self) {
        for (_, pending) in std::mem::take(&mut self.pending_sets) {
            pending.finish(CommandStatus::Unavailable);
        }
    }

    fn reap_expired_pending(&mut self) {
        let expired_ids: Vec<u64> = self
            .pending_sets
            .iter()
            .filter_map(|(&id, pending)| (!pending.is_live()).then_some(id))
            .collect();
        for id in expired_ids {
            if let Some(pending) = self.pending_sets.remove(&id) {
                pending.finish(CommandStatus::Expired);
            }
        }
    }

    fn complete_set(&mut self, request_id: u64, status: VhalStatusCode) {
        if let Some(pending) = self.pending_sets.remove(&request_id) {
            let mapped = match status {
                VhalStatusCode::Ok => CommandStatus::Accepted,
                VhalStatusCode::TryAgain => CommandStatus::Busy,
                VhalStatusCode::AccessDenied => CommandStatus::Denied,
                VhalStatusCode::NotAvailable | VhalStatusCode::InternalError => {
                    CommandStatus::Unavailable
                }
                VhalStatusCode::InvalidArg => CommandStatus::Unsupported,
            };
            pending.finish(mapped);
        }
    }
}

fn manifest_signal_for_property(
    id: u16,
    property: VehicleProperty,
    stale_after_ms: Option<u32>,
) -> Signal {
    let spec = property.spec();
    let (kind, encoding) = match spec.value_kind {
        PropertyValueKind::Boolean => (SignalKind::Boolean, Encoding::Bool),
        PropertyValueKind::Integer => (SignalKind::Integer, Encoding::I32),
        PropertyValueKind::Number => (SignalKind::Number, Encoding::I32),
    };
    Signal {
        id,
        kind,
        encoding,
        scale: None,
        unit: spec.unit.map(str::to_owned),
        stale_after_ms,
    }
}

fn decode_vhal_prop_value(
    property: VehicleProperty,
    source_unit: Option<&str>,
    raw: &VhalPropValue,
) -> Option<Value> {
    match property {
        VehicleProperty::PerfVehicleSpeed => {
            let speed = raw
                .float_values
                .first()
                .map(|&v| f64::from(v))
                .or_else(|| raw.int32_values.first().map(|&v| f64::from(v)))?;
            let kmh = if source_unit == Some("m/s") {
                speed * 3.6
            } else {
                speed
            };
            serde_json::Number::from_f64(kmh).map(Value::Number)
        }
        VehicleProperty::EngineRpm => {
            let rpm = if let Some(&v) = raw.int32_values.first() {
                u64::try_from(v).ok()?
            } else if let Some(&v) = raw.float_values.first() {
                if !v.is_finite() || v < 0.0 {
                    return None;
                }
                v.round() as u64
            } else {
                return None;
            };
            Some(Value::from(rpm))
        }
        VehicleProperty::DoorPos
        | VehicleProperty::DoorLock
        | VehicleProperty::HazardLightsState => {
            let flag = raw
                .bool_value
                .or_else(|| raw.int32_values.first().map(|&v| v != 0))?;
            Some(Value::Bool(flag))
        }
        VehicleProperty::GearSelection
        | VehicleProperty::TurnSignalState
        | VehicleProperty::HeadlightsState => {
            let val = *raw.int32_values.first()?;
            Some(Value::from(val))
        }
        VehicleProperty::FuelLevel
        | VehicleProperty::EvBatteryLevel
        | VehicleProperty::HvacTemperatureSet
        | VehicleProperty::TirePressure => {
            let val = raw
                .float_values
                .first()
                .map(|&v| f64::from(v))
                .or_else(|| raw.int32_values.first().map(|&v| f64::from(v)))?;
            serde_json::Number::from_f64(val).map(Value::Number)
        }
    }
}

async fn serve_session(
    mut stream: BridgeStream,
    profile: Option<&str>,
    events: &mpsc::Sender<SourceEvent>,
    commands: &mut SessionQueue,
) -> Result<()> {
    write_client_msg(
        &mut stream,
        &VhalClientMessage::Subscribe {
            properties: Vec::new(),
        },
    )
    .await
    .context("send VHAL subscribe")?;

    let mut session = VhalSession::default();
    let mut frame_reader = VhalFrameReader::default();
    let mut link_deadline = Instant::now() + LINK_TIMEOUT;
    let mut reap_tick = interval(REAP_INTERVAL);
    reap_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            Some(command) = commands.recv() => {
                session.reap_expired_pending();
                if !command.is_live() {
                    command.finish(CommandStatus::Expired);
                    continue;
                }
                match command.action() {
                    Action::SetCabinTemperature { tenths_celsius } => {
                        if let Some(area_id) = session.hvac_write_area {
                            if session.pending_sets.len() >= MAX_PENDING_SETS {
                                command.finish(CommandStatus::Busy);
                                continue;
                            }
                            session.next_request_id = session.next_request_id.wrapping_add(1);
                            let request_id = session.next_request_id;
                            let msg = VhalClientMessage::SetValue {
                                request_id,
                                value: VhalPropValue {
                                    prop: VehicleProperty::HvacTemperatureSet.aosp_id(),
                                    area_id,
                                    timestamp_ns: 0,
                                    status: VhalPropStatus::Available,
                                    float_values: vec![f32::from(*tenths_celsius) / 10.0],
                                    ..VhalPropValue::default()
                                },
                            };
                            if let Err(error) = write_client_msg(&mut stream, &msg).await {
                                command.finish(CommandStatus::Unavailable);
                                session.clear_pending();
                                return Err(error).context("send VHAL set_value");
                            }
                            session.pending_sets.insert(request_id, command);
                        } else {
                            command.dispatch(|_| CommandStatus::Unsupported);
                        }
                    }
                }
            }
            _ = reap_tick.tick() => {
                session.reap_expired_pending();
                if Instant::now() >= link_deadline {
                    session.clear_pending();
                    bail!("VHAL bridge timed out");
                }
            }
            msg = frame_reader.read_next(&mut stream) => {
                let msg = match msg {
                    Ok(msg) => {
                        link_deadline = Instant::now() + LINK_TIMEOUT;
                        msg
                    }
                    Err(err) => {
                        session.clear_pending();
                        return Err(err).context("read VHAL bridge message");
                    }
                };
                match msg {
                    VhalServerMessage::Config {
                        adapter_name,
                        profile: adapter_profile,
                        firmware_version,
                        write_mode,
                        properties,
                    } => {
                        let manifest = session.configure(
                            adapter_name,
                            adapter_profile,
                            firmware_version,
                            write_mode,
                            properties,
                            profile,
                        )?;
                        commands.clear();
                        session.clear_pending();
                        if events.send(SourceEvent::Connected(manifest)).await.is_err() {
                            return Ok(());
                        }
                    }
                    VhalServerMessage::SourceStatus { ready } => {
                        ensure!(session.configured, "VHAL source_status before config");
                        let changed = session.source_ready != ready;
                        session.source_ready = ready;
                        if ready {
                            commands.open();
                        } else {
                            commands.clear();
                            session.clear_pending();
                        }
                        if changed && events.send(SourceEvent::SourceStatus { ready }).await.is_err() {
                            return Ok(());
                        }
                    }
                    VhalServerMessage::PropertyEvent { values } => {
                        ensure!(session.configured, "VHAL property_event before config");
                        ensure!(
                            session.source_ready,
                            "VHAL property_event while source is unavailable"
                        );
                        for value in values {
                            if let Some(event) = session.translate_value(value) {
                                if events.send(event).await.is_err() {
                                    return Ok(());
                                }
                            }
                        }
                    }
                    VhalServerMessage::Heartbeat => {}
                    VhalServerMessage::SetResult { request_id, status } => {
                        session.complete_set(request_id, status);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{cluster::run_source, outbound};
    use starship_protocol::{
        protostar::{Reading, Snapshot},
        vehicle_ipc::State,
        vehicle_signals::{ChassisSignal, VehicleSignal, VehicleValue},
    };
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    use tokio::{
        io::{duplex, AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        sync::{oneshot, watch},
    };

    #[tokio::test]
    async fn frame_reader_is_cancel_safe_across_header_and_payload_fragments() {
        let expected = VhalServerMessage::PropertyEvent {
            values: vec![VhalPropValue {
                prop: VehicleProperty::PerfVehicleSpeed.aosp_id(),
                area_id: area::GLOBAL,
                timestamp_ns: 999,
                status: VhalPropStatus::Available,
                float_values: vec![64.5],
                ..VhalPropValue::default()
            }],
        };
        let encoded = encode(&expected).unwrap();
        let (mut server, mut client) = duplex(4096);
        let mut reader = VhalFrameReader::default();

        // Feed the first 2 bytes of the 4-byte length header, interrupt read_next mid-header.
        server.write_all(&encoded[..2]).await.unwrap();
        let (wake_tx, wake_rx) = oneshot::channel::<()>();
        let _ = wake_tx.send(());
        tokio::select! {
            biased;
            _ = wake_rx => {}
            res = reader.read_next(&mut client) => panic!("unexpected completion: {res:?}"),
        }
        // Now read the partial header bytes and cancel again before the rest arrives.
        let (tx1, rx1) = oneshot::channel::<()>();
        tokio::spawn(async move {
            sleep(Duration::from_millis(20)).await;
            let _ = tx1.send(());
        });
        tokio::select! {
            _ = rx1 => {}
            res = reader.read_next(&mut client) => panic!("unexpected completion mid-header: {res:?}"),
        }
        assert_eq!(reader.header_read, 2);

        // Feed remaining header bytes + 10 bytes of JSON payload, interrupt mid-payload.
        server.write_all(&encoded[2..14]).await.unwrap();
        let (tx2, rx2) = oneshot::channel::<()>();
        tokio::spawn(async move {
            sleep(Duration::from_millis(20)).await;
            let _ = tx2.send(());
        });
        tokio::select! {
            _ = rx2 => {}
            res = reader.read_next(&mut client) => panic!("unexpected completion mid-payload: {res:?}"),
        }
        assert_eq!(reader.header_read, 4);
        assert_eq!(reader.payload_read, 10);

        // Feed the remaining payload bytes and verify exact decode + state reset.
        server.write_all(&encoded[14..]).await.unwrap();
        let decoded = reader.read_next(&mut client).await.unwrap();
        assert_eq!(decoded, expected);
        assert_eq!(reader.header_read, 0);
        assert_eq!(reader.payload_read, 0);
        assert!(reader.payload.is_empty());
    }

    #[tokio::test]
    async fn fragmented_vhal_frames_interleaved_with_commands_never_corrupt_framing() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let (mid_header_ready_tx, mid_header_ready_rx) = oneshot::channel::<()>();
        let (mid_payload_ready_tx, mid_payload_ready_rx) = oneshot::channel::<()>();

        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut hdr = [0u8; 4];
            stream.read_exact(&mut hdr).await.unwrap();
            let len = checked_length(u32::from_be_bytes(hdr)).unwrap();
            let mut body = vec![0u8; len];
            stream.read_exact(&mut body).await.unwrap();
            let _: VhalClientMessage = decode(&body).unwrap();

            let cfg = VhalServerMessage::Config {
                adapter_name: "Frag VHAL".to_owned(),
                profile: "vhal.frag".to_owned(),
                firmware_version: "1.0".to_owned(),
                write_mode: WriteMode::Enabled,
                properties: vec![
                    VhalPropConfig {
                        prop: VehicleProperty::PerfVehicleSpeed.aosp_id(),
                        area_ids: vec![area::GLOBAL],
                        access: None,
                        change_mode: None,
                        unit: Some("km/h".to_owned()),
                        stale_after_ms: Some(2000),
                    },
                    VhalPropConfig {
                        prop: VehicleProperty::HvacTemperatureSet.aosp_id(),
                        area_ids: vec![area::SEAT_ROW_1_LEFT],
                        access: None,
                        change_mode: None,
                        unit: Some("°C".to_owned()),
                        stale_after_ms: None,
                    },
                ],
            };
            stream.write_all(&encode(&cfg).unwrap()).await.unwrap();
            stream
                .write_all(&encode(&VhalServerMessage::SourceStatus { ready: true }).unwrap())
                .await
                .unwrap();

            // Fragment a PropertyEvent across 3 writes and receive commands in between!
            let prop_frame = encode(&VhalServerMessage::PropertyEvent {
                values: vec![VhalPropValue {
                    prop: VehicleProperty::PerfVehicleSpeed.aosp_id(),
                    area_id: area::GLOBAL,
                    status: VhalPropStatus::Available,
                    float_values: vec![88.0],
                    ..VhalPropValue::default()
                }],
            })
            .unwrap();

            // 1. Write only first 2 bytes of the 4-byte length prefix.
            stream.write_all(&prop_frame[..2]).await.unwrap();
            stream.flush().await.unwrap();
            let _ = mid_header_ready_tx.send(());

            // Read command #1 while client's frame reader is parked mid-header.
            stream.read_exact(&mut hdr).await.unwrap();
            let len = checked_length(u32::from_be_bytes(hdr)).unwrap();
            let mut body = vec![0u8; len];
            stream.read_exact(&mut body).await.unwrap();
            let VhalClientMessage::SetValue {
                request_id: req1, ..
            } = decode(&body).unwrap()
            else {
                panic!("expected first SetValue");
            };

            // 2. Write remaining 2 header bytes + half of the JSON payload.
            let split = 4 + (prop_frame.len() - 4) / 2;
            stream.write_all(&prop_frame[2..split]).await.unwrap();
            stream.flush().await.unwrap();
            let _ = mid_payload_ready_tx.send(());

            // Read command #2 while client's frame reader is parked mid-payload.
            stream.read_exact(&mut hdr).await.unwrap();
            let len = checked_length(u32::from_be_bytes(hdr)).unwrap();
            let mut body = vec![0u8; len];
            stream.read_exact(&mut body).await.unwrap();
            let VhalClientMessage::SetValue {
                request_id: req2, ..
            } = decode(&body).unwrap()
            else {
                panic!("expected second SetValue");
            };

            // 3. Finish sending the fragmented PropertyEvent and reply to both commands.
            stream.write_all(&prop_frame[split..]).await.unwrap();
            for req_id in [req1, req2] {
                stream
                    .write_all(
                        &encode(&VhalServerMessage::SetResult {
                            request_id: req_id,
                            status: VhalStatusCode::Ok,
                        })
                        .unwrap(),
                    )
                    .await
                    .unwrap();
            }
            stream.flush().await.unwrap();

            loop {
                sleep(Duration::from_millis(200)).await;
                if stream
                    .write_all(&encode(&VhalServerMessage::Heartbeat).unwrap())
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });

        let (state_tx, state_rx) = watch::channel(State::from(&Snapshot::default()));
        let (queue, mut commands) = outbound::channel();
        let mut source = VhalSource::new(Some(Endpoint::Tcp(addr)), None);
        let source_task = tokio::spawn({
            let tx = state_tx.clone();
            async move { run_source(&mut source, &tx, &mut commands).await }
        });

        // Wait until the first 2 header bytes have been written.
        mid_header_ready_rx.await.unwrap();
        // Give VhalSource a moment to read those 2 bytes and park mid-header.
        sleep(Duration::from_millis(25)).await;
        let cmd1 = tokio::spawn({
            let q = queue.clone();
            async move { q.submit(Action::SetCabinTemperature { tenths_celsius: 210 }).await }
        });

        // Wait until mid-payload bytes have been written, then dispatch command #2.
        mid_payload_ready_rx.await.unwrap();
        sleep(Duration::from_millis(25)).await;
        let cmd2 = tokio::spawn({
            let q = queue.clone();
            async move { q.submit(Action::SetCabinTemperature { tenths_celsius: 225 }).await }
        });

        assert_eq!(cmd1.await.unwrap(), CommandStatus::Accepted);
        assert_eq!(cmd2.await.unwrap(), CommandStatus::Accepted);

        // Verify the fragmented PropertyEvent decoded intact with zero corruption!
        for _ in 0..40 {
            if state_rx
                .borrow()
                .reading(VehicleSignal::Chassis(ChassisSignal::Speed))
                == Some(Reading::Current(VehicleValue::SpeedKmh(88.0)))
            {
                break;
            }
            sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(
            state_rx
                .borrow()
                .reading(VehicleSignal::Chassis(ChassisSignal::Speed)),
            Some(Reading::Current(VehicleValue::SpeedKmh(88.0)))
        );

        source_task.abort();
        server.abort();
    }

    #[tokio::test]
    async fn vhal_source_bounds_inflight_and_reaps_expired_pending_sets() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let reply_enabled = Arc::new(AtomicBool::new(false));

        let server = tokio::spawn({
            let reply_enabled = reply_enabled.clone();
            async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut hdr = [0u8; 4];
                stream.read_exact(&mut hdr).await.unwrap();
                let len = checked_length(u32::from_be_bytes(hdr)).unwrap();
                let mut body = vec![0u8; len];
                stream.read_exact(&mut body).await.unwrap();
                let _: VhalClientMessage = decode(&body).unwrap();

                let cfg = VhalServerMessage::Config {
                    adapter_name: "Silent Set VHAL".to_owned(),
                    profile: "vhal.silent".to_owned(),
                    firmware_version: "1.0".to_owned(),
                    write_mode: WriteMode::Enabled,
                    properties: vec![VhalPropConfig {
                        prop: VehicleProperty::HvacTemperatureSet.aosp_id(),
                        area_ids: vec![area::SEAT_ROW_1_LEFT],
                        access: None,
                        change_mode: None,
                        unit: Some("°C".to_owned()),
                        stale_after_ms: None,
                    }],
                };
                stream.write_all(&encode(&cfg).unwrap()).await.unwrap();
                stream
                    .write_all(&encode(&VhalServerMessage::SourceStatus { ready: true }).unwrap())
                    .await
                    .unwrap();

                let mut hb = interval(Duration::from_millis(100));
                let mut buf = [0u8; 4];
                let mut got = 0usize;
                loop {
                    tokio::select! {
                        _ = hb.tick() => {
                            if stream.write_all(&encode(&VhalServerMessage::Heartbeat).unwrap()).await.is_err() {
                                break;
                            }
                        }
                        res = stream.read(&mut buf[got..]) => {
                            let n = match res {
                                Ok(0) | Err(_) => break,
                                Ok(n) => n,
                            };
                            got += n;
                            if got == 4 {
                                let len = checked_length(u32::from_be_bytes(buf)).unwrap();
                                let mut body = vec![0u8; len];
                                if stream.read_exact(&mut body).await.is_err() {
                                    break;
                                }
                                got = 0;
                                if let Ok(VhalClientMessage::SetValue { request_id, .. }) = decode(&body) {
                                    if reply_enabled.load(Ordering::SeqCst) {
                                        let _ = stream.write_all(
                                            &encode(&VhalServerMessage::SetResult {
                                                request_id,
                                                status: VhalStatusCode::Ok,
                                            })
                                            .unwrap(),
                                        ).await;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });

        let (state_tx, state_rx) = watch::channel(State::from(&Snapshot::default()));
        let (queue, mut commands) = outbound::channel();
        let mut source = VhalSource::new(Some(Endpoint::Tcp(addr)), None);
        let source_task = tokio::spawn({
            let tx = state_tx.clone();
            async move { run_source(&mut source, &tx, &mut commands).await }
        });

        // Wait until source is ready.
        for _ in 0..80 {
            if state_rx.borrow().source_ready {
                break;
            }
            sleep(Duration::from_millis(15)).await;
        }
        assert!(state_rx.borrow().source_ready);

        // Fill all MAX_PENDING_SETS slots while the server ignores SetValue requests.
        let mut inflight = Vec::new();
        for i in 0..MAX_PENDING_SETS {
            let q = queue.clone();
            inflight.push(tokio::spawn(async move {
                q.submit(Action::SetCabinTemperature {
                    tenths_celsius: 200 + i as i16,
                })
                .await
            }));
        }
        // Wait briefly so serve_session has drained all MAX_PENDING_SETS into pending_sets.
        sleep(Duration::from_millis(80)).await;

        // An extra command while all MAX_PENDING_SETS slots are live must return Busy immediately.
        let overflow = queue
            .submit(Action::SetCabinTemperature {
                tenths_celsius: 250,
            })
            .await;
        assert_eq!(overflow, CommandStatus::Busy);

        // Wait for the initial in-flight commands to expire (500ms timeout).
        for handle in inflight {
            assert_eq!(handle.await.unwrap(), CommandStatus::Expired);
        }

        // Allow one reaper tick to prune expired entries from pending_sets.
        sleep(Duration::from_millis(150)).await;

        // Enable server replies and verify capacity was freed (reaped, not leaked).
        reply_enabled.store(true, Ordering::SeqCst);
        let fresh = queue
            .submit(Action::SetCabinTemperature {
                tenths_celsius: 215,
            })
            .await;
        assert_eq!(fresh, CommandStatus::Accepted);

        source_task.abort();
        server.abort();
    }
}
