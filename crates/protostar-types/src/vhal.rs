//! Android VHAL-inspired **Property + Area + Access + ChangeMode** vehicle data model.
//!
//! Pure `#![no_std]` Rust with zero runtime dependencies and zero Binder/AIDL coupling.
//! Numeric property IDs and area bitmasks follow AOSP `VehicleProperty` / `VehicleArea*`
//! conventions while maintaining bidirectional compatibility with ProtoStar 1.0 wire names.

use core::fmt::{self, Write};

use crate::{signals::CanonicalSignal, SignalKind};

/// Area bitmask identifier (matches Android VHAL `areaId` semantics).
///
/// For [`VehicleAreaType::Global`] properties, `AreaId` is always [`area::GLOBAL`] (`0`).
/// For zoned properties (`Door`, `Seat`, `Window`, `Wheel`, `Mirror`, `Hvac`), `AreaId` is
/// a non-zero bitmask from [`area`].
pub type AreaId = u32;

/// Vehicle area category modeled after Android VHAL `VehicleArea`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u32)]
pub enum VehicleAreaType {
    Global = 0x0100_0000,
    Window = 0x0300_0000,
    Mirror = 0x0400_0000,
    Seat = 0x0500_0000,
    Door = 0x0600_0000,
    Wheel = 0x0700_0000,
    Hvac = 0x0800_0000,
}

impl VehicleAreaType {
    pub const ALL: &'static [Self] = &[
        Self::Global,
        Self::Door,
        Self::Seat,
        Self::Window,
        Self::Wheel,
        Self::Mirror,
        Self::Hvac,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Door => "door",
            Self::Seat => "seat",
            Self::Window => "window",
            Self::Wheel => "wheel",
            Self::Mirror => "mirror",
            Self::Hvac => "hvac",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "global" => Some(Self::Global),
            "door" => Some(Self::Door),
            "seat" => Some(Self::Seat),
            "window" => Some(Self::Window),
            "wheel" => Some(Self::Wheel),
            "mirror" => Some(Self::Mirror),
            "hvac" => Some(Self::Hvac),
            _ => None,
        }
    }

    /// AOSP `VehicleArea` mask bits encoded in standard property IDs.
    ///
    /// Note: in AOSP VHAL, HVAC zone properties share `VehicleArea::SEAT` (`0x0500_0000`)
    /// bitmasks for per-seat climate zones.
    pub const fn aosp_area_mask(self) -> u32 {
        match self {
            Self::Global => 0x0100_0000,
            Self::Window => 0x0300_0000,
            Self::Mirror => 0x0400_0000,
            Self::Seat | Self::Hvac => 0x0500_0000,
            Self::Door => 0x0600_0000,
            Self::Wheel => 0x0700_0000,
        }
    }
}

/// Standard VHAL area bitmask constants and name parsing/formatting helpers.
pub mod area {
    use super::{AreaId, VehicleAreaType};

    /// Global (non-zoned) area identifier.
    pub const GLOBAL: AreaId = 0x0000_0000;

    // Android VehicleAreaDoor bitmasks.
    pub const DOOR_ROW_1_LEFT: AreaId = 0x0000_0001;
    pub const DOOR_ROW_1_RIGHT: AreaId = 0x0000_0004;
    pub const DOOR_ROW_2_LEFT: AreaId = 0x0000_0010;
    pub const DOOR_ROW_2_RIGHT: AreaId = 0x0000_0040;
    pub const DOOR_ROW_3_LEFT: AreaId = 0x0000_0100;
    pub const DOOR_ROW_3_RIGHT: AreaId = 0x0000_0400;
    pub const DOOR_HOOD: AreaId = 0x1000_0000;
    pub const DOOR_REAR: AreaId = 0x2000_0000;
    pub const DOOR_ALL_MASK: AreaId = DOOR_ROW_1_LEFT
        | DOOR_ROW_1_RIGHT
        | DOOR_ROW_2_LEFT
        | DOOR_ROW_2_RIGHT
        | DOOR_ROW_3_LEFT
        | DOOR_ROW_3_RIGHT
        | DOOR_HOOD
        | DOOR_REAR;

    // Android VehicleAreaSeat bitmasks (also used for HVAC climate zones).
    pub const SEAT_ROW_1_LEFT: AreaId = 0x0000_0001;
    pub const SEAT_ROW_1_CENTER: AreaId = 0x0000_0002;
    pub const SEAT_ROW_1_RIGHT: AreaId = 0x0000_0004;
    pub const SEAT_ROW_2_LEFT: AreaId = 0x0000_0010;
    pub const SEAT_ROW_2_CENTER: AreaId = 0x0000_0020;
    pub const SEAT_ROW_2_RIGHT: AreaId = 0x0000_0040;
    pub const SEAT_ROW_3_LEFT: AreaId = 0x0000_0100;
    pub const SEAT_ROW_3_CENTER: AreaId = 0x0000_0200;
    pub const SEAT_ROW_3_RIGHT: AreaId = 0x0000_0400;
    pub const SEAT_ALL_MASK: AreaId = SEAT_ROW_1_LEFT
        | SEAT_ROW_1_CENTER
        | SEAT_ROW_1_RIGHT
        | SEAT_ROW_2_LEFT
        | SEAT_ROW_2_CENTER
        | SEAT_ROW_2_RIGHT
        | SEAT_ROW_3_LEFT
        | SEAT_ROW_3_CENTER
        | SEAT_ROW_3_RIGHT;

