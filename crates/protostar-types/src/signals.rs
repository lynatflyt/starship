use core::fmt::{self, Write};
use core::marker::PhantomData;

use crate::{
    vhal::{AreaId, PropertyKey, VehicleProperty},
    Encoding, Error, SignalKind, WriteMode, PROTOCOL_VERSION,
};

/// Canonical vehicle signals understood by Starship's `starship-vehicled` and UIs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CanonicalSignal {
    VehicleSpeed,
    EngineRpm,
    DriverDoorAjar,
    DriverDoorLocked,
}

impl CanonicalSignal {
    pub const ALL: &'static [Self] = &[
        Self::VehicleSpeed,
        Self::EngineRpm,
        Self::DriverDoorAjar,
        Self::DriverDoorLocked,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::VehicleSpeed => "vehicle.speed",
            Self::EngineRpm => "engine.rpm",
            Self::DriverDoorAjar => "doors.driver.ajar",
            Self::DriverDoorLocked => "doors.driver.locked",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "vehicle.speed" => Some(Self::VehicleSpeed),
            "engine.rpm" => Some(Self::EngineRpm),
            "doors.driver.ajar" => Some(Self::DriverDoorAjar),
            "doors.driver.locked" => Some(Self::DriverDoorLocked),
            _ => None,
        }
    }

    pub const fn unit(self) -> Option<&'static str> {
        match self {
            Self::VehicleSpeed => Some("km/h"),
            Self::EngineRpm => Some("rpm"),
            Self::DriverDoorAjar | Self::DriverDoorLocked => None,
        }
    }

    pub const fn requires_freshness(self) -> bool {
        matches!(self, Self::VehicleSpeed | Self::EngineRpm)
    }

    pub const fn kind(self) -> SignalKind {
        match self {
            Self::VehicleSpeed => SignalKind::Number,
            Self::EngineRpm => SignalKind::Integer,
            Self::DriverDoorAjar | Self::DriverDoorLocked => SignalKind::Boolean,
        }
    }

    pub const fn property_key(self) -> PropertyKey {
        PropertyKey::from_canonical(self)
    }

    pub const fn property(self) -> VehicleProperty {
        self.property_key().property
    }

    pub const fn area_id(self) -> AreaId {
        self.property_key().area_id
    }
}

/// Encoded observation payload value matching one of the ProtoStar 1.0 encodings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObservationValue {
    Bool(bool),
    U16(u16),
    I16(i16),
    U32(u32),
    I32(i32),
}

impl ObservationValue {
    pub const fn encoding(self) -> Encoding {
        match self {
            Self::Bool(_) => Encoding::Bool,
            Self::U16(_) => Encoding::U16,
            Self::I16(_) => Encoding::I16,
            Self::U32(_) => Encoding::U32,
            Self::I32(_) => Encoding::I32,
        }
    }

    pub fn encode_le(self, out: &mut [u8]) -> Result<usize, Error> {
        let width = self.encoding().wire_len();
        if out.len() < width {
            return Err(Error::BufferTooSmall);
        }
        match self {
            Self::Bool(v) => out[0] = u8::from(v),
            Self::U16(v) => out[..2].copy_from_slice(&v.to_le_bytes()),
            Self::I16(v) => out[..2].copy_from_slice(&v.to_le_bytes()),
            Self::U32(v) => out[..4].copy_from_slice(&v.to_le_bytes()),
            Self::I32(v) => out[..4].copy_from_slice(&v.to_le_bytes()),
        }
        Ok(width)
    }
}

/// Trait implemented by typed canonical vehicle signals so firmware can cast/convert
/// vehicle-specific readings and encode them directly against a manifest binding.
pub trait ProtoStarSignal: Copy {
    const CANONICAL: CanonicalSignal;

    fn encode_observation(
        self,
        encoding: Encoding,
        scale: Option<f64>,
    ) -> Result<ObservationValue, Error>;
}

/// Vehicle speed in fixed-point hundredths of a km/h (`0.01 km/h` resolution).
///
/// Construct via `VehicleSpeed::from_kmh_x100(u32)`, `VehicleSpeed::from_whole_kmh(u16)`,
/// `VehicleSpeed::try_from(27.35_f64)`, or `VehicleSpeed::try_from(27.35_f32)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct VehicleSpeed {
    kmh_x100: u32,
}

impl VehicleSpeed {
    pub const fn from_kmh_x100(kmh_x100: u32) -> Self {
        Self { kmh_x100 }
    }

