//! Canonical vehicle readings and VHAL-inspired property/area catalog shared by
//! ProtoStar profiles, VHAL bridge sources, policy enforcement, and state consumers.

use crate::protostar::{Signal, SignalKind};
use protostar_types::signals::CanonicalSignal;
pub use protostar_types::vhal::{
    area, AccessMode, AreaId, ChangeMode, PropertyKey, PropertySelector, PropertySpec,
    VehicleAreaType, VehicleGear, VehicleLightState, VehicleProperty, VehicleTurnSignal,
};
pub use protostar_types::SignalKind as PropertyValueKind;
use serde_json::Value;

/// ProtoStar 1.0 legacy signal identity (independent of an adapter's numeric wire ID).
///
/// Retained for 100% backward compatibility with existing consumers (`starship-shell`,
/// `starship-api-examples`, `protostar-bench`). Each variant maps bidirectionally to a
/// VHAL [`PropertyKey`].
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

/// Typed reading for ProtoStar 1.0 [`VehicleSignal`] consumers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum VehicleValue {
    SpeedKmh(f64),
    EngineRpm(u64),
    DriverDoorAjar(bool),
    DriverDoorLocked(bool),
}

/// Typed reading for any VHAL [`VehicleProperty`] across all supported areas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PropertyValue {
    Bool(bool),
    Int(i64),
    Float(f64),
}

impl PropertyValue {
    pub fn to_json(self) -> Option<Value> {
        match self {
            Self::Bool(v) => Some(Value::Bool(v)),
            Self::Int(v) => Some(Value::from(v)),
            Self::Float(v) => serde_json::Number::from_f64(v).map(Value::Number),
        }
    }