    // Android VehicleAreaWindow bitmasks.
    pub const WINDOW_FRONT_WINDSHIELD: AreaId = 0x0000_0001;
    pub const WINDOW_REAR_WINDSHIELD: AreaId = 0x0000_0002;
    pub const WINDOW_ROW_1_LEFT: AreaId = 0x0000_0010;
    pub const WINDOW_ROW_1_RIGHT: AreaId = 0x0000_0040;
    pub const WINDOW_ROW_2_LEFT: AreaId = 0x0000_0100;
    pub const WINDOW_ROW_2_RIGHT: AreaId = 0x0000_0400;
    pub const WINDOW_ROW_3_LEFT: AreaId = 0x0000_1000;
    pub const WINDOW_ROW_3_RIGHT: AreaId = 0x0000_4000;
    pub const WINDOW_ROOF_TOP_1: AreaId = 0x0001_0000;
    pub const WINDOW_ROOF_TOP_2: AreaId = 0x0002_0000;
    pub const WINDOW_ALL_MASK: AreaId = WINDOW_FRONT_WINDSHIELD
        | WINDOW_REAR_WINDSHIELD
        | WINDOW_ROW_1_LEFT
        | WINDOW_ROW_1_RIGHT
        | WINDOW_ROW_2_LEFT
        | WINDOW_ROW_2_RIGHT
        | WINDOW_ROW_3_LEFT
        | WINDOW_ROW_3_RIGHT
        | WINDOW_ROOF_TOP_1
        | WINDOW_ROOF_TOP_2;

    // Android VehicleAreaWheel bitmasks.
    pub const WHEEL_UNKNOWN: AreaId = 0x0000_0000;
    pub const WHEEL_LEFT_FRONT: AreaId = 0x0000_0001;
    pub const WHEEL_RIGHT_FRONT: AreaId = 0x0000_0002;
    pub const WHEEL_LEFT_REAR: AreaId = 0x0000_0004;
    pub const WHEEL_RIGHT_REAR: AreaId = 0x0000_0008;
    pub const WHEEL_ALL_MASK: AreaId =
        WHEEL_LEFT_FRONT | WHEEL_RIGHT_FRONT | WHEEL_LEFT_REAR | WHEEL_RIGHT_REAR;

    // Android VehicleAreaMirror bitmasks.
    pub const MIRROR_DRIVER_LEFT: AreaId = 0x0000_0001;
    pub const MIRROR_DRIVER_RIGHT: AreaId = 0x0000_0002;
    pub const MIRROR_DRIVER_CENTER: AreaId = 0x0000_0004;
    pub const MIRROR_ALL_MASK: AreaId =
        MIRROR_DRIVER_LEFT | MIRROR_DRIVER_RIGHT | MIRROR_DRIVER_CENTER;

    /// Validate that `area_id` is legal for `area_type`.
    pub const fn is_valid(area_type: VehicleAreaType, area_id: AreaId) -> bool {
        match area_type {
            VehicleAreaType::Global => area_id == GLOBAL,
            VehicleAreaType::Door => area_id != 0 && (area_id & !DOOR_ALL_MASK) == 0,
            VehicleAreaType::Seat | VehicleAreaType::Hvac => {
                area_id != 0 && (area_id & !SEAT_ALL_MASK) == 0
            }
            VehicleAreaType::Window => area_id != 0 && (area_id & !WINDOW_ALL_MASK) == 0,
            VehicleAreaType::Wheel => area_id != 0 && (area_id & !WHEEL_ALL_MASK) == 0,
            VehicleAreaType::Mirror => area_id != 0 && (area_id & !MIRROR_ALL_MASK) == 0,
        }
    }

