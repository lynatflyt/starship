#![no_std]
#![forbid(unsafe_code)]
//! `no_std` ProtoStar 1.0 wire types, canonical vehicle signals, and adapter glue.
//!
//! Designed for microcontroller adapters translating vehicle bus messages
//! (CAN, LIN, FlexRay, etc.) into ProtoStar 1.0 serial frames without heap allocation.

#[cfg(feature = "std")]
extern crate std;

pub mod adapter;
pub mod signals;
pub mod vhal;
pub mod wire;

pub use adapter::AdapterSession;
pub use signals::{
    AdapterInfo, CanonicalSignal, DriverDoorAjar, DriverDoorLocked, EngineRpm, ManifestDef,
    ObservationValue, ProtoStarSignal, SignalBinding, SignalDef, SourceStatus, VehicleSpeed,
};
pub use vhal::{
    area, AccessMode, AreaId, ChangeMode, PropertyKey, PropertySelector, PropertySpec,
    VehicleAreaType, VehicleGear, VehicleLightState, VehicleProperty, VehicleTurnSignal,
};
pub use wire::{
    cobs_decode, cobs_encode, crc16, decode_frame, encode_frame, HelloMatcher, RawFrame,
};

pub const PROTOCOL_VERSION: &str = "1.0";
pub const FRAME_DELIMITER: u8 = 0x00;
pub const MAX_PAYLOAD: usize = 4096;
pub const MAX_ENCODED: usize = 4118;
/// Worst-case wire packet length including optional leading delimiter,
/// maximum COBS payload, and trailing delimiter.
pub const MAX_PACKET: usize = MAX_ENCODED + 2;

pub const KIND_HELLO: u8 = 0x01;
pub const KIND_MANIFEST: u8 = 0x02;
pub const KIND_OBSERVATION: u8 = 0x03;
pub const KIND_HEARTBEAT: u8 = 0x04;
pub const KIND_SOURCE_STATUS: u8 = 0x05;

/// Complete `HELLO` frame emitted by `starship-vehicled`:
/// leading `0x00`, `COBS(01 00 00 AC FB)`, trailing `0x00`.
pub const HELLO: &[u8] = &[0x00, 0x02, 0x01, 0x01, 0x03, 0xAC, 0xFB, 0x00];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MessageKind {
    Hello = KIND_HELLO,
    Manifest = KIND_MANIFEST,
    Observation = KIND_OBSERVATION,
    Heartbeat = KIND_HEARTBEAT,
    SourceStatus = KIND_SOURCE_STATUS,
}

impl MessageKind {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hello => "HELLO",
            Self::Manifest => "MANIFEST",
            Self::Observation => "OBSERVATION",
            Self::Heartbeat => "HEARTBEAT",
            Self::SourceStatus => "SOURCE_STATUS",
        }
    }
}

impl TryFrom<u8> for MessageKind {
    type Error = Error;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            KIND_HELLO => Ok(Self::Hello),
            KIND_MANIFEST => Ok(Self::Manifest),
            KIND_OBSERVATION => Ok(Self::Observation),
            KIND_HEARTBEAT => Ok(Self::Heartbeat),
            KIND_SOURCE_STATUS => Ok(Self::SourceStatus),
            _ => Err(Error::InvalidKind),
        }
    }
}

impl From<MessageKind> for u8 {
    fn from(kind: MessageKind) -> Self {
        kind as u8
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteMode {
    ListenOnly,
    Enabled,
}

impl WriteMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ListenOnly => "listen_only",
            Self::Enabled => "enabled",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignalKind {
    Boolean,
    Integer,
    Number,
}

impl SignalKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Boolean => "boolean",
            Self::Integer => "integer",
            Self::Number => "number",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Bool,
    U16,
    I16,
    U32,
    I32,
}

impl Encoding {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bool => "bool",
            Self::U16 => "u16",
            Self::I16 => "i16",
            Self::U32 => "u32",
            Self::I32 => "i32",
        }
    }

    pub const fn wire_len(self) -> usize {
        match self {
            Self::Bool => 1,
            Self::U16 | Self::I16 => 2,
            Self::U32 | Self::I32 => 4,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    BufferTooSmall,
    PayloadTooLarge,
    InvalidFrame,
    InvalidCrc,
    InvalidKind,
    InvalidEncoding,
    InvalidValue,
    OutOfRange,
    FormatFailed,
    SessionInactive,
    SourceUnavailable,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let message = match self {
            Self::BufferTooSmall => "destination buffer too small",
            Self::PayloadTooLarge => "payload exceeds MAX_PAYLOAD (4096 bytes)",
            Self::InvalidFrame => "invalid COBS framing or packet length",
            Self::InvalidCrc => "CRC-16 mismatch",
            Self::InvalidKind => "unknown ProtoStar message kind",
            Self::InvalidEncoding => "signal encoding incompatible with value",
            Self::InvalidValue => "invalid or non-finite telemetry value",
            Self::OutOfRange => "telemetry value out of range for wire encoding",
            Self::FormatFailed => "manifest JSON formatting overflowed buffer",
            Self::SessionInactive => "ProtoStar session has not received HELLO",
            Self::SourceUnavailable => "vehicle source continuity is unavailable",
        };
        f.write_str(message)
    }
}

#[cfg(feature = "std")]
impl std::error::Error for Error {}
