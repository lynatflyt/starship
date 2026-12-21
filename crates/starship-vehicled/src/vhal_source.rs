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
    time::{sleep, timeout, Duration},
};

const IO_TIMEOUT: Duration = Duration::from_secs(2);
const LINK_TIMEOUT: Duration = Duration::from_secs(3);
const RETRY_INTERVAL: Duration = Duration::from_millis(250);
const DEFAULT_CONTINUOUS_STALE_MS: u32 = 1500;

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

async fn read_server_msg(stream: &mut BridgeStream) -> io::Result<VhalServerMessage> {
    let len = checked_length(stream.read_u32().await?)?;
    let mut payload = vec![0u8; len];
    stream.read_exact(&mut payload).await?;
    decode(&payload)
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

    loop {
        tokio::select! {
            Some(command) = commands.recv() => {
                if !command.is_live() {
                    command.finish(CommandStatus::Expired);
                    continue;
                }
                match command.action() {
                    Action::SetCabinTemperature { tenths_celsius } => {
                        if let Some(area_id) = session.hvac_write_area {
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
            msg = timeout(LINK_TIMEOUT, read_server_msg(&mut stream)) => {
                let msg = match msg {
                    Ok(Ok(msg)) => msg,
                    Ok(Err(err)) => {
                        session.clear_pending();
                        return Err(err).context("read VHAL bridge message");
                    }
                    Err(_) => {
                        session.clear_pending();
                        bail!("VHAL bridge timed out");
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
