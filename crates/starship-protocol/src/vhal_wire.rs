//! Length-prefixed JSON wire bridge matching `proto/vhal_vehicle.proto` (AOSP VHAL model).
//!
//! Allows `starship-vehicled`'s `VhalSource` to ingest AOSP-structured `VehiclePropConfig`
//! and `VehiclePropValue` messages over Unix domain sockets or TCP without requiring Android
//! Binder/AIDL or heavy code-generated gRPC runtime dependencies.

use crate::protostar::WriteMode;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::io;

pub const VERSION: u32 = 1;
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VhalPropStatus {
    #[default]
    Available,
    Unavailable,
    Error,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VhalStatusCode {
    Ok,
    TryAgain,
    InvalidArg,
    NotAvailable,
    AccessDenied,
    InternalError,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VhalPropConfig {
    /// AOSP numeric property ID (e.g. `0x11600207` for `PERF_VEHICLE_SPEED`).
    pub prop: u32,
    /// Supported VHAL area bitmasks (`[0]` for global, `[0x1, 0x4]` for row 1 doors, etc.).
    #[serde(default)]
    pub area_ids: Vec<u32>,
    /// Optional access override (`"read"`, `"write"`, `"read_write"`). Defaults to `PropertySpec::access`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<String>,
    /// Optional change mode override (`"static"`, `"on_change"`, `"continuous"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_mode: Option<String>,
    /// Optional source unit hint (e.g. `"m/s"` for raw AOSP `PERF_VEHICLE_SPEED`, or `"km/h"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// Freshness timeout in milliseconds for continuous properties.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_after_ms: Option<u32>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VhalPropValue {
    /// AOSP numeric property ID.
    pub prop: u32,
    /// AOSP area bitmask (`0` for global).
    #[serde(default)]
    pub area_id: u32,
    /// Monotonic source timestamp in nanoseconds.
    #[serde(default)]
    pub timestamp_ns: i64,
    #[serde(default)]
    pub status: VhalPropStatus,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub int32_values: Vec<i32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub int64_values: Vec<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub float_values: Vec<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bool_value: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum VhalServerMessage {
    Config {
        adapter_name: String,
        profile: String,
        firmware_version: String,
        write_mode: WriteMode,
        properties: Vec<VhalPropConfig>,
    },
    SourceStatus {
        ready: bool,
    },
    PropertyEvent {
        values: Vec<VhalPropValue>,
    },
    Heartbeat,
    SetResult {
        request_id: u64,
        status: VhalStatusCode,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum VhalClientMessage {
    Subscribe {
        #[serde(default)]
        properties: Vec<u32>,
    },
    SetValue {
        request_id: u64,
        value: VhalPropValue,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Envelope<T> {
    version: u32,
    message: T,
}

pub fn checked_length(length: u32) -> io::Result<usize> {
    match length as usize {
        length @ 1..=MAX_MESSAGE_BYTES => Ok(length),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid VHAL bridge message size",
        )),
    }
}

pub fn encode<T: Serialize>(message: &T) -> io::Result<Vec<u8>> {
    let payload = serde_json::to_vec(&Envelope {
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

pub fn decode<T: DeserializeOwned>(payload: &[u8]) -> io::Result<T> {
    let Envelope { version, message } = serde_json::from_slice(payload)?;
    if version != VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported VHAL bridge message version",
        ));
    }
    Ok(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use protostar_types::vhal::{area, VehicleProperty};

    #[test]
    fn roundtrip_vhal_server_and_client_messages() {
        let config = VhalServerMessage::Config {
            adapter_name: "AOSP VHAL Bridge".to_owned(),
            profile: "vhal.bridge".to_owned(),
            firmware_version: "1.0.0".to_owned(),
            write_mode: WriteMode::Enabled,
            properties: vec![
                VhalPropConfig {
                    prop: VehicleProperty::PerfVehicleSpeed.aosp_id(),
                    area_ids: vec![area::GLOBAL],
                    access: None,
                    change_mode: None,
                    unit: Some("m/s".to_owned()),
                    stale_after_ms: Some(1000),
                },
                VhalPropConfig {
                    prop: VehicleProperty::DoorPos.aosp_id(),
                    area_ids: vec![area::DOOR_ROW_1_LEFT, area::DOOR_ROW_1_RIGHT],
                    access: None,
                    change_mode: None,
                    unit: None,
                    stale_after_ms: None,
                },
            ],
        };
        let encoded = encode(&config).unwrap();
        let len = checked_length(u32::from_be_bytes(encoded[..4].try_into().unwrap())).unwrap();
        assert_eq!(len, encoded.len() - 4);
        let decoded: VhalServerMessage = decode(&encoded[4..]).unwrap();
        assert_eq!(decoded, config);

        let set_req = VhalClientMessage::SetValue {
            request_id: 7,
            value: VhalPropValue {
                prop: VehicleProperty::HvacTemperatureSet.aosp_id(),
                area_id: area::SEAT_ROW_1_LEFT,
                timestamp_ns: 1234,
                status: VhalPropStatus::Available,
                float_values: vec![21.5],
                ..VhalPropValue::default()
            },
        };
        let encoded = encode(&set_req).unwrap();
        let decoded: VhalClientMessage = decode(&encoded[4..]).unwrap();
        assert_eq!(decoded, set_req);
    }
}
