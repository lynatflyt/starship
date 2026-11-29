use crate::{outbound::SessionQueue, serial::Serial};
use anyhow::{bail, ensure, Context, Result};
use starship_protocol::protostar::{
    decode_frame, Frame, Manifest, Reading, Snapshot, HEARTBEAT, HELLO, MANIFEST, MAX_ENCODED,
    OBSERVATION, SOURCE_STATUS,
};
use starship_protocol::{
    vehicle_ipc::{CommandStatus, State},
    vehicle_signals::VehicleSignal,
};
use std::{collections::BTreeMap, io, path::Path};
use tokio::{
    sync::watch,
    time::{interval, sleep, timeout, Duration, Instant},
};

const POLL_INTERVAL: Duration = Duration::from_millis(100);
const LINK_TIMEOUT: Duration = Duration::from_secs(3);

pub async fn run(
    endpoint: Option<&Path>,
    profile: Option<&str>,
    state: &watch::Sender<State>,
    commands: &mut SessionQueue,
) -> Result<()> {
    let Some(endpoint) = endpoint else {
        eprintln!("ProtoStar device is not configured");
        return std::future::pending().await;
    };

    let mut last_open_error: Option<String> = None;
    loop {
        match Serial::open(endpoint) {
            Ok(serial) => {
                last_open_error = None;
                let result = receive(serial, profile, state, commands).await;
                commands.clear();
                publish(state, &Snapshot::default());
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

fn publish(state: &watch::Sender<State>, snapshot: &Snapshot) {
    state.send_replace(State::from(snapshot));
}

#[derive(Default)]
struct Session {
    snapshot: Snapshot,
    signals: BTreeMap<u16, SessionSignal>,
    expiry: BTreeMap<u16, Instant>,
    next_sequence: u16,
    initial_status: bool,
}

struct SessionSignal {
    name: String,
    canonical: Option<VehicleSignal>,
}

impl Session {
    /// Ignore residual traffic while waiting for a sequence-zero manifest.
    fn accept(&mut self, frame: Frame<'_>, now: Instant, profile: Option<&str>) -> Result<bool> {
        if self.snapshot.manifest.is_none() {
            if frame.kind != MANIFEST || frame.sequence != 0 {
                return Ok(false);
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
                let canonical = VehicleSignal::from_name(name)
                    .filter(|canonical| canonical.accepts_definition(signal));
                let entry = SessionSignal {
                    name: name.clone(),
                    canonical,
                };
                ensure!(
                    self.signals.insert(signal.id, entry).is_none(),
                    "duplicate signal ID {}",
                    signal.id
                );
            }
            eprintln!("ProtoStar connected: {}", manifest.adapter.name);
            self.snapshot.manifest = Some(manifest);
            self.next_sequence = 1;
            return Ok(true);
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
            (HEARTBEAT, []) => Ok(false),
            (SOURCE_STATUS, [ready @ (0 | 1)]) => {
                self.initial_status = true;
                let ready = *ready == 1;
                let changed = self.snapshot.source_ready != ready;
                self.snapshot.source_ready = ready;
                if !ready {
                    self.snapshot.readings.clear();
                    self.expiry.clear();
                }
                Ok(changed)
            }
            (OBSERVATION, [low, high, value @ ..]) => {
                ensure!(
                    self.snapshot.source_ready,
                    "observation while vehicle source is unavailable"
                );
                let id = u16::from_le_bytes([*low, *high]);
                let signal = self
                    .signals
                    .get(&id)
                    .with_context(|| format!("undeclared signal ID {id}"))?;
                let name = &signal.name;
                let definition = &self.snapshot.manifest.as_ref().unwrap().signals[name];
                let value = definition
                    .decode(value)
                    .with_context(|| format!("invalid value for {name}"))?;
                if signal
                    .canonical
                    .is_some_and(|canonical| canonical.parse_value(&value).is_none())
                {
                    self.expiry.remove(&id);
                    return Ok(self.snapshot.readings.remove(name).is_some());
                }
                if let Some(ms) = definition.stale_after_ms {
                    self.expiry
                        .insert(id, now + Duration::from_millis(u64::from(ms)));
                }
                let next = Reading::Current(value);
                if self.snapshot.readings.get(name) == Some(&next) {
                    return Ok(false);
                }
                self.snapshot.readings.insert(name.clone(), next);
                Ok(true)
            }
            _ => bail!("invalid ProtoStar message type or payload"),
        }
    }

    fn expire(&mut self, now: Instant) -> bool {
        let mut changed = false;
        self.expiry.retain(|id, deadline| {
            if now < *deadline {
                return true;
            }
            self.snapshot
                .readings
                .insert(self.signals[id].name.clone(), Reading::Stale);
            changed = true;
            false
        });
        changed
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
    state: &watch::Sender<State>,
    commands: &mut SessionQueue,
) -> Result<()> {
    let mut session = Session::default();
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
                    if session.snapshot.manifest.is_some() {
                        eprintln!("ProtoStar link timed out");
                        session = Session::default();
                        commands.clear();
                        publish(state, &session.snapshot);
                    }
                    // A timeout cannot establish a new packet boundary.
                    discard_until_delimiter |= !encoded.is_empty();
                    encoded.clear();
                    deadline = hello(&serial).await? + LINK_TIMEOUT;
                } else if session.expire(now) {
                    publish(state, &session.snapshot);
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
                            if session.snapshot.manifest.is_some() {
                                eprintln!("ProtoStar resync: oversize packet");
                                session = Session::default();
                                commands.clear();
                                publish(state, &session.snapshot);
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
                    let active = session.snapshot.manifest.is_some();
                    let was_ready = session.snapshot.source_ready;
                    let now = Instant::now();
                    let result = decode_frame(&encoded, &mut decoded)
                        .context("invalid packet framing or CRC")
                        .and_then(|frame| session.accept(frame, now, profile));
                    encoded.clear();
                    match result {
                        Ok(changed) => {
                            match (was_ready, session.snapshot.source_ready) {
                                (false, true) => commands.open(),
                                (true, false) => commands.clear(),
                                _ => {}
                            }
                            if session.snapshot.manifest.is_some() {
                                deadline = now + LINK_TIMEOUT;
                            }
                            if changed {
                                publish(state, &session.snapshot);
                            }
                        }
                        Err(error) => {
                            session = Session::default();
                            if active {
                                commands.clear();
                                eprintln!("ProtoStar resync: {error:#}");
                                publish(state, &session.snapshot);
                                deadline = hello(&serial).await? + LINK_TIMEOUT;
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use starship_protocol::vehicle_signals::ChassisSignal;

    #[test]
    fn invalid_canonical_observations_clear_reading_and_freshness() {
        let mut session = Session::default();
        let now = Instant::now();
        let mut accept = |kind, sequence, payload: &[u8]| {
            session
                .accept(
                    Frame {
                        kind,
                        sequence,
                        payload,
                    },
                    now,
                    None,
                )
                .unwrap()
        };
        let manifest = br#"{
            "protocol_version": "1.0",
            "adapter": {"name": "Example", "profile": "custom", "firmware_version": "1"},
            "write_mode": "listen_only",
            "signals": {
                "vehicle.speed": {
                    "id": 42, "type": "integer", "encoding": "i16",
                    "unit": "km/h", "stale_after_ms": 500
                }
            }
        }"#;

        assert!(accept(MANIFEST, 0, manifest));
        assert!(accept(SOURCE_STATUS, 1, &[1]));
        assert!(!accept(OBSERVATION, 2, &[42, 0, 255, 255])); // -1 before a valid reading
        assert!(accept(OBSERVATION, 3, &[42, 0, 27, 0]));
        assert!(accept(OBSERVATION, 4, &[42, 0, 255, 255])); // -1 clears the 27 km/h reading
        assert!(!session.expire(now + Duration::from_secs(1)));
        assert!(!session
            .snapshot
            .readings
            .contains_key(VehicleSignal::Chassis(ChassisSignal::Speed).name()));
        assert_eq!(
            State::from(&session.snapshot)
                .signals
                .get(VehicleSignal::Chassis(ChassisSignal::Speed).name()),
            Some(&None)
        );
    }
}
