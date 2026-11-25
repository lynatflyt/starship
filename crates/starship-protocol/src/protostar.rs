//! ProtoStar 1.0 serial framing and the cluster's local telemetry snapshot.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const MAX_PAYLOAD: usize = 4096;
pub const MAX_ENCODED: usize = 4118;
pub const MANIFEST: u8 = 0x02;
pub const OBSERVATION: u8 = 0x03;
pub const HEARTBEAT: u8 = 0x04;
pub const SOURCE_STATUS: u8 = 0x05;

// Leading delimiter followed by COBS(01 00 00 AC FB) and a trailing delimiter.
pub const HELLO: &[u8] = &[0, 2, 1, 1, 3, 0xAC, 0xFB, 0];

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Manifest {
    pub protocol_version: String,
    pub adapter: Adapter,
    pub write_mode: WriteMode,
    pub signals: BTreeMap<String, Signal>,
    #[serde(default)]
    pub commands: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Adapter {
    pub name: String,
    pub profile: String,
    pub firmware_version: String,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteMode {
    ListenOnly,
    Enabled,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Signal {
    pub id: u16,
    #[serde(rename = "type")]
    pub kind: SignalKind,
    pub encoding: Encoding,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_after_ms: Option<u32>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SignalKind {
    Boolean,
    Integer,
    Number,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Encoding {
    Bool,
    U16,
    I16,
    U32,
    I32,
}

impl Signal {
    pub fn valid_definition(&self) -> bool {
        if self.id == 0 || self.stale_after_ms == Some(0) {
            return false;
        }
        let scale = self.scale.unwrap_or(1.0);
        match (self.encoding, self.kind) {
            (Encoding::Bool, SignalKind::Boolean) => self.scale.is_none(),
            (Encoding::Bool, _) | (_, SignalKind::Boolean) => false,
            (_, SignalKind::Integer) => scale == 1.0,
            (_, SignalKind::Number) => scale.is_finite() && scale > 0.0,
        }
    }

    /// Decode a fixed-width observation using a validated manifest entry.
    pub fn decode(&self, bytes: &[u8]) -> Option<Value> {
        let raw = match self.encoding {
            Encoding::Bool => match bytes {
                [0] => return Some(Value::Bool(false)),
                [1] => return Some(Value::Bool(true)),
                _ => return None,
            },
            Encoding::U16 => i64::from(u16::from_le_bytes(bytes.try_into().ok()?)),
            Encoding::I16 => i64::from(i16::from_le_bytes(bytes.try_into().ok()?)),
            Encoding::U32 => i64::from(u32::from_le_bytes(bytes.try_into().ok()?)),
            Encoding::I32 => i64::from(i32::from_le_bytes(bytes.try_into().ok()?)),
        };
        match self.kind {
            SignalKind::Integer => Some(Value::from(raw)),
            SignalKind::Number => {
                serde_json::Number::from_f64(raw as f64 * self.scale.unwrap_or(1.0))
                    .map(Value::Number)
            }
            SignalKind::Boolean => None,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Snapshot {
    pub manifest: Option<Manifest>,
    #[serde(default)]
    pub source_ready: bool,
    pub readings: BTreeMap<String, Reading>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "status", content = "value", rename_all = "snake_case")]
pub enum Reading<T = Value> {
    Current(T),
    Stale,
}

pub struct Frame<'a> {
    pub kind: u8,
    pub sequence: u16,
    pub payload: &'a [u8],
}

/// Decode a delimited, nonempty COBS packet and verify its CRC.
pub fn decode_frame<'a>(mut encoded: &[u8], decoded: &'a mut Vec<u8>) -> Option<Frame<'a>> {
    if encoded.is_empty() || encoded.len() > MAX_ENCODED {
        return None;
    }
    decoded.clear();
    while let Some((&code, rest)) = encoded.split_first() {
        let width = usize::from(code.checked_sub(1)?);
        let (block, tail) = rest.split_at_checked(width)?;
        if block.contains(&0) {
            return None;
        }
        decoded.extend_from_slice(block);
        if code != 255 && !tail.is_empty() {
            decoded.push(0);
        }
        encoded = tail;
    }

    if !(5..=MAX_PAYLOAD + 5).contains(&decoded.len()) {
        return None;
    }
    let (body, trailer) = decoded.split_at(decoded.len() - 2);
    let [kind, low, high, payload @ ..] = body else {
        return None;
    };
    if crc16(body) != u16::from_le_bytes(trailer.try_into().ok()?) {
        return None;
    }
    Some(Frame {
        kind: *kind,
        sequence: u16::from_le_bytes([*low, *high]),
        payload,
    })
}

fn crc16(bytes: &[u8]) -> u16 {
    let mut crc = 0xFFFF;
    for &byte in bytes {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_encoding_controls_width_signedness_and_scale() {
        use Encoding::{Bool, I16, I32, U16, U32};
        use SignalKind::{Boolean, Integer, Number};

        let mut signal = Signal {
            id: 1,
            kind: Integer,
            encoding: U16,
            scale: None,
            unit: None,
            stale_after_ms: None,
        };
        for (encoding, bytes, expected) in [
            (U16, &[0x34, 0x12][..], 0x1234_i64),
            (I16, &[0xFE, 0xFF][..], -2),
            (U32, &[0xFF, 0xFF, 0xFF, 0xFF][..], i64::from(u32::MAX)),
            (I32, &[0, 0, 0, 0x80][..], i64::from(i32::MIN)),
        ] {
            signal.encoding = encoding;
            assert!(signal.valid_definition());
            assert_eq!(signal.decode(bytes), Some(Value::from(expected)));
            assert_eq!(signal.decode(&bytes[..bytes.len() - 1]), None);
            assert_eq!(signal.decode(&[bytes, &[0]].concat()), None);
        }

        signal.kind = Number;
        signal.encoding = U16;
        signal.scale = Some(0.01);
        assert_eq!(signal.decode(&[0x8C, 0x0A]), Some(Value::from(27.0)));
        signal.scale = Some(f64::MAX);
        assert_eq!(signal.decode(&[2, 0]), None);

        signal.kind = Boolean;
        signal.encoding = Bool;
        signal.scale = None;
        assert_eq!(signal.decode(&[0]), Some(Value::Bool(false)));
        assert_eq!(signal.decode(&[1]), Some(Value::Bool(true)));
        assert_eq!(signal.decode(&[2]), None);
        assert_eq!(signal.decode(&[1, 0]), None);
    }

    #[test]
    fn documented_packets_decode_and_corruption_is_rejected() {
        let mut scratch = Vec::new();
        let hello = decode_frame(&HELLO[1..HELLO.len() - 1], &mut scratch).unwrap();
        assert_eq!((hello.kind, hello.sequence, hello.payload), (1, 0, &[][..]));
        let examples = [
            (
                &[3, 3, 2, 2, 1, 5, 0x8C, 0x0A, 7, 0x2B][..],
                2,
                &[1, 0, 0x8C, 0x0A][..],
            ),
            (&[3, 3, 3, 2, 2, 4, 1, 0x63, 0x50][..], 3, &[2, 0, 1][..]),
        ];
        for (wire, seq, payload) in examples {
            let frame = decode_frame(wire, &mut scratch).unwrap();
            assert_eq!(
                (frame.kind, frame.sequence, frame.payload),
                (OBSERVATION, seq, payload)
            );
            let mut damaged = wire.to_vec();
            *damaged.last_mut().unwrap() ^= 1;
            assert!(decode_frame(&damaged, &mut scratch).is_none());
        }
    }
}