    /// Canonical human-readable suffix for single-zone area IDs (used in `prop@area` names).
    pub const fn name(area_type: VehicleAreaType, area_id: AreaId) -> Option<&'static str> {
        match (area_type, area_id) {
            (VehicleAreaType::Global, GLOBAL) => Some("global"),
            (VehicleAreaType::Door, DOOR_ROW_1_LEFT) => Some("row1_left"),
            (VehicleAreaType::Door, DOOR_ROW_1_RIGHT) => Some("row1_right"),
            (VehicleAreaType::Door, DOOR_ROW_2_LEFT) => Some("row2_left"),
            (VehicleAreaType::Door, DOOR_ROW_2_RIGHT) => Some("row2_right"),
            (VehicleAreaType::Door, DOOR_ROW_3_LEFT) => Some("row3_left"),
            (VehicleAreaType::Door, DOOR_ROW_3_RIGHT) => Some("row3_right"),
            (VehicleAreaType::Door, DOOR_HOOD) => Some("hood"),
            (VehicleAreaType::Door, DOOR_REAR) => Some("rear"),
            (VehicleAreaType::Seat | VehicleAreaType::Hvac, SEAT_ROW_1_LEFT) => Some("row1_left"),
            (VehicleAreaType::Seat | VehicleAreaType::Hvac, SEAT_ROW_1_CENTER) => {
                Some("row1_center")
            }
            (VehicleAreaType::Seat | VehicleAreaType::Hvac, SEAT_ROW_1_RIGHT) => Some("row1_right"),
            (VehicleAreaType::Seat | VehicleAreaType::Hvac, SEAT_ROW_2_LEFT) => Some("row2_left"),
            (VehicleAreaType::Seat | VehicleAreaType::Hvac, SEAT_ROW_2_CENTER) => {
                Some("row2_center")
            }
            (VehicleAreaType::Seat | VehicleAreaType::Hvac, SEAT_ROW_2_RIGHT) => Some("row2_right"),
            (VehicleAreaType::Seat | VehicleAreaType::Hvac, SEAT_ROW_3_LEFT) => Some("row3_left"),
            (VehicleAreaType::Seat | VehicleAreaType::Hvac, SEAT_ROW_3_CENTER) => {
                Some("row3_center")
            }
            (VehicleAreaType::Seat | VehicleAreaType::Hvac, SEAT_ROW_3_RIGHT) => Some("row3_right"),
            (VehicleAreaType::Window, WINDOW_FRONT_WINDSHIELD) => Some("front_windshield"),
            (VehicleAreaType::Window, WINDOW_REAR_WINDSHIELD) => Some("rear_windshield"),
            (VehicleAreaType::Window, WINDOW_ROW_1_LEFT) => Some("row1_left"),
            (VehicleAreaType::Window, WINDOW_ROW_1_RIGHT) => Some("row1_right"),
            (VehicleAreaType::Window, WINDOW_ROW_2_LEFT) => Some("row2_left"),
            (VehicleAreaType::Window, WINDOW_ROW_2_RIGHT) => Some("row2_right"),
            (VehicleAreaType::Window, WINDOW_ROW_3_LEFT) => Some("row3_left"),
            (VehicleAreaType::Window, WINDOW_ROW_3_RIGHT) => Some("row3_right"),
            (VehicleAreaType::Window, WINDOW_ROOF_TOP_1) => Some("roof_top_1"),
            (VehicleAreaType::Window, WINDOW_ROOF_TOP_2) => Some("roof_top_2"),
            (VehicleAreaType::Wheel, WHEEL_LEFT_FRONT) => Some("front_left"),
            (VehicleAreaType::Wheel, WHEEL_RIGHT_FRONT) => Some("front_right"),
            (VehicleAreaType::Wheel, WHEEL_LEFT_REAR) => Some("rear_left"),
            (VehicleAreaType::Wheel, WHEEL_RIGHT_REAR) => Some("rear_right"),
            (VehicleAreaType::Mirror, MIRROR_DRIVER_LEFT) => Some("driver_left"),
            (VehicleAreaType::Mirror, MIRROR_DRIVER_RIGHT) => Some("driver_right"),
            (VehicleAreaType::Mirror, MIRROR_DRIVER_CENTER) => Some("driver_center"),
            _ => None,
        }
    }

    /// Parse a named area suffix (e.g. `"row1_left"`, `"front_left"`) or numeric bitmask
    /// (`"0x1"`, `"4"`) for `area_type`, validating that it matches the area type's legal bits.
    pub fn parse(area_type: VehicleAreaType, raw: &str) -> Option<AreaId> {
        let parsed = match area_type {
            VehicleAreaType::Global => match raw {
                "global" => Some(GLOBAL),
                _ => parse_u32(raw),
            },
            VehicleAreaType::Door => match raw {
                "row1_left" | "driver" => Some(DOOR_ROW_1_LEFT),
                "row1_right" | "passenger" => Some(DOOR_ROW_1_RIGHT),
                "row2_left" => Some(DOOR_ROW_2_LEFT),
                "row2_right" => Some(DOOR_ROW_2_RIGHT),
                "row3_left" => Some(DOOR_ROW_3_LEFT),
                "row3_right" => Some(DOOR_ROW_3_RIGHT),
                "hood" => Some(DOOR_HOOD),
                "rear" | "trunk" => Some(DOOR_REAR),
                _ => parse_u32(raw),
            },
            VehicleAreaType::Seat | VehicleAreaType::Hvac => match raw {
                "row1_left" | "driver" => Some(SEAT_ROW_1_LEFT),
                "row1_center" => Some(SEAT_ROW_1_CENTER),
                "row1_right" | "passenger" => Some(SEAT_ROW_1_RIGHT),
                "row2_left" => Some(SEAT_ROW_2_LEFT),
                "row2_center" => Some(SEAT_ROW_2_CENTER),
                "row2_right" => Some(SEAT_ROW_2_RIGHT),
                "row3_left" => Some(SEAT_ROW_3_LEFT),
                "row3_center" => Some(SEAT_ROW_3_CENTER),
                "row3_right" => Some(SEAT_ROW_3_RIGHT),
                _ => parse_u32(raw),
            },
            VehicleAreaType::Window => match raw {
                "front_windshield" => Some(WINDOW_FRONT_WINDSHIELD),
                "rear_windshield" => Some(WINDOW_REAR_WINDSHIELD),
                "row1_left" => Some(WINDOW_ROW_1_LEFT),
                "row1_right" => Some(WINDOW_ROW_1_RIGHT),
                "row2_left" => Some(WINDOW_ROW_2_LEFT),
                "row2_right" => Some(WINDOW_ROW_2_RIGHT),
                "row3_left" => Some(WINDOW_ROW_3_LEFT),
                "row3_right" => Some(WINDOW_ROW_3_RIGHT),
                "roof_top_1" => Some(WINDOW_ROOF_TOP_1),
                "roof_top_2" => Some(WINDOW_ROOF_TOP_2),
                _ => parse_u32(raw),
            },
            VehicleAreaType::Wheel => match raw {
                "front_left" | "left_front" => Some(WHEEL_LEFT_FRONT),
                "front_right" | "right_front" => Some(WHEEL_RIGHT_FRONT),
                "rear_left" | "left_rear" => Some(WHEEL_LEFT_REAR),
                "rear_right" | "right_rear" => Some(WHEEL_RIGHT_REAR),
                _ => parse_u32(raw),
            },
            VehicleAreaType::Mirror => match raw {
                "driver_left" | "left" => Some(MIRROR_DRIVER_LEFT),
                "driver_right" | "right" => Some(MIRROR_DRIVER_RIGHT),
                "driver_center" | "center" => Some(MIRROR_DRIVER_CENTER),
                _ => parse_u32(raw),
            },
        }?;
        is_valid(area_type, parsed).then_some(parsed)
    }

    fn parse_u32(raw: &str) -> Option<u32> {
        if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
            u32::from_str_radix(hex, 16).ok()
        } else {
            raw.parse::<u32>().ok()
        }
    }
}

