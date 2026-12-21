use crate::{
    outbound::SessionQueue,
    serial::Serial,
    source::{SourceEvent, SourceFuture, VehicleSource},
};
use anyhow::{bail, ensure, Context, Result};
use starship_protocol::{
    protostar::{
        decode_frame, Frame, Manifest, HEARTBEAT, HELLO, MANIFEST, MAX_ENCODED, OBSERVATION,
        SOURCE_STATUS,
    },
    vehicle_ipc::CommandStatus,
    vehicle_signals::{accepts_property_definition, parse_property_value, PropertyKey},
};
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
};
use tokio::{
    sync::mpsc,
    time::{interval, sleep, timeout, Duration, Instant},
};

const POLL_INTERVAL: Duration = Duration::from_millis(100);
const LINK_TIMEOUT: Duration = Duration::from_secs(3);

/// ProtoStar 1.0 serial/PTY vehicle source with COBS + CRC-16 framing and resync recovery.
pub struct ProtoStarSource {
    endpoint: Option<PathBuf>,
    profile: Option<String>,
}

impl ProtoStarSource {
    pub fn new(endpoint: Option<PathBuf>, profile: Option<String>) -> Self {
        Self { endpoint, profile }
    }
}

impl VehicleSource for ProtoStarSource {
    fn name(&self) -> &'static str {
        "protostar"
    }

    fn run<'a>(
        &'a mut self,
        events: mpsc::Sender<SourceEvent>,
        commands: &'a mut SessionQueue,
    ) -> SourceFuture<'a> {
        Box::pin(async move {
            let Some(endpoint) = self.endpoint.as_deref() else {
                eprintln!("ProtoStar device is not configured");
                return std::future::pending().await;
            };
            run_device(endpoint, self.profile.as_deref(), &events, commands).await
        })
    }
}