    pub fn as_bool(self) -> Option<bool> {
        match self {
            Self::Bool(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_i64(self) -> Option<i64> {
        match self {
            Self::Int(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_f64(self) -> Option<f64> {
        match self {
            Self::Float(v) => Some(v),
            Self::Int(v) => Some(v as f64),
            Self::Bool(_) => None,
        }
    }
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

impl From<VehicleSignal> for PropertyKey {
    fn from(signal: VehicleSignal) -> Self {
        Self::from_canonical(CanonicalSignal::from(signal))
    }
}

impl TryFrom<PropertyKey> for VehicleSignal {
    type Error = ();

    fn try_from(key: PropertyKey) -> Result<Self, Self::Error> {
        key.to_canonical().map(Self::from).ok_or(())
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

    pub const fn property_key(self) -> PropertyKey {
        PropertyKey::from_canonical(match self {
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
        accepts_property_definition(self.property_key(), signal)
    }

    /// Interpret a decoded value in canonical units and reject invalid readings.
    pub fn parse_value(self, value: &Value) -> Option<VehicleValue> {
        match self {
            Self::Chassis(ChassisSignal::Speed) => {
                match parse_property_value(VehicleProperty::PerfVehicleSpeed, value)? {
                    PropertyValue::Float(speed) => Some(VehicleValue::SpeedKmh(speed)),
                    _ => None,
                }
            }
            Self::Engine(EngineSignal::Rpm) => {
                match parse_property_value(VehicleProperty::EngineRpm, value)? {
                    PropertyValue::Int(rpm) => u64::try_from(rpm).ok().map(VehicleValue::EngineRpm),
                    _ => None,
                }
            }
            Self::Security(SecuritySignal::DriverDoorAjar) => {
                match parse_property_value(VehicleProperty::DoorPos, value)? {
                    PropertyValue::Bool(ajar) => Some(VehicleValue::DriverDoorAjar(ajar)),
                    _ => None,
                }
            }
            Self::Security(SecuritySignal::DriverDoorLocked) => {
                match parse_property_value(VehicleProperty::DoorLock, value)? {
                    PropertyValue::Bool(locked) => Some(VehicleValue::DriverDoorLocked(locked)),
                    _ => None,
                }
            }
        }
    }
}

/// Check that a wire manifest declaration matches the VHAL property & area semantics.
pub fn accepts_property_definition(key: PropertyKey, signal: &Signal) -> bool {
    if !key.is_valid() || !signal.valid_definition() {
        return false;
    }
    match key.property {
        VehicleProperty::PerfVehicleSpeed => {
            matches!(signal.kind, SignalKind::Number | SignalKind::Integer)
                && signal.unit.as_deref() == Some("km/h")
                && signal.stale_after_ms.is_some()
        }
        VehicleProperty::EngineRpm => {
            signal.kind == SignalKind::Integer
                && signal.unit.as_deref() == Some("rpm")
                && signal.stale_after_ms.is_some()
        }
        VehicleProperty::DoorPos
        | VehicleProperty::DoorLock
        | VehicleProperty::HazardLightsState => {
            signal.kind == SignalKind::Boolean && signal.unit.is_none()
        }
        VehicleProperty::GearSelection
        | VehicleProperty::TurnSignalState
        | VehicleProperty::HeadlightsState => {
            signal.kind == SignalKind::Integer && signal.unit.is_none()
        }
        VehicleProperty::FuelLevel | VehicleProperty::EvBatteryLevel => {
            matches!(signal.kind, SignalKind::Number | SignalKind::Integer)
                && signal.unit.as_deref() == Some("%")
                && signal.stale_after_ms.is_some()
        }
        VehicleProperty::HvacTemperatureSet => {
            matches!(signal.kind, SignalKind::Number | SignalKind::Integer)
                && matches!(signal.unit.as_deref(), Some("°C" | "C"))
        }
        VehicleProperty::TirePressure => {
            matches!(signal.kind, SignalKind::Number | SignalKind::Integer)
                && signal.unit.as_deref() == Some("kPa")
                && signal.stale_after_ms.is_some()
        }
    }
}

/// Validate and parse a JSON observation value for `property` in canonical units.
pub fn parse_property_value(property: VehicleProperty, value: &Value) -> Option<PropertyValue> {
    match property {
        VehicleProperty::PerfVehicleSpeed => value
            .as_f64()
            .filter(|speed| speed.is_finite() && *speed >= 0.0)
            .map(PropertyValue::Float),
        VehicleProperty::EngineRpm => value
            .as_u64()
            .and_then(|rpm| i64::try_from(rpm).ok())
            .map(PropertyValue::Int),
        VehicleProperty::DoorPos
        | VehicleProperty::DoorLock
        | VehicleProperty::HazardLightsState => value.as_bool().map(PropertyValue::Bool),
        VehicleProperty::GearSelection => value
            .as_i64()
            .and_then(|raw| i32::try_from(raw).ok())
            .filter(|&gear| VehicleGear::is_known(gear))
            .map(|gear| PropertyValue::Int(i64::from(gear))),
        VehicleProperty::FuelLevel | VehicleProperty::EvBatteryLevel => value
            .as_f64()
            .filter(|pct| pct.is_finite() && (0.0..=100.0).contains(pct))
            .map(PropertyValue::Float),
        VehicleProperty::HvacTemperatureSet => value
            .as_f64()
            .filter(|temp| temp.is_finite() && (-40.0..=80.0).contains(temp))
            .map(PropertyValue::Float),
        VehicleProperty::TurnSignalState => value
            .as_i64()
            .and_then(|raw| i32::try_from(raw).ok())
            .filter(|&sig| VehicleTurnSignal::is_valid(sig))
            .map(|sig| PropertyValue::Int(i64::from(sig))),
        VehicleProperty::TirePressure => value
            .as_f64()
            .filter(|kpa| kpa.is_finite() && *kpa >= 0.0)
            .map(PropertyValue::Float),
        VehicleProperty::HeadlightsState => value
            .as_i64()
            .and_then(|raw| i32::try_from(raw).ok())
            .filter(|&light| VehicleLightState::is_valid(light))
            .map(|light| PropertyValue::Int(i64::from(light))),
    }
}

/// Returns `true` if `name` is a known legacy signal name, canonical VHAL property name,
/// zoned property name (`prop@area`), or property-wide policy selector.
pub fn is_known_signal_selector(name: &str) -> bool {
    PropertySelector::parse(name).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protostar::Encoding;
    use serde_json::json;

    #[test]
    fn vhal_property_definitions_and_values_validate_accurately() {
        let speed_sig = Signal {
            id: 1,
            kind: SignalKind::Number,
            encoding: Encoding::U16,
            scale: Some(0.01),
            unit: Some("km/h".to_owned()),
            stale_after_ms: Some(750),
        };
        assert!(accepts_property_definition(
            PropertyKey::global(VehicleProperty::PerfVehicleSpeed),
            &speed_sig
        ));
        assert!(!accepts_property_definition(
            PropertyKey::new(VehicleProperty::PerfVehicleSpeed, 1),
            &speed_sig
        ));

        let tire_sig = Signal {
            id: 10,
            kind: SignalKind::Number,
            encoding: Encoding::U16,
            scale: Some(0.1),
            unit: Some("kPa".to_owned()),
            stale_after_ms: Some(5000),
        };
        let fl = PropertyKey::new(VehicleProperty::TirePressure, area::WHEEL_LEFT_FRONT);
        assert!(accepts_property_definition(fl, &tire_sig));
        assert_eq!(
            parse_property_value(VehicleProperty::TirePressure, &json!(235.5)),
            Some(PropertyValue::Float(235.5))
        );
        assert_eq!(
            parse_property_value(VehicleProperty::TirePressure, &json!(-1.0)),
            None
        );

        assert_eq!(
            parse_property_value(VehicleProperty::GearSelection, &json!(VehicleGear::DRIVE)),
            Some(PropertyValue::Int(i64::from(VehicleGear::DRIVE)))
        );
        assert_eq!(
            parse_property_value(VehicleProperty::GearSelection, &json!(99999)),
            None
        );
        assert_eq!(
            parse_property_value(VehicleProperty::EvBatteryLevel, &json!(82.5)),
            Some(PropertyValue::Float(82.5))
        );
        assert_eq!(
            parse_property_value(VehicleProperty::EvBatteryLevel, &json!(101.0)),
            None
        );
        assert_eq!(
            parse_property_value(VehicleProperty::HvacTemperatureSet, &json!(21.5)),
            Some(PropertyValue::Float(21.5))
        );
        assert_eq!(
            parse_property_value(VehicleProperty::TurnSignalState, &json!(VehicleTurnSignal::LEFT)),
            Some(PropertyValue::Int(i64::from(VehicleTurnSignal::LEFT)))
        );
        assert_eq!(
            parse_property_value(VehicleProperty::HazardLightsState, &json!(true)),
            Some(PropertyValue::Bool(true))
        );
        assert_eq!(
            parse_property_value(
                VehicleProperty::HeadlightsState,
                &json!(VehicleLightState::ON)
            ),
            Some(PropertyValue::Int(i64::from(VehicleLightState::ON)))
        );
    }
}