/// Property read/write permission modeled after Android VHAL `VehiclePropertyAccess`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum AccessMode {
    Read = 0x01,
    Write = 0x02,
    ReadWrite = 0x03,
}

impl AccessMode {
    pub const fn allows_read(self) -> bool {
        matches!(self, Self::Read | Self::ReadWrite)
    }

    pub const fn allows_write(self) -> bool {
        matches!(self, Self::Write | Self::ReadWrite)
    }

    pub const fn aosp_id(self) -> u32 {
        self as u32
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::ReadWrite => "read_write",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "read" => Some(Self::Read),
            "write" => Some(Self::Write),
            "read_write" => Some(Self::ReadWrite),
            _ => None,
        }
    }
}

/// Property update cadence modeled after Android VHAL `VehiclePropertyChangeMode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum ChangeMode {
    Static = 0,
    OnChange = 1,
    Continuous = 2,
}

impl ChangeMode {
    pub const fn aosp_id(self) -> u32 {
        self as u32
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Static => "static",
            Self::OnChange => "on_change",
            Self::Continuous => "continuous",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "static" => Some(Self::Static),
            "on_change" => Some(Self::OnChange),
            "continuous" => Some(Self::Continuous),
            _ => None,
        }
    }
}

/// Standard AOSP `VehicleGear` integer constants for [`VehicleProperty::GearSelection`].
pub struct VehicleGear;

impl VehicleGear {
    pub const UNKNOWN: i32 = 0x0000;
    pub const NEUTRAL: i32 = 0x0001;
    pub const REVERSE: i32 = 0x0002;
    pub const PARK: i32 = 0x0004;
    pub const DRIVE: i32 = 0x0008;
    pub const GEAR_1: i32 = 0x0010;
    pub const GEAR_2: i32 = 0x0020;
    pub const GEAR_3: i32 = 0x0040;
    pub const GEAR_4: i32 = 0x0080;
    pub const GEAR_5: i32 = 0x0100;
    pub const GEAR_6: i32 = 0x0200;
    pub const GEAR_7: i32 = 0x0400;
    pub const GEAR_8: i32 = 0x0800;
    pub const GEAR_9: i32 = 0x1000;

    pub const fn is_known(value: i32) -> bool {
        matches!(
            value,
            Self::UNKNOWN
                | Self::NEUTRAL
                | Self::REVERSE
                | Self::PARK
                | Self::DRIVE
                | Self::GEAR_1
                | Self::GEAR_2
                | Self::GEAR_3
                | Self::GEAR_4
                | Self::GEAR_5
                | Self::GEAR_6
                | Self::GEAR_7
                | Self::GEAR_8
                | Self::GEAR_9
        )
    }