    pub const fn from_whole_kmh(kmh: u16) -> Self {
        Self {
            kmh_x100: (kmh as u32) * 100,
        }
    }

    pub const fn kmh_x100(self) -> u32 {
        self.kmh_x100
    }

    pub fn kmh_f64(self) -> f64 {
        f64::from(self.kmh_x100) / 100.0
    }

    pub fn try_from_kmh_f64(kmh: f64) -> Result<Self, Error> {
        if !kmh.is_finite() || kmh < 0.0 {
            return Err(Error::InvalidValue);
        }
        let scaled = kmh * 100.0 + 0.5;
        if scaled > f64::from(u32::MAX) {
            return Err(Error::OutOfRange);
        }
        Ok(Self {
            kmh_x100: scaled as u32,
        })
    }

    pub fn try_from_kmh_f32(kmh: f32) -> Result<Self, Error> {
        Self::try_from_kmh_f64(f64::from(kmh))
    }
}

impl TryFrom<f64> for VehicleSpeed {
    type Error = Error;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        Self::try_from_kmh_f64(value)
    }
}

impl TryFrom<f32> for VehicleSpeed {
    type Error = Error;

    fn try_from(value: f32) -> Result<Self, Self::Error> {
        Self::try_from_kmh_f32(value)
    }
}

impl From<VehicleSpeed> for f64 {
    fn from(value: VehicleSpeed) -> Self {
        value.kmh_f64()
    }
}

impl ProtoStarSignal for VehicleSpeed {
    const CANONICAL: CanonicalSignal = CanonicalSignal::VehicleSpeed;

    fn encode_observation(
        self,
        encoding: Encoding,
        scale: Option<f64>,
    ) -> Result<ObservationValue, Error> {
        let raw_i64 = match scale {
            None => i64::from((self.kmh_x100 + 50) / 100),
            Some(scale) if (scale - 0.01).abs() <= 1e-12 => i64::from(self.kmh_x100),
            Some(scale) if scale.is_finite() && scale > 0.0 => {
                let raw = (self.kmh_f64() / scale) + 0.5;
                if !raw.is_finite() || raw < 0.0 || raw > i64::MAX as f64 {
                    return Err(Error::OutOfRange);
                }
                raw as i64
            }
            Some(_) => return Err(Error::InvalidValue),
        };
        encode_integer_as(encoding, raw_i64)
    }
}

/// Engine speed in whole revolutions per minute (`rpm`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct EngineRpm(pub u32);

impl EngineRpm {
    pub const fn new(rpm: u32) -> Self {
        Self(rpm)
    }

    pub const fn rpm(self) -> u32 {
        self.0
    }
}

impl From<u16> for EngineRpm {
    fn from(rpm: u16) -> Self {
        Self(u32::from(rpm))
    }
}

impl From<u32> for EngineRpm {
    fn from(rpm: u32) -> Self {
        Self(rpm)
    }
}

impl From<EngineRpm> for u32 {
    fn from(value: EngineRpm) -> Self {
        value.0
    }
}

impl ProtoStarSignal for EngineRpm {
    const CANONICAL: CanonicalSignal = CanonicalSignal::EngineRpm;

    fn encode_observation(
        self,
        encoding: Encoding,
        scale: Option<f64>,
    ) -> Result<ObservationValue, Error> {
        if let Some(scale) = scale {
            if !scale.is_finite() || (scale - 1.0).abs() > 1e-12 {
                return Err(Error::InvalidValue);
            }
        }
        encode_integer_as(encoding, i64::from(self.0))
    }
}

/// Driver door ajar status (`true` = open, `false` = closed).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DriverDoorAjar(pub bool);

impl DriverDoorAjar {
    pub const CLOSED: Self = Self(false);
    pub const OPEN: Self = Self(true);

    pub const fn is_open(self) -> bool {
        self.0
    }
}

impl From<bool> for DriverDoorAjar {
    fn from(ajar: bool) -> Self {
        Self(ajar)
    }
}

impl From<DriverDoorAjar> for bool {
    fn from(value: DriverDoorAjar) -> Self {
        value.0
    }
}

impl ProtoStarSignal for DriverDoorAjar {
    const CANONICAL: CanonicalSignal = CanonicalSignal::DriverDoorAjar;

    fn encode_observation(
        self,
        encoding: Encoding,
        scale: Option<f64>,
    ) -> Result<ObservationValue, Error> {
        if encoding != Encoding::Bool || scale.is_some() {
            return Err(Error::InvalidEncoding);
        }
        Ok(ObservationValue::Bool(self.0))
    }
}