async fn run_device(
    endpoint: &Path,
    profile: Option<&str>,
    events: &mpsc::Sender<SourceEvent>,
    commands: &mut SessionQueue,
) -> Result<()> {
    let mut last_open_error: Option<String> = None;
    loop {
        match Serial::open(endpoint) {
            Ok(serial) => {
                last_open_error = None;
                let result = receive(serial, profile, events, commands).await;
                commands.clear();
                let _ = events.send(SourceEvent::Disconnected).await;
                if let Err(error) = result {
                    eprintln!("ProtoStar disconnected: {error:#}");
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                last_open_error = None;
            }
            Err(error) => {
                let message = error.to_string();
                if last_open_error.as_deref() != Some(message.as_str()) {
                    eprintln!("ProtoStar unavailable at {}: {message}", endpoint.display());
                    last_open_error = Some(message);
                }
            }
        }
        sleep(Duration::from_millis(250)).await;
    }
}

#[derive(Default)]
pub(crate) struct ProtoStarSession {
    manifest: Option<Manifest>,
    source_ready: bool,
    signals: BTreeMap<u16, SessionSignal>,
    next_sequence: u16,
    initial_status: bool,
}

struct SessionSignal {
    name: String,
    key: Option<PropertyKey>,
}

impl ProtoStarSession {
    pub(crate) fn is_active(&self) -> bool {
        self.manifest.is_some()
    }

    pub(crate) fn source_ready(&self) -> bool {
        self.source_ready
    }

    /// Ignore residual traffic while waiting for a sequence-zero manifest.
    pub(crate) fn accept(
        &mut self,
        frame: Frame<'_>,
        profile: Option<&str>,
    ) -> Result<Option<SourceEvent>> {
        if self.manifest.is_none() {
            if frame.kind != MANIFEST || frame.sequence != 0 {
                return Ok(None);
            }
            let manifest: Manifest =
                serde_json::from_slice(frame.payload).context("decode manifest")?;
            ensure!(
                manifest.protocol_version == "1.0",
                "unsupported ProtoStar version"
            );
            ensure!(
                profile.is_none_or(|profile| profile == manifest.adapter.profile),
                "unexpected adapter profile"
            );
            for (name, signal) in &manifest.signals {
                ensure!(signal.valid_definition(), "invalid manifest signal {name}");
                let key = PropertyKey::parse_signal_name(name)
                    .filter(|key| accepts_property_definition(*key, signal));
                let entry = SessionSignal {
                    name: name.clone(),
                    key,
                };
                ensure!(
                    self.signals.insert(signal.id, entry).is_none(),
                    "duplicate signal ID {}",
                    signal.id
                );
            }
            eprintln!("ProtoStar connected: {}", manifest.adapter.name);
            let event = SourceEvent::Connected(manifest.clone());
            self.manifest = Some(manifest);
            self.next_sequence = 1;
            return Ok(Some(event));
        }

        ensure!(
            frame.sequence == self.next_sequence,
            "ProtoStar sequence gap"
        );
        ensure!(
            self.initial_status || frame.kind == SOURCE_STATUS,
            "expected initial source status"
        );
        self.next_sequence = self.next_sequence.wrapping_add(1);
        match (frame.kind, frame.payload) {
            (HEARTBEAT, []) => Ok(None),
            (SOURCE_STATUS, [ready @ (0 | 1)]) => {
                self.initial_status = true;
                let ready = *ready == 1;
                let changed = self.source_ready != ready;
                self.source_ready = ready;
                if changed {
                    Ok(Some(SourceEvent::SourceStatus { ready }))
                } else {
                    Ok(None)
                }
            }
            (OBSERVATION, [low, high, value @ ..]) => {
                ensure!(
                    self.source_ready,
                    "observation while vehicle source is unavailable"
                );
                let id = u16::from_le_bytes([*low, *high]);
                let signal = self
                    .signals
                    .get(&id)
                    .with_context(|| format!("undeclared signal ID {id}"))?;
                let name = &signal.name;
                let definition = &self.manifest.as_ref().unwrap().signals[name];
                let value = definition
                    .decode(value)
                    .with_context(|| format!("invalid value for {name}"))?;
                if signal
                    .key
                    .is_some_and(|key| parse_property_value(key.property, &value).is_none())
                {
                    return Ok(Some(SourceEvent::ClearObservation { name: name.clone() }));
                }
                Ok(Some(SourceEvent::Observation {
                    name: name.clone(),
                    key: signal.key,
                    value,
                    stale_after_ms: definition.stale_after_ms,
                }))
            }
            _ => bail!("invalid ProtoStar message type or payload"),
        }
    }
}

async fn hello(serial: &Serial) -> Result<Instant> {
    timeout(LINK_TIMEOUT, serial.write_all(HELLO))
        .await
        .context("send ProtoStar HELLO")??;
    Ok(Instant::now())
}

async fn receive(
    serial: Serial,
    profile: Option<&str>,
    events: &mpsc::Sender<SourceEvent>,
    commands: &mut SessionQueue,
) -> Result<()> {
    let mut session = ProtoStarSession::default();
    let mut deadline = hello(&serial).await? + LINK_TIMEOUT;
    let mut encoded = Vec::new();
    let mut decoded = Vec::new();
    let mut discard_until_delimiter = false;
    let mut bytes = [0; 1024];
    let mut tick = interval(POLL_INTERVAL);

    loop {
        tokio::select! {
            Some(command) = commands.recv() => {
                // ProtoStar 1.0 defines no vehicle command frames.
                command.dispatch(|_| CommandStatus::Unsupported);
            }
            _ = tick.tick() => {
                let now = Instant::now();
                if now >= deadline {
                    if session.is_active() {
                        eprintln!("ProtoStar link timed out");
                        session = ProtoStarSession::default();
                        commands.clear();
                        let _ = events.send(SourceEvent::Disconnected).await;
                    }
                    // A timeout cannot establish a new packet boundary.
                    discard_until_delimiter |= !encoded.is_empty();
                    encoded.clear();
                    deadline = hello(&serial).await? + LINK_TIMEOUT;
                }
            }
            result = serial.read(&mut bytes) => {
                let count = result?;
                ensure!(count != 0, "serial stream closed");
                for &byte in &bytes[..count] {
                    if byte != 0 {
                        if discard_until_delimiter {
                            continue;
                        }
                        if encoded.len() == MAX_ENCODED {
                            encoded.clear();
                            discard_until_delimiter = true;
                            if session.is_active() {
                                eprintln!("ProtoStar resync: oversize packet");
                                session = ProtoStarSession::default();
                                commands.clear();
                                let _ = events.send(SourceEvent::Disconnected).await;
                                deadline = hello(&serial).await? + LINK_TIMEOUT;
                            }
                        } else {
                            encoded.push(byte);
                        }
                        continue;
                    }
                    discard_until_delimiter = false;
                    if encoded.is_empty() {
                        continue;
                    }
                    let active = session.is_active();
                    let was_ready = session.source_ready();
                    let now = Instant::now();
                    let result = decode_frame(&encoded, &mut decoded)
                        .context("invalid packet framing or CRC")
                        .and_then(|frame| session.accept(frame, profile));
                    encoded.clear();
                    match result {
                        Ok(maybe_event) => {
                            match (was_ready, session.source_ready()) {
                                (false, true) => commands.open(),
                                (true, false) => commands.clear(),
                                _ => {}
                            }
                            if session.is_active() {
                                deadline = now + LINK_TIMEOUT;
                            }
                            if let Some(event) = maybe_event {
                                if events.send(event).await.is_err() {
                                    return Ok(());
                                }
                            }
                        }
                        Err(error) => {
                            session = ProtoStarSession::default();
                            if active {
                                commands.clear();
                                eprintln!("ProtoStar resync: {error:#}");
                                let _ = events.send(SourceEvent::Disconnected).await;
                                deadline = hello(&serial).await? + LINK_TIMEOUT;
                            }
                        }
                    }
                }
            }
        }
    }
}