    pub const fn label(value: i32) -> Option<&'static str> {
        match value {
            Self::UNKNOWN => Some("unknown"),
            Self::NEUTRAL => Some("N"),
            Self::REVERSE => Some("R"),
            Self::PARK => Some("P"),
            Self::DRIVE => Some("D"),
            Self::GEAR_1 => Some("1"),
            Self::GEAR_2 => Some("2"),
            Self::GEAR_3 => Some("3"),
            Self::GEAR_4 => Some("4"),
            Self::GEAR_5 => Some("5"),
            Self::GEAR_6 => Some("6"),
            Self::GEAR_7 => Some("7"),
            Self::GEAR_8 => Some("8"),
            Self::GEAR_9 => Some("9"),
            _ => None,
        }
    }
}

/// Standard AOSP `VehicleTurnSignal` constants for [`VehicleProperty::TurnSignalState`].
pub struct VehicleTurnSignal;

impl VehicleTurnSignal {
    pub const NONE: i32 = 0x00;
    pub const RIGHT: i32 = 0x01;
    pub const LEFT: i32 = 0x02;
    pub const BOTH: i32 = Self::RIGHT | Self::LEFT;

    pub const fn is_valid(value: i32) -> bool {
        matches!(value, Self::NONE | Self::RIGHT | Self::LEFT | Self::BOTH)
    }
}

/// Standard AOSP `VehicleLightState` constants for [`VehicleProperty::HeadlightsState`].
pub struct VehicleLightState;

impl VehicleLightState {
    pub const OFF: i32 = 0;
    pub const ON: i32 = 1;
    pub const DAYTIME_RUNNING: i32 = 2;

    pub const fn is_valid(value: i32) -> bool {
        matches!(value, Self::OFF | Self::ON | Self::DAYTIME_RUNNING)
    }
}

/// Canonical automotive properties with standard AOSP VHAL numeric property IDs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u32)]
pub enum VehicleProperty {
    /// Vehicle speed in km/h (AOSP `PERF_VEHICLE_SPEED = 0x11600207`).
    PerfVehicleSpeed = 0x1160_0207,
    /// Engine speed in RPM (AOSP `ENGINE_RPM = 0x11600305`).
    EngineRpm = 0x1160_0305,
    /// Door ajar / position per door area (AOSP `DOOR_POS = 0x16400B00`).
    DoorPos = 0x1640_0B00,
    /// Door lock state per door area (AOSP `DOOR_LOCK = 0x16200B02`).
    DoorLock = 0x1620_0B02,
    /// Selected transmission gear (AOSP `GEAR_SELECTION = 0x11400400`).
    GearSelection = 0x1140_0400,
    /// Fuel tank level percentage `0..=100` (AOSP `FUEL_LEVEL = 0x11600307`).
    FuelLevel = 0x1160_0307,
    /// EV traction battery level percentage `0..=100` (AOSP `EV_BATTERY_LEVEL = 0x11600309`).
    EvBatteryLevel = 0x1160_0309,
    /// HVAC setpoint temperature in °C per climate zone (AOSP `HVAC_TEMPERATURE_SET = 0x15600503`).
    HvacTemperatureSet = 0x1560_0503,
    /// Turn signal indicator bitmask (AOSP `TURN_SIGNAL_STATE = 0x11400408`).
    TurnSignalState = 0x1140_0408,
    /// Hazard lights active flag (AOSP `HAZARD_LIGHTS_STATE = 0x11400E03`).
    HazardLightsState = 0x1140_0E03,
    /// Tire pressure in kPa per wheel area (AOSP `TIRE_PRESSURE = 0x17600309`).
    TirePressure = 0x1760_0309,
    /// Headlights state enum (AOSP `HEADLIGHTS_STATE = 0x11400E00`).
    HeadlightsState = 0x1140_0E00,
}

/// Static metadata specification for a [`VehicleProperty`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PropertySpec {
    pub property: VehicleProperty,
    pub id: u32,
    pub name: &'static str,
    pub vhal_name: &'static str,
    pub area_type: VehicleAreaType,
    pub value_kind: SignalKind,
    pub access: AccessMode,
    pub change_mode: ChangeMode,
    pub unit: Option<&'static str>,
    pub requires_freshness: bool,
}

