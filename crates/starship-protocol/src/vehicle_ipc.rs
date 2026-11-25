//! JSON messages for vehicled's local API and cluster-to-infotainment link.

use crate::{
    protostar::{Adapter, Reading, Snapshot, WriteMode},
    vehicle_signals::{VehicleSignal, VehicleValue},
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{collections::BTreeMap, io};

pub const LOCAL_SOCKET: &str = "vehicle.sock";
pub const VERSION: u32 = 1;
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    pub cluster_connected: bool,
    pub adapter_connected: bool,
    pub source_ready: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<AdapterDetails>,
    /// Undeclared or unauthorized signals are absent. A declared signal without
    /// an observation is present with a null value.
    pub signals: BTreeMap<String, Option<Reading>>,
}

impl State {
    /// Return a typed reading when the view contains a current or stale observation.
    pub fn reading(&self, signal: VehicleSignal) -> Option<Reading<VehicleValue>> {
        match self.signals.get(signal.name())?.as_ref()? {
            Reading::Current(value) => signal.parse_value(value).map(Reading::Current),
            Reading::Stale => Some(Reading::Stale),
        }
    }
}

impl From<&Snapshot> for State {
    fn from(snapshot: &Snapshot) -> Self {
        let mut state = Self {
            cluster_connected: true,
            adapter_connected: snapshot.manifest.is_some(),
            source_ready: snapshot.source_ready,
            ..Self::default()
        };
        if let Some(manifest) = &snapshot.manifest {
            state.adapter = Some(AdapterDetails {
                adapter: manifest.adapter.clone(),
                protocol_version: manifest.protocol_version.clone(),
                write_mode: manifest.write_mode,
            });
            for &signal in VehicleSignal::ALL {
                let name = signal.name();
                if manifest
                    .signals
                    .get(name)
                    .is_some_and(|definition| signal.accepts_definition(definition))
                {
                    let reading = snapshot.readings.get(name).filter(|reading| match reading {
                        Reading::Current(value) => signal.parse_value(value).is_some(),
                        Reading::Stale => true,
                    });
                    state.signals.insert(name.to_owned(), reading.cloned());
                }
            }
        }
        state
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct AdapterDetails {
    pub adapter: Adapter,
    pub protocol_version: String,
    pub write_mode: WriteMode,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    GetState,
    Subscribe,
    Command { id: u64, action: Action },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    SetCabinTemperature { tenths_celsius: i16 },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Response {
    State { state: State },
    Heartbeat,
    Denied,
    CommandResult { id: u64, status: CommandStatus },
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandStatus {
    Denied,
    Unavailable,
    Unsupported,
    Busy,
    Expired,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Message<T> {
    version: u32,
    message: T,
}

pub fn encode<T: Serialize>(message: &T) -> io::Result<Vec<u8>> {
    let payload = serde_json::to_vec(&Message {
        version: VERSION,
        message,
    })?;
    let length = u32::try_from(payload.len()).map_err(io::Error::other)?;
    checked_length(length)?;
    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&length.to_be_bytes());
    frame.extend(payload);
    Ok(frame)
}

pub fn checked_length(length: u32) -> io::Result<usize> {
    match length as usize {
        length @ 1..=MAX_MESSAGE_BYTES => Ok(length),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid vehicle message size",
        )),
    }
}

pub fn decode<T: DeserializeOwned>(payload: &[u8]) -> io::Result<T> {
    let Message { version, message } = serde_json::from_slice(payload)?;
    if version != VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported vehicle message version",
        ));
    }
    Ok(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vehicle_signals::{ChassisSignal, EngineSignal, SecuritySignal};
    use serde_json::json;

    #[test]
    fn snapshot_uses_canonical_semantics_with_profile_local_ids() {
        let snapshot: Snapshot = serde_json::from_value(json!({
            "manifest": {
                "protocol_version": "1.0",
                "adapter": { "name": "Example", "profile": "custom", "firmware_version": "1" },
                "write_mode": "listen_only",
                "signals": {
                    "vehicle.speed": {
                        "id": 42, "type": "integer", "encoding": "i32",
                        "unit": "km/h", "stale_after_ms": 500
                    },
                    "engine.rpm": {
                        "id": 61, "type": "integer", "encoding": "u16",
                        "unit": "rpm", "stale_after_ms": 500
                    },
                    "doors.driver.ajar": { "id": 75, "type": "integer", "encoding": "u16" },
                    "doors.driver.locked": { "id": 84, "type": "boolean", "encoding": "bool" }
                }
            },
            "source_ready": true,
            "readings": {
                "vehicle.speed": { "status": "current", "value": -4 },
                "engine.rpm": { "status": "stale" },
                "doors.driver.ajar": { "status": "current", "value": 1 },
                "doors.driver.locked": { "status": "current", "value": true }
            }
        }))
        .unwrap();

        let state = State::from(&snapshot);
        assert_eq!(
            state
                .signals
                .get(VehicleSignal::Chassis(ChassisSignal::Speed).name()),
            Some(&None)
        );
        assert!(!state
            .signals
            .contains_key(VehicleSignal::Security(SecuritySignal::DriverDoorAjar).name()));
        assert_eq!(
            state.reading(VehicleSignal::Engine(EngineSignal::Rpm)),
            Some(Reading::Stale)
        );
        assert_eq!(
            state.reading(VehicleSignal::Security(SecuritySignal::DriverDoorLocked)),
            Some(Reading::Current(VehicleValue::DriverDoorLocked(true)))
        );
        assert_eq!(
            serde_json::to_value(&state).unwrap()["signals"]
                [VehicleSignal::Security(SecuritySignal::DriverDoorLocked).name()],
            json!({ "status": "current", "value": true })
        );
    }
}
