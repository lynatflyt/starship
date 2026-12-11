//! JSON messages for `starship-phoned`'s unified location / GNSS IPC feed.

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::io;

pub const LOCAL_SOCKET: &str = "location.sock";
pub const VERSION: u32 = 1;
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LocationSourceKind {
    #[default]
    HardwareGnss,
    Companion,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FixQuality {
    #[default]
    NoFix,
    Fix2D,
    Fix3D,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LocationFix {
    pub lat: f64,
    pub lon: f64,
    pub altitude_m: f64,
    pub speed_mps: f64,
    pub heading_deg: f64,
    pub accuracy_m: f32,
    pub timestamp_ms: u64,
    pub source: LocationSourceKind,
    pub quality: FixQuality,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub satellites: Option<u8>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LocationState {
    pub source_ready: bool,
    pub stale: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix: Option<LocationFix>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    GetState,
    Subscribe,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Response {
    State { state: LocationState },
    Heartbeat,
    Denied,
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
            "invalid location message size",
        )),
    }
}

pub fn decode<T: DeserializeOwned>(payload: &[u8]) -> io::Result<T> {
    let Message { version, message } = serde_json::from_slice(payload)?;
    if version != VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported location message version",
        ));
    }
    Ok(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn location_roundtrip() {
        let state = LocationState {
            source_ready: true,
            stale: false,
            device: Some("/dev/ttyACM0".to_owned()),
            fix: Some(LocationFix {
                lat: 37.7955,
                lon: -122.3937,
                altitude_m: 12.0,
                speed_mps: 13.4,
                heading_deg: 315.0,
                accuracy_m: 4.5,
                timestamp_ms: 1_700_000_000_000,
                source: LocationSourceKind::HardwareGnss,
                quality: FixQuality::Fix3D,
                satellites: Some(11),
            }),
        };
        let frame = encode(&Response::State { state }).unwrap();
        let len = checked_length(u32::from_be_bytes(frame[..4].try_into().unwrap())).unwrap();
        assert_eq!(len, frame.len() - 4);
        let decoded: Response = decode(&frame[4..]).unwrap();
        assert!(matches!(decoded, Response::State { .. }));
    }

    #[test]
    fn rejects_invalid_version_and_zero_length() {
        assert!(checked_length(0).is_err());
        let bad = br#"{"version":42,"message":{"kind":"get_state"}}"#;
        assert!(decode::<Request>(bad).is_err());
    }
}
