//! Canonical vehicle readings shared by ProtoStar profiles and state consumers.

use crate::protostar::{Signal, SignalKind};
use protostar_types::signals::CanonicalSignal;
use serde_json::Value;

/// Signal identity is independent of an adapter's numeric wire ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VehicleSignal {
    Chassis(ChassisSignal),
    Engine(EngineSignal),
    Security(SecuritySignal),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChassisSignal {
    Speed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineSignal {
    Rpm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecuritySignal {
    DriverDoorAjar,
    DriverDoorLocked,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum VehicleValue {
    SpeedKmh(f64),
    EngineRpm(u64),
    DriverDoorAjar(bool),
    DriverDoorLocked(bool),
}

impl From<VehicleSignal> for CanonicalSignal {
    fn from(signal: VehicleSignal) -> Self {
        match signal {
            VehicleSignal::Chassis(ChassisSignal::Speed) => Self::VehicleSpeed,
            VehicleSignal::Engine(EngineSignal::Rpm) => Self::EngineRpm,
            VehicleSignal::Security(SecuritySignal::DriverDoorAjar) => Self::DriverDoorAjar,
            VehicleSignal::Security(SecuritySignal::DriverDoorLocked) => Self::DriverDoorLocked,
        }
    }
}

impl From<CanonicalSignal> for VehicleSignal {
    fn from(signal: CanonicalSignal) -> Self {
        match signal {
            CanonicalSignal::VehicleSpeed => Self::Chassis(ChassisSignal::Speed),
            CanonicalSignal::EngineRpm => Self::Engine(EngineSignal::Rpm),
            CanonicalSignal::DriverDoorAjar => Self::Security(SecuritySignal::DriverDoorAjar),
            CanonicalSignal::DriverDoorLocked => Self::Security(SecuritySignal::DriverDoorLocked),
        }
    }
}

impl VehicleSignal {
    pub const ALL: &'static [Self] = &[
        Self::Chassis(ChassisSignal::Speed),
        Self::Engine(EngineSignal::Rpm),
        Self::Security(SecuritySignal::DriverDoorAjar),
        Self::Security(SecuritySignal::DriverDoorLocked),
    ];

    pub const fn name(self) -> &'static str {
        CanonicalSignal::name(match self {
            Self::Chassis(ChassisSignal::Speed) => CanonicalSignal::VehicleSpeed,
            Self::Engine(EngineSignal::Rpm) => CanonicalSignal::EngineRpm,
            Self::Security(SecuritySignal::DriverDoorAjar) => CanonicalSignal::DriverDoorAjar,
            Self::Security(SecuritySignal::DriverDoorLocked) => CanonicalSignal::DriverDoorLocked,
        })
    }

    pub fn from_name(name: &str) -> Option<Self> {
        CanonicalSignal::from_name(name).map(Self::from)
    }

    /// Check that a wire declaration has the semantics of this canonical name.
    pub fn accepts_definition(self, signal: &Signal) -> bool {
        if !signal.valid_definition() {
            return false;
        }
        match self {
            Self::Chassis(ChassisSignal::Speed) => {
                matches!(signal.kind, SignalKind::Number | SignalKind::Integer)
                    && signal.unit.as_deref() == Some("km/h")
                    && signal.stale_after_ms.is_some()
            }
            Self::Engine(EngineSignal::Rpm) => {
                signal.kind == SignalKind::Integer
                    && signal.unit.as_deref() == Some("rpm")
                    && signal.stale_after_ms.is_some()
            }
            Self::Security(SecuritySignal::DriverDoorAjar | SecuritySignal::DriverDoorLocked) => {
                signal.kind == SignalKind::Boolean && signal.unit.is_none()
            }
        }
    }

    /// Interpret a decoded value in canonical units and reject invalid readings.
    pub fn parse_value(self, value: &Value) -> Option<VehicleValue> {
        match self {
            Self::Chassis(ChassisSignal::Speed) => value
                .as_f64()
                .filter(|speed| speed.is_finite() && *speed >= 0.0)
                .map(VehicleValue::SpeedKmh),
            Self::Engine(EngineSignal::Rpm) => value.as_u64().map(VehicleValue::EngineRpm),
            Self::Security(SecuritySignal::DriverDoorAjar) => {
                value.as_bool().map(VehicleValue::DriverDoorAjar)
            }
            Self::Security(SecuritySignal::DriverDoorLocked) => {
                value.as_bool().map(VehicleValue::DriverDoorLocked)
            }
        }
    }
}
