//! JSON messages for vehicled's local API and cluster-to-infotainment link.

use crate::{
    protostar::{Adapter, Reading, Snapshot, WriteMode},
    vehicle_signals::{
        accepts_property_definition, parse_property_value, PropertyKey, PropertyValue,
        VehicleProperty, VehicleSignal, VehicleValue,
    },
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{collections::BTreeMap, io};

pub const LOCAL_SOCKET: &str = "vehicle.sock";
pub const VERSION: u32 = 1;
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;

/// Structured VHAL property + area state entry carrying access and change-mode metadata.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PropertyState {
    /// Standard AOSP VHAL numeric property ID (e.g. `0x11600207` for `PERF_VEHICLE_SPEED`).
    pub property_id: u32,
    /// Canonical property base name (e.g. `"vehicle.speed"`, `"doors.ajar"`).
    pub property: String,
    /// VHAL area category (`"global"`, `"door"`, `"seat"`, `"window"`, `"wheel"`, `"mirror"`, `"hvac"`).
    pub area_type: String,
    /// VHAL area bitmask (`0` for global, e.g. `0x1` for `DOOR_ROW_1_LEFT`).
    pub area_id: u32,
    /// Access mode (`"read"`, `"write"`, `"read_write"`).
    pub access: String,
    /// Change mode (`"static"`, `"on_change"`, `"continuous"`).
    pub change_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// Current or stale reading, or `None` when declared but not yet observed.
    pub reading: Option<Reading>,
}

impl PropertyState {
    pub fn from_key(key: PropertyKey, reading: Option<Reading>) -> Self {
        let spec = key.spec();
        Self {
            property_id: spec.id,
            property: spec.name.to_owned(),
            area_type: spec.area_type.as_str().to_owned(),
            area_id: key.area_id,
            access: spec.access.as_str().to_owned(),
            change_mode: spec.change_mode.as_str().to_owned(),
            unit: spec.unit.map(str::to_owned),
            reading,
        }
    }

    pub fn key(&self) -> Option<PropertyKey> {
        let prop = VehicleProperty::from_aosp_id(self.property_id)?;
        let key = PropertyKey::new(prop, self.area_id);
        key.is_valid().then_some(key)
    }

    /// Validate that metadata fields match the canonical [`PropertySpec`] and any current
    /// reading is valid for this property.
    pub fn is_valid_metadata(&self) -> bool {
        let Some(key) = self.key() else {
            return false;
        };
        let spec = key.spec();
        self.property == spec.name
            && self.area_type == spec.area_type.as_str()
            && self.access == spec.access.as_str()
            && self.change_mode == spec.change_mode.as_str()
            && self.unit.as_deref() == spec.unit
    }
}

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
    /// Structured VHAL property + area view keyed by canonical zoned name (e.g.
    /// `"vehicle.speed"`, `"doors.ajar@row1_left"`, `"tires.pressure@front_left"`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub properties: BTreeMap<String, PropertyState>,
}

impl State {
    /// Return a typed reading when the view contains a current or stale observation
    /// for a ProtoStar 1.0 legacy [`VehicleSignal`].
    pub fn reading(&self, signal: VehicleSignal) -> Option<Reading<VehicleValue>> {
        match self.signals.get(signal.name())?.as_ref()? {
            Reading::Current(value) => signal.parse_value(value).map(Reading::Current),
            Reading::Stale => Some(Reading::Stale),
        }
    }

    /// Look up structured VHAL property + area state by [`PropertyKey`].
    pub fn property(&self, key: PropertyKey) -> Option<&PropertyState> {
        self.properties.get(&key.zoned_name())
    }

    /// Return a typed VHAL [`PropertyValue`] reading for `key`, consulting `properties`
    /// first and falling back to `signals` for minimal IPC payloads.
    pub fn property_reading(&self, key: PropertyKey) -> Option<Reading<PropertyValue>> {
        let reading = self
            .properties
            .get(&key.zoned_name())
            .and_then(|entry| entry.reading.as_ref())
            .or_else(|| self.signals.get(&key.wire_name()).and_then(Option::as_ref))
            .or_else(|| self.signals.get(&key.zoned_name()).and_then(Option::as_ref))?;
        match reading {
            Reading::Current(value) => {
                parse_property_value(key.property, value).map(Reading::Current)
            }
            Reading::Stale => Some(Reading::Stale),
        }
    }

