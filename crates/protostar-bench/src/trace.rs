use protostar_types::{
    vhal::{VehicleGear, VehicleLightState, VehicleTurnSignal},
    wire::{cobs_decode, crc16},
    MessageKind, KIND_HELLO, KIND_OBSERVATION, KIND_SOURCE_STATUS, MAX_ENCODED, MAX_PAYLOAD,
};
use serde::Serialize;
use std::{collections::VecDeque, time::Instant};

const MAX_PACKETS: usize = 240;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Host,
    Adapter,
}

impl Direction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Adapter => "adapter",
        }
    }
}

#[derive(Clone, Serialize)]
pub struct PacketRecord {
    pub id: u64,
    pub time: f64,
    pub direction: &'static str,
    pub kind: String,
    pub sequence: Option<u16>,
    pub crc: &'static str,
    pub detail: String,
    pub issue: Option<String>,
    pub hex: String,
    pub size: usize,
    pub truncated: bool,
}

#[derive(Default)]
struct StreamState {
    record: Vec<u8>,
    leading: bool,
    discard: bool,
}

pub struct WireTrace {
    started: Instant,
    events: VecDeque<PacketRecord>,
    next_id: u64,
    revision: u64,
    expected_sequence: Option<u16>,
    host: StreamState,
    adapter: StreamState,
}

impl WireTrace {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            events: VecDeque::with_capacity(MAX_PACKETS),
            next_id: 0,
            revision: 0,
            expected_sequence: None,
            host: StreamState::default(),
            adapter: StreamState::default(),
        }
    }

    pub fn reset_streams(&mut self) {
        self.host = StreamState::default();
        self.adapter = StreamState::default();
        self.expected_sequence = None;
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn packets(&self) -> Vec<PacketRecord> {
        self.events.iter().cloned().collect()
    }

    pub fn feed(&mut self, direction: Direction, data: &[u8]) {
        for &byte in data {
            let stream = match direction {
                Direction::Host => &mut self.host,
                Direction::Adapter => &mut self.adapter,
            };
            if byte == 0 {
                if stream.discard {
                    stream.discard = false;
                    stream.leading = true;
                } else if !stream.record.is_empty() {
                    let record = std::mem::take(&mut stream.record);
                    let leading = stream.leading;
                    stream.leading = false;
                    self.append(direction, &record, leading, false);
                } else {
                    stream.leading = true;
                }
            } else if !stream.discard {
                stream.record.push(byte);
                if stream.record.len() > MAX_ENCODED {
                    let record = std::mem::take(&mut stream.record);
                    let leading = stream.leading;
                    stream.discard = true;
                    stream.leading = false;
                    self.append(direction, &record, leading, true);
                }
            }
        }
    }

    fn append(&mut self, direction: Direction, record: &[u8], leading: bool, oversize: bool) {
        let (kind, sequence, crc, detail) = if oversize {
            (
                "Oversize record".to_owned(),
                None,
                "invalid",
                "Missing delimiter".to_owned(),
            )
        } else {
            inspect(record)
        };

        let mut wire =
            Vec::with_capacity(usize::from(leading) + if oversize { 24 } else { record.len() + 1 });
        if leading {
            wire.push(0);
        }
        if oversize {
            wire.extend_from_slice(&record[..record.len().min(24)]);
        } else {
            wire.extend_from_slice(record);
            wire.push(0);
        }

        if direction == Direction::Host && kind == "HELLO" && crc == "ok" {
            self.expected_sequence = None;
        }
        let mut issue = None;
        if direction == Direction::Adapter {
            if let Some(seq) = sequence {
                if let Some(expected) = self.expected_sequence {
                    if seq != expected {
                        issue = Some(format!("Expected #{expected}"));
                    }
                }
                self.expected_sequence = Some(seq.wrapping_add(1));
            }
        }

        self.next_id += 1;
        self.revision += 1;
        if self.events.len() == MAX_PACKETS {
            self.events.pop_front();
        }
        let size = if oversize { record.len() } else { wire.len() };
        let hex = wire
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(" ");
        let time = (self.started.elapsed().as_secs_f64() * 1000.0).round() / 1000.0;
        self.events.push_back(PacketRecord {
            id: self.next_id,
            time,
            direction: direction.as_str(),
            kind,
            sequence,
            crc,
            detail,
            issue,
            hex,
            size,
            truncated: oversize,
        });
    }
}

fn fmt_bool_state(raw: u8, when_true: &str, when_false: &str) -> String {
    match raw {
        0 => when_false.to_owned(),
        1 => when_true.to_owned(),
        bad => format!("Invalid bool · {bad}"),
    }
}