/// Driver door lock status (`true` = locked, `false` = unlocked).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DriverDoorLocked(pub bool);

impl DriverDoorLocked {
    pub const UNLOCKED: Self = Self(false);
    pub const LOCKED: Self = Self(true);

    pub const fn is_locked(self) -> bool {
        self.0
    }
}

impl From<bool> for DriverDoorLocked {
    fn from(locked: bool) -> Self {
        Self(locked)
    }
}

impl From<DriverDoorLocked> for bool {
    fn from(value: DriverDoorLocked) -> Self {
        value.0
    }
}

impl ProtoStarSignal for DriverDoorLocked {
    const CANONICAL: CanonicalSignal = CanonicalSignal::DriverDoorLocked;

    fn encode_observation(
        self,
        encoding: Encoding,
        scale: Option<f64>,
    ) -> Result<ObservationValue, Error> {
        if encoding != Encoding::Bool || scale.is_some() {
            return Err(Error::InvalidEncoding);
        }
        Ok(ObservationValue::Bool(self.0))
    }
}

/// Vehicle bus/source continuity indicator sent via `SOURCE_STATUS`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SourceStatus {
    pub ready: bool,
}

impl SourceStatus {
    pub const UNAVAILABLE: Self = Self { ready: false };
    pub const READY: Self = Self { ready: true };
}

impl From<bool> for SourceStatus {
    fn from(ready: bool) -> Self {
        Self { ready }
    }
}

impl From<SourceStatus> for bool {
    fn from(status: SourceStatus) -> Self {
        status.ready
    }
}

/// Compile-time or static binding pairing a canonical signal type with the
/// profile-specific wire ID, encoding, scale, and freshness interval.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SignalBinding<T: ProtoStarSignal> {
    pub id: u16,
    pub encoding: Encoding,
    pub scale: Option<f64>,
    pub stale_after_ms: Option<u32>,
    _marker: PhantomData<T>,
}

impl<T: ProtoStarSignal> SignalBinding<T> {
    pub const fn new(
        id: u16,
        encoding: Encoding,
        scale: Option<f64>,
        stale_after_ms: Option<u32>,
    ) -> Self {
        Self {
            id,
            encoding,
            scale,
            stale_after_ms,
            _marker: PhantomData,
        }
    }

    pub const fn as_manifest_entry(&self) -> SignalDef {
        SignalDef {
            name: T::CANONICAL.name(),
            id: self.id,
            kind: T::CANONICAL.kind(),
            encoding: self.encoding,
            scale: self.scale,
            unit: T::CANONICAL.unit(),
            stale_after_ms: self.stale_after_ms,
        }
    }
}

/// Static manifest entry convertible directly into the sequence-0 JSON manifest.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SignalDef {
    pub name: &'static str,
    pub id: u16,
    pub kind: SignalKind,
    pub encoding: Encoding,
    pub scale: Option<f64>,
    pub unit: Option<&'static str>,
    pub stale_after_ms: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AdapterInfo<'a> {
    pub name: &'a str,
    pub profile: &'a str,
    pub firmware_version: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ManifestDef<'a> {
    pub adapter: AdapterInfo<'a>,
    pub write_mode: WriteMode,
    pub signals: &'a [SignalDef],
}