impl VehicleProperty {
    pub const ALL: &'static [Self] = &[
        Self::PerfVehicleSpeed,
        Self::EngineRpm,
        Self::DoorPos,
        Self::DoorLock,
        Self::GearSelection,
        Self::FuelLevel,
        Self::EvBatteryLevel,
        Self::HvacTemperatureSet,
        Self::TurnSignalState,
        Self::HazardLightsState,
        Self::TirePressure,
        Self::HeadlightsState,
    ];

    pub const fn aosp_id(self) -> u32 {
        self as u32
    }

    pub const fn from_aosp_id(id: u32) -> Option<Self> {
        match id {
            0x1160_0207 => Some(Self::PerfVehicleSpeed),
            0x1160_0305 => Some(Self::EngineRpm),
            0x1640_0B00 => Some(Self::DoorPos),
            0x1620_0B02 => Some(Self::DoorLock),
            0x1140_0400 => Some(Self::GearSelection),
            0x1160_0307 => Some(Self::FuelLevel),
            0x1160_0309 => Some(Self::EvBatteryLevel),
            0x1560_0503 => Some(Self::HvacTemperatureSet),
            0x1140_0408 => Some(Self::TurnSignalState),
            0x1140_0E03 => Some(Self::HazardLightsState),
            0x1760_0309 => Some(Self::TirePressure),
            0x1140_0E00 => Some(Self::HeadlightsState),
            _ => None,
        }
    }

    pub const fn spec(self) -> PropertySpec {
        match self {
            Self::PerfVehicleSpeed => PropertySpec {
                property: self,
                id: self.aosp_id(),
                name: "vehicle.speed",
                vhal_name: "PERF_VEHICLE_SPEED",
                area_type: VehicleAreaType::Global,
                value_kind: SignalKind::Number,
                access: AccessMode::Read,
                change_mode: ChangeMode::Continuous,
                unit: Some("km/h"),
                requires_freshness: true,
            },
            Self::EngineRpm => PropertySpec {
                property: self,
                id: self.aosp_id(),
                name: "engine.rpm",
                vhal_name: "ENGINE_RPM",
                area_type: VehicleAreaType::Global,
                value_kind: SignalKind::Integer,
                access: AccessMode::Read,
                change_mode: ChangeMode::Continuous,
                unit: Some("rpm"),
                requires_freshness: true,
            },
            Self::DoorPos => PropertySpec {
                property: self,
                id: self.aosp_id(),
                name: "doors.ajar",
                vhal_name: "DOOR_POS",
                area_type: VehicleAreaType::Door,
                value_kind: SignalKind::Boolean,
                access: AccessMode::Read,
                change_mode: ChangeMode::OnChange,
                unit: None,
                requires_freshness: false,
            },
            Self::DoorLock => PropertySpec {
                property: self,
                id: self.aosp_id(),
                name: "doors.locked",
                vhal_name: "DOOR_LOCK",
                area_type: VehicleAreaType::Door,
                value_kind: SignalKind::Boolean,
                access: AccessMode::ReadWrite,
                change_mode: ChangeMode::OnChange,
                unit: None,
                requires_freshness: false,
            },
            Self::GearSelection => PropertySpec {
                property: self,
                id: self.aosp_id(),
                name: "transmission.gear",
                vhal_name: "GEAR_SELECTION",
                area_type: VehicleAreaType::Global,
                value_kind: SignalKind::Integer,
                access: AccessMode::Read,
                change_mode: ChangeMode::OnChange,
                unit: None,
                requires_freshness: false,
            },
            Self::FuelLevel => PropertySpec {
                property: self,
                id: self.aosp_id(),
                name: "fuel.level",
                vhal_name: "FUEL_LEVEL",
                area_type: VehicleAreaType::Global,
                value_kind: SignalKind::Number,
                access: AccessMode::Read,
                change_mode: ChangeMode::Continuous,
                unit: Some("%"),
                requires_freshness: true,
            },
            Self::EvBatteryLevel => PropertySpec {
                property: self,
                id: self.aosp_id(),
                name: "ev.battery_level",
                vhal_name: "EV_BATTERY_LEVEL",
                area_type: VehicleAreaType::Global,
                value_kind: SignalKind::Number,
                access: AccessMode::Read,
                change_mode: ChangeMode::Continuous,
                unit: Some("%"),
                requires_freshness: true,
            },
            Self::HvacTemperatureSet => PropertySpec {
                property: self,
                id: self.aosp_id(),
                name: "hvac.temperature_set",
                vhal_name: "HVAC_TEMPERATURE_SET",
                area_type: VehicleAreaType::Hvac,
                value_kind: SignalKind::Number,
                access: AccessMode::ReadWrite,
                change_mode: ChangeMode::OnChange,
                unit: Some("°C"),
                requires_freshness: false,
            },
            Self::TurnSignalState => PropertySpec {
                property: self,
                id: self.aosp_id(),
                name: "lights.turn_signal",
                vhal_name: "TURN_SIGNAL_STATE",
                area_type: VehicleAreaType::Global,
                value_kind: SignalKind::Integer,
                access: AccessMode::Read,
                change_mode: ChangeMode::OnChange,
                unit: None,
                requires_freshness: false,
            },
            Self::HazardLightsState => PropertySpec {
                property: self,
                id: self.aosp_id(),
                name: "lights.hazard",
                vhal_name: "HAZARD_LIGHTS_STATE",
                area_type: VehicleAreaType::Global,
                value_kind: SignalKind::Boolean,
                access: AccessMode::Read,
                change_mode: ChangeMode::OnChange,
                unit: None,
                requires_freshness: false,
            },
            Self::TirePressure => PropertySpec {
                property: self,
                id: self.aosp_id(),
                name: "tires.pressure",
                vhal_name: "TIRE_PRESSURE",
                area_type: VehicleAreaType::Wheel,
                value_kind: SignalKind::Number,
                access: AccessMode::Read,
                change_mode: ChangeMode::Continuous,
                unit: Some("kPa"),
                requires_freshness: true,
            },
            Self::HeadlightsState => PropertySpec {
                property: self,
                id: self.aosp_id(),
                name: "lights.headlights",
                vhal_name: "HEADLIGHTS_STATE",
                area_type: VehicleAreaType::Global,
                value_kind: SignalKind::Integer,
                access: AccessMode::Read,
                change_mode: ChangeMode::OnChange,
                unit: None,
                requires_freshness: false,
            },
        }
    }

    pub const fn name(self) -> &'static str {
        self.spec().name
    }

    pub const fn vhal_name(self) -> &'static str {
        self.spec().vhal_name
    }

    pub const fn area_type(self) -> VehicleAreaType {
        self.spec().area_type
    }

    pub const fn value_kind(self) -> SignalKind {
        self.spec().value_kind
    }

    pub const fn access(self) -> AccessMode {
        self.spec().access
    }

    pub const fn change_mode(self) -> ChangeMode {
        self.spec().change_mode
    }

    pub const fn unit(self) -> Option<&'static str> {
        self.spec().unit
    }

    pub const fn requires_freshness(self) -> bool {
        self.spec().requires_freshness
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "vehicle.speed" => Some(Self::PerfVehicleSpeed),
            "engine.rpm" => Some(Self::EngineRpm),
            "doors.ajar" => Some(Self::DoorPos),
            "doors.locked" => Some(Self::DoorLock),
            "transmission.gear" => Some(Self::GearSelection),
            "fuel.level" => Some(Self::FuelLevel),
            "ev.battery_level" => Some(Self::EvBatteryLevel),
            "hvac.temperature_set" => Some(Self::HvacTemperatureSet),
            "lights.turn_signal" => Some(Self::TurnSignalState),
            "lights.hazard" => Some(Self::HazardLightsState),
            "tires.pressure" => Some(Self::TirePressure),
            "lights.headlights" => Some(Self::HeadlightsState),
            _ => None,
        }
    }

    pub fn from_vhal_name(name: &str) -> Option<Self> {
        match name {
            "PERF_VEHICLE_SPEED" => Some(Self::PerfVehicleSpeed),
            "ENGINE_RPM" => Some(Self::EngineRpm),
            "DOOR_POS" => Some(Self::DoorPos),
            "DOOR_LOCK" => Some(Self::DoorLock),
            "GEAR_SELECTION" => Some(Self::GearSelection),
            "FUEL_LEVEL" => Some(Self::FuelLevel),
            "EV_BATTERY_LEVEL" => Some(Self::EvBatteryLevel),
            "HVAC_TEMPERATURE_SET" => Some(Self::HvacTemperatureSet),
            "TURN_SIGNAL_STATE" => Some(Self::TurnSignalState),
            "HAZARD_LIGHTS_STATE" => Some(Self::HazardLightsState),
            "TIRE_PRESSURE" => Some(Self::TirePressure),
            "HEADLIGHTS_STATE" => Some(Self::HeadlightsState),
            _ => None,
        }
    }
}