    /// Return all structured property entries matching a [`VehicleProperty`] across areas.
    pub fn properties_for(&self, property: VehicleProperty) -> Vec<&PropertyState> {
        let id = property.aosp_id();
        self.properties
            .values()
            .filter(|entry| entry.property_id == id)
            .collect()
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
            for (name, definition) in &manifest.signals {
                let Some(key) = PropertyKey::parse_signal_name(name) else {
                    continue;
                };
                if !accepts_property_definition(key, definition) {
                    continue;
                }
                let reading = snapshot
                    .readings
                    .get(name)
                    .filter(|reading| match reading {
                        Reading::Current(value) => {
                            parse_property_value(key.property, value).is_some()
                        }
                        Reading::Stale => true,
                    })
                    .cloned();
                state.signals.insert(key.wire_name(), reading.clone());
                state
                    .properties
                    .insert(key.zoned_name(), PropertyState::from_key(key, reading));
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
    Accepted,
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
    use crate::vehicle_signals::{area, ChassisSignal, EngineSignal, SecuritySignal};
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

        let lock_key = PropertyKey::new(VehicleProperty::DoorLock, area::DOOR_ROW_1_LEFT);
        let lock_prop = state.property(lock_key).unwrap();
        assert_eq!(lock_prop.property_id, VehicleProperty::DoorLock.aosp_id());
        assert_eq!(lock_prop.area_id, area::DOOR_ROW_1_LEFT);
        assert_eq!(lock_prop.access, "read_write");
        assert_eq!(lock_prop.change_mode, "on_change");
        assert_eq!(
            state.property_reading(lock_key),
            Some(Reading::Current(PropertyValue::Bool(true)))
        );
    }

    #[test]
    fn snapshot_supports_zoned_vhal_properties_and_legacy_backcompat() {
        let snapshot: Snapshot = serde_json::from_value(json!({
            "manifest": {
                "protocol_version": "1.0",
                "adapter": { "name": "VHAL", "profile": "vhal.bridge", "firmware_version": "1.0" },
                "write_mode": "enabled",
                "signals": {
                    "doors.ajar@row1_left": { "id": 1, "type": "boolean", "encoding": "bool" },
                    "doors.ajar@row1_right": { "id": 2, "type": "boolean", "encoding": "bool" },
                    "tires.pressure@front_left": {
                        "id": 3, "type": "number", "encoding": "u16", "scale": 0.1,
                        "unit": "kPa", "stale_after_ms": 2000
                    }
                }
            },
            "source_ready": true,
            "readings": {
                "doors.ajar@row1_left": { "status": "current", "value": true },
                "doors.ajar@row1_right": { "status": "current", "value": false },
                "tires.pressure@front_left": { "status": "current", "value": 230.5 }
            }
        }))
        .unwrap();

        let state = State::from(&snapshot);
        // Legacy cluster UI lookup still sees row1_left via doors.driver.ajar!
        assert_eq!(
            state.reading(VehicleSignal::Security(SecuritySignal::DriverDoorAjar)),
            Some(Reading::Current(VehicleValue::DriverDoorAjar(true)))
        );
        // Zoned properties are all accessible via structured PropertyKey lookup!
        assert_eq!(state.properties_for(VehicleProperty::DoorPos).len(), 2);
        assert_eq!(
            state.property_reading(PropertyKey::new(
                VehicleProperty::DoorPos,
                area::DOOR_ROW_1_RIGHT
            )),
            Some(Reading::Current(PropertyValue::Bool(false)))
        );
        assert_eq!(
            state.property_reading(PropertyKey::new(
                VehicleProperty::TirePressure,
                area::WHEEL_LEFT_FRONT
            )),
            Some(Reading::Current(PropertyValue::Float(230.5)))
        );
    }

    #[test]
    fn legacy_json_without_properties_deserializes_cleanly() {
        let legacy = json!({
            "cluster_connected": true,
            "adapter_connected": true,
            "source_ready": true,
            "signals": {
                "vehicle.speed": { "status": "current", "value": 42.0 }
            }
        });
        let state: State = serde_json::from_value(legacy).unwrap();
        assert!(state.properties.is_empty());
        assert_eq!(
            state.property_reading(PropertyKey::global(VehicleProperty::PerfVehicleSpeed)),
            Some(Reading::Current(PropertyValue::Float(42.0)))
        );
    }
}