impl ManifestDef<'_> {
    /// Render compact UTF-8 manifest JSON into `writer` without heap allocation.
    pub fn write_json<W: Write>(&self, writer: &mut W) -> Result<(), Error> {
        (|| -> fmt::Result {
            writer.write_str("{\"protocol_version\":\"")?;
            write_json_escaped(writer, PROTOCOL_VERSION)?;
            writer.write_str("\",\"adapter\":{\"name\":\"")?;
            write_json_escaped(writer, self.adapter.name)?;
            writer.write_str("\",\"profile\":\"")?;
            write_json_escaped(writer, self.adapter.profile)?;
            writer.write_str("\",\"firmware_version\":\"")?;
            write_json_escaped(writer, self.adapter.firmware_version)?;
            writer.write_str("\"},\"write_mode\":\"")?;
            writer.write_str(self.write_mode.as_str())?;
            writer.write_str("\",\"signals\":{")?;
            for (index, sig) in self.signals.iter().enumerate() {
                if index > 0 {
                    writer.write_char(',')?;
                }
                writer.write_char('"')?;
                write_json_escaped(writer, sig.name)?;
                writer.write_str("\":{\"id\":")?;
                write!(writer, "{}", sig.id)?;
                writer.write_str(",\"type\":\"")?;
                writer.write_str(sig.kind.as_str())?;
                writer.write_str("\",\"encoding\":\"")?;
                writer.write_str(sig.encoding.as_str())?;
                writer.write_char('"')?;
                if let Some(scale) = sig.scale {
                    if !scale.is_finite() || scale <= 0.0 {
                        return Err(fmt::Error);
                    }
                    write!(writer, ",\"scale\":{scale}")?;
                }
                if let Some(unit) = sig.unit {
                    writer.write_str(",\"unit\":\"")?;
                    write_json_escaped(writer, unit)?;
                    writer.write_char('"')?;
                }
                if let Some(stale_after_ms) = sig.stale_after_ms {
                    write!(writer, ",\"stale_after_ms\":{stale_after_ms}")?;
                }
                writer.write_char('}')?;
            }
            writer.write_str("},\"commands\":{}}")
        })()
        .map_err(|_| Error::FormatFailed)
    }

    /// Encode manifest JSON into `buf` and return the written byte slice.
    pub fn encode_json<'b>(&self, buf: &'b mut [u8]) -> Result<&'b [u8], Error> {
        let mut cursor = SliceWriter::new(buf);
        self.write_json(&mut cursor)?;
        let len = cursor.written();
        Ok(&buf[..len])
    }
}

/// Predefined `sim.basic` profile matching the Starship simulator & test suite.
pub mod sim_basic {
    use super::*;

    pub const SPEED: SignalBinding<VehicleSpeed> =
        SignalBinding::new(1, Encoding::U16, Some(0.01), Some(750));
    pub const DOOR: SignalBinding<DriverDoorAjar> =
        SignalBinding::new(2, Encoding::Bool, None, None);
    pub const RPM: SignalBinding<EngineRpm> = SignalBinding::new(3, Encoding::U16, None, Some(750));
    pub const LOCK: SignalBinding<DriverDoorLocked> =
        SignalBinding::new(4, Encoding::Bool, None, None);

    pub const SIGNALS: [SignalDef; 4] = [
        SPEED.as_manifest_entry(),
        DOOR.as_manifest_entry(),
        RPM.as_manifest_entry(),
        LOCK.as_manifest_entry(),
    ];

    pub const MANIFEST: ManifestDef<'static> = ManifestDef {
        adapter: AdapterInfo {
            name: "ProtoStar Bench Simulator",
            profile: "sim.basic",
            firmware_version: "0.1.0",
        },
        write_mode: WriteMode::ListenOnly,
        signals: &SIGNALS,
    };
}

fn encode_integer_as(encoding: Encoding, value: i64) -> Result<ObservationValue, Error> {
    match encoding {
        Encoding::Bool => Err(Error::InvalidEncoding),
        Encoding::U16 => u16::try_from(value)
            .map(ObservationValue::U16)
            .map_err(|_| Error::OutOfRange),
        Encoding::I16 => i16::try_from(value)
            .map(ObservationValue::I16)
            .map_err(|_| Error::OutOfRange),
        Encoding::U32 => u32::try_from(value)
            .map(ObservationValue::U32)
            .map_err(|_| Error::OutOfRange),
        Encoding::I32 => i32::try_from(value)
            .map(ObservationValue::I32)
            .map_err(|_| Error::OutOfRange),
    }
}

fn write_json_escaped<W: Write>(writer: &mut W, text: &str) -> fmt::Result {
    for ch in text.chars() {
        match ch {
            '"' => writer.write_str("\\\"")?,
            '\\' => writer.write_str("\\\\")?,
            '\n' => writer.write_str("\\n")?,
            '\r' => writer.write_str("\\r")?,
            '\t' => writer.write_str("\\t")?,
            c if (c as u32) < 0x20 => write!(writer, "\\u{:04X}", c as u32)?,
            c => writer.write_char(c)?,
        }
    }
    Ok(())
}

struct SliceWriter<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl<'a> SliceWriter<'a> {
    fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn written(&self) -> usize {
        self.pos
    }
}

impl Write for SliceWriter<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let bytes = s.as_bytes();
        if self.pos + bytes.len() > self.buf.len() {
            return Err(fmt::Error);
        }
        self.buf[self.pos..self.pos + bytes.len()].copy_from_slice(bytes);
        self.pos += bytes.len();
        Ok(())
    }
}