/// Unique `(property, area_id)` address for a vehicle property instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PropertyKey {
    pub property: VehicleProperty,
    pub area_id: AreaId,
}

impl PropertyKey {
    pub const fn new(property: VehicleProperty, area_id: AreaId) -> Self {
        Self { property, area_id }
    }

    pub const fn global(property: VehicleProperty) -> Self {
        Self {
            property,
            area_id: area::GLOBAL,
        }
    }

    pub const fn is_valid(self) -> bool {
        area::is_valid(self.property.area_type(), self.area_id)
    }

    pub const fn spec(self) -> PropertySpec {
        self.property.spec()
    }

    /// Map a ProtoStar 1.0 [`CanonicalSignal`] to its VHAL [`PropertyKey`].
    pub const fn from_canonical(signal: CanonicalSignal) -> Self {
        match signal {
            CanonicalSignal::VehicleSpeed => Self::global(VehicleProperty::PerfVehicleSpeed),
            CanonicalSignal::EngineRpm => Self::global(VehicleProperty::EngineRpm),
            CanonicalSignal::DriverDoorAjar => {
                Self::new(VehicleProperty::DoorPos, area::DOOR_ROW_1_LEFT)
            }
            CanonicalSignal::DriverDoorLocked => {
                Self::new(VehicleProperty::DoorLock, area::DOOR_ROW_1_LEFT)
            }
        }
    }

    /// Map a VHAL [`PropertyKey`] back to a ProtoStar 1.0 [`CanonicalSignal`] when applicable.
    pub const fn to_canonical(self) -> Option<CanonicalSignal> {
        match (self.property, self.area_id) {
            (VehicleProperty::PerfVehicleSpeed, area::GLOBAL) => {
                Some(CanonicalSignal::VehicleSpeed)
            }
            (VehicleProperty::EngineRpm, area::GLOBAL) => Some(CanonicalSignal::EngineRpm),
            (VehicleProperty::DoorPos, area::DOOR_ROW_1_LEFT) => {
                Some(CanonicalSignal::DriverDoorAjar)
            }
            (VehicleProperty::DoorLock, area::DOOR_ROW_1_LEFT) => {
                Some(CanonicalSignal::DriverDoorLocked)
            }
            _ => None,
        }
    }