fn inspect(encoded: &[u8]) -> (String, Option<u16>, &'static str, String) {
    let mut decoded = [0u8; MAX_PAYLOAD + 16];
    let Ok(len) = cobs_decode(encoded, &mut decoded) else {
        return ("Invalid COBS".to_owned(), None, "invalid", String::new());
    };
    if len < 5 {
        return ("Short record".to_owned(), None, "invalid", String::new());
    }
    let slice = &decoded[..len];
    let (body, trailer) = slice.split_at(len - 2);
    let kind_byte = body[0];
    let sequence = u16::from_le_bytes([body[1], body[2]]);
    let payload = &body[3..];
    let crc_ok = crc16(body) == u16::from_le_bytes([trailer[0], trailer[1]]);

    let mut detail = String::new();
    if kind_byte == KIND_OBSERVATION && payload.len() >= 2 {
        let signal_id = u16::from_le_bytes([payload[0], payload[1]]);
        detail = format!("Signal {signal_id}");
        match (signal_id, payload.len()) {
            (1, 4) => {
                let raw = u16::from_le_bytes([payload[2], payload[3]]);
                detail = format!("Speed {:.2} km/h", f64::from(raw) / 100.0);
            }
            (2, 3) => detail = fmt_bool_state(payload[2], "Driver door open", "Driver door closed"),
            (3, 4) => {
                let raw = u16::from_le_bytes([payload[2], payload[3]]);
                detail = format!("Engine {raw} rpm");
            }
            (4, 3) => {
                detail = fmt_bool_state(payload[2], "Driver door locked", "Driver door unlocked")
            }
            (5, 6) => {
                let raw = i32::from_le_bytes([payload[2], payload[3], payload[4], payload[5]]);
                let label = VehicleGear::label(raw).unwrap_or("?");
                detail = format!("Gear {label}");
            }
            (6, 4) => {
                let raw = u16::from_le_bytes([payload[2], payload[3]]);
                detail = format!("Fuel {:.1}%", f64::from(raw) / 10.0);
            }
            (7, 4) => {
                let raw = u16::from_le_bytes([payload[2], payload[3]]);
                detail = format!("EV battery {:.1}%", f64::from(raw) / 10.0);
            }
            (8, 3) => {
                detail = fmt_bool_state(payload[2], "Passenger door open", "Passenger door closed")
            }
            (9, 3) => detail = fmt_bool_state(payload[2], "Rear L door open", "Rear L door closed"),
            (10, 3) => {
                detail = fmt_bool_state(payload[2], "Rear R door open", "Rear R door closed")
            }
            (11, 3) => detail = fmt_bool_state(payload[2], "Hood open", "Hood closed"),
            (12, 3) => detail = fmt_bool_state(payload[2], "Trunk open", "Trunk closed"),
            (13, 3) => {
                detail =
                    fmt_bool_state(payload[2], "Passenger door locked", "Passenger door unlocked")
            }
            (14, 3) => {
                detail = fmt_bool_state(payload[2], "Rear L door locked", "Rear L door unlocked")
            }
            (15, 3) => {
                detail = fmt_bool_state(payload[2], "Rear R door locked", "Rear R door unlocked")
            }
            (16, 6) => {
                let raw = i32::from_le_bytes([payload[2], payload[3], payload[4], payload[5]]);
                let label = match raw {
                    VehicleTurnSignal::NONE => "Off",
                    VehicleTurnSignal::LEFT => "Left",
                    VehicleTurnSignal::RIGHT => "Right",
                    VehicleTurnSignal::BOTH => "Both",
                    _ => "Invalid",
                };
                detail = format!("Turn signal {label}");
            }
            (17, 3) => detail = fmt_bool_state(payload[2], "Hazards ACTIVE", "Hazards off"),
            (18, 6) => {
                let raw = i32::from_le_bytes([payload[2], payload[3], payload[4], payload[5]]);
                let label = match raw {
                    VehicleLightState::OFF => "Off",
                    VehicleLightState::ON => "On",
                    VehicleLightState::DAYTIME_RUNNING => "DRL",
                    _ => "Invalid",
                };
                detail = format!("Headlights {label}");
            }
            (19, 4) => {
                let raw = i16::from_le_bytes([payload[2], payload[3]]);
                detail = format!("HVAC Driver {:.1} °C", f64::from(raw) / 10.0);
            }
            (20, 4) => {
                let raw = i16::from_le_bytes([payload[2], payload[3]]);
                detail = format!("HVAC Passenger {:.1} °C", f64::from(raw) / 10.0);
            }
            (21, 4) => {
                let raw = u16::from_le_bytes([payload[2], payload[3]]);
                detail = format!("Tire FL {:.1} kPa", f64::from(raw) / 10.0);
            }
            (22, 4) => {
                let raw = u16::from_le_bytes([payload[2], payload[3]]);
                detail = format!("Tire FR {:.1} kPa", f64::from(raw) / 10.0);
            }
            (23, 4) => {
                let raw = u16::from_le_bytes([payload[2], payload[3]]);
                detail = format!("Tire RL {:.1} kPa", f64::from(raw) / 10.0);
            }
            (24, 4) => {
                let raw = u16::from_le_bytes([payload[2], payload[3]]);
                detail = format!("Tire RR {:.1} kPa", f64::from(raw) / 10.0);
            }
            _ => {}
        }
    } else if kind_byte == KIND_SOURCE_STATUS && payload.len() == 1 {
        detail = match payload[0] {
            0 => "Source unavailable".to_owned(),
            1 => "Source ready".to_owned(),
            _ => "Invalid status".to_owned(),
        };
    }

    let kind_name = match MessageKind::try_from(kind_byte) {
        Ok(k) => k.as_str().to_owned(),
        Err(_) => {
            if kind_byte == KIND_HELLO {
                "HELLO".to_owned()
            } else {
                format!("Kind 0x{kind_byte:02X}")
            }
        }
    };
    (
        kind_name,
        Some(sequence),
        if crc_ok { "ok" } else { "bad" },
        detail,
    )
}