    /// Legacy ProtoStar 1.0 wire name if this key maps to one of the four v1 canonical signals.
    pub const fn legacy_name(self) -> Option<&'static str> {
        match self.to_canonical() {
            Some(signal) => Some(signal.name()),
            None => None,
        }
    }

    /// Parse either a ProtoStar 1.0 legacy dot name (e.g. `"doors.driver.ajar"`),
    /// a canonical global property name (e.g. `"transmission.gear"`), or a zoned
    /// property name (e.g. `"doors.ajar@row1_left"`, `"tires.pressure@front_left"`,
    /// `"doors.ajar@0x4"`).
    pub fn parse_signal_name(name: &str) -> Option<Self> {
        if let Some(canonical) = CanonicalSignal::from_name(name) {
            return Some(Self::from_canonical(canonical));
        }
        if let Some((prop_name, area_raw)) = name.split_once('@') {
            let property = VehicleProperty::from_name(prop_name)
                .or_else(|| VehicleProperty::from_vhal_name(prop_name))?;
            let area_id = area::parse(property.area_type(), area_raw)?;
            return Some(Self::new(property, area_id));
        }
        let property = VehicleProperty::from_name(name)
            .or_else(|| VehicleProperty::from_vhal_name(name))?;
        if property.area_type() == VehicleAreaType::Global {
            Some(Self::global(property))
        } else {
            None
        }
    }

    /// Write the canonical zoned name (`"vehicle.speed"`, `"doors.ajar@row1_left"`,
    /// or `"doors.ajar@0x5"` for combined bitmasks) into a `#![no_std]` writer.
    pub fn write_zoned_name<W: Write>(self, writer: &mut W) -> fmt::Result {
        writer.write_str(self.property.name())?;
        if self.property.area_type() != VehicleAreaType::Global {
            writer.write_char('@')?;
            if let Some(label) = area::name(self.property.area_type(), self.area_id) {
                writer.write_str(label)?;
            } else {
                write!(writer, "0x{:x}", self.area_id)?;
            }
        }
        Ok(())
    }

    /// Canonical zoned name string (requires `std` feature).
    #[cfg(feature = "std")]
    pub fn zoned_name(self) -> std::string::String {
        let mut out = std::string::String::new();
        let _ = self.write_zoned_name(&mut out);
        out
    }

    /// Wire signal name preserving ProtoStar 1.0 backward compatibility:
    /// returns legacy names (`"doors.driver.ajar"`, `"doors.driver.locked"`, etc.) for v1
    /// canonical keys and canonical zoned names (`"doors.ajar@row1_right"`, etc.) otherwise.
    #[cfg(feature = "std")]
    pub fn wire_name(self) -> std::string::String {
        if let Some(legacy) = self.legacy_name() {
            std::string::String::from(legacy)
        } else {
            self.zoned_name()
        }
    }
}

impl From<CanonicalSignal> for PropertyKey {
    fn from(signal: CanonicalSignal) -> Self {
        Self::from_canonical(signal)
    }
}

impl TryFrom<PropertyKey> for CanonicalSignal {
    type Error = ();

    fn try_from(key: PropertyKey) -> Result<Self, Self::Error> {
        key.to_canonical().ok_or(())
    }
}

impl fmt::Display for PropertyKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_zoned_name(f)
    }
}

/// Policy/subscription matcher for either a specific `(property, area_id)` or all areas
/// of a zoned [`VehicleProperty`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PropertySelector {
    /// Matches a single concrete property + area (e.g. `"vehicle.speed"`,
    /// `"doors.driver.ajar"`, `"doors.ajar@row1_left"`).
    Exact(PropertyKey),
    /// Matches any area of a zoned property (e.g. `"doors.ajar"`, `"tires.pressure"`).
    AllAreas(VehicleProperty),
}

impl PropertySelector {
    /// Parse a policy/subscription pattern into a [`PropertySelector`].
    pub fn parse(pattern: &str) -> Option<Self> {
        if let Some(key) = PropertyKey::parse_signal_name(pattern) {
            return Some(Self::Exact(key));
        }
        let property = VehicleProperty::from_name(pattern)
            .or_else(|| VehicleProperty::from_vhal_name(pattern))?;
        Some(Self::AllAreas(property))
    }

    pub const fn property(self) -> VehicleProperty {
        match self {
            Self::Exact(key) => key.property,
            Self::AllAreas(property) => property,
        }
    }

    pub const fn matches(self, key: PropertyKey) -> bool {
        match self {
            Self::Exact(expected) => {
                expected.property as u32 == key.property as u32 && expected.area_id == key.area_id
            }
            Self::AllAreas(property) => property as u32 == key.property as u32,
        }
    }

    pub fn matches_signal_name(self, signal_name: &str) -> bool {
        PropertyKey::parse_signal_name(signal_name).is_some_and(|key| self.matches(key))
    }
}
