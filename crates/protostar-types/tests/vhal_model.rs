use protostar_types::vhal::{
    area, AccessMode, ChangeMode, PropertyKey, PropertySelector, VehicleAreaType, VehicleGear,
    VehicleLightState, VehicleProperty, VehicleTurnSignal,
};
use protostar_types::{CanonicalSignal, SignalKind};

#[test]
fn canonical_signals_roundtrip_with_vhal_property_keys() {
    let cases = [
        (
            CanonicalSignal::VehicleSpeed,
            "vehicle.speed",
            VehicleProperty::PerfVehicleSpeed,
            area::GLOBAL,
        ),
        (
            CanonicalSignal::EngineRpm,
            "engine.rpm",
            VehicleProperty::EngineRpm,
            area::GLOBAL,
        ),
        (
            CanonicalSignal::DriverDoorAjar,
            "doors.driver.ajar",
            VehicleProperty::DoorPos,
            area::DOOR_ROW_1_LEFT,
        ),
        (
            CanonicalSignal::DriverDoorLocked,
            "doors.driver.locked",
            VehicleProperty::DoorLock,
            area::DOOR_ROW_1_LEFT,
        ),
    ];

    for (canonical, legacy, prop, expected_area) in cases {
        let key = canonical.property_key();
        assert_eq!(key, PropertyKey::new(prop, expected_area));
        assert!(key.is_valid());
        assert_eq!(key.to_canonical(), Some(canonical));
        assert_eq!(key.legacy_name(), Some(legacy));
        assert_eq!(PropertyKey::parse_signal_name(legacy), Some(key));
        assert_eq!(CanonicalSignal::try_from(key), Ok(canonical));
        assert_eq!(PropertyKey::from(canonical), key);
    }
}

#[test]
fn zoned_signal_names_and_area_bitmasks_parse_and_format() {
    let driver_door = PropertyKey::parse_signal_name("doors.ajar@row1_left").unwrap();
    assert_eq!(
        driver_door,
        PropertyKey::new(VehicleProperty::DoorPos, area::DOOR_ROW_1_LEFT)
    );
    assert_eq!(driver_door.to_canonical(), Some(CanonicalSignal::DriverDoorAjar));
    assert_eq!(format!("{driver_door}"), "doors.ajar@row1_left");

    let passenger_door = PropertyKey::parse_signal_name("doors.ajar@row1_right").unwrap();
    assert_eq!(
        passenger_door,
        PropertyKey::new(VehicleProperty::DoorPos, area::DOOR_ROW_1_RIGHT)
    );
    assert_eq!(passenger_door.to_canonical(), None);
    assert_eq!(format!("{passenger_door}"), "doors.ajar@row1_right");

    let rear_hex = PropertyKey::parse_signal_name("doors.locked@0x10").unwrap();
    assert_eq!(
        rear_hex,
        PropertyKey::new(VehicleProperty::DoorLock, area::DOOR_ROW_2_LEFT)
    );
    assert_eq!(format!("{rear_hex}"), "doors.locked@row2_left");

    let combined_mask = PropertyKey::new(
        VehicleProperty::DoorLock,
        area::DOOR_ROW_1_LEFT | area::DOOR_ROW_1_RIGHT,
    );
    assert!(combined_mask.is_valid());
    assert_eq!(format!("{combined_mask}"), "doors.locked@0x5");
    assert_eq!(
        PropertyKey::parse_signal_name("doors.locked@0x5"),
        Some(combined_mask)
    );

    let tire_fl = PropertyKey::parse_signal_name("tires.pressure@front_left").unwrap();
    assert_eq!(
        tire_fl,
        PropertyKey::new(VehicleProperty::TirePressure, area::WHEEL_LEFT_FRONT)
    );
    assert_eq!(format!("{tire_fl}"), "tires.pressure@front_left");

    let hvac_driver = PropertyKey::parse_signal_name("hvac.temperature_set@row1_left").unwrap();
    assert_eq!(
        hvac_driver,
        PropertyKey::new(VehicleProperty::HvacTemperatureSet, area::SEAT_ROW_1_LEFT)
    );
    assert_eq!(format!("{hvac_driver}"), "hvac.temperature_set@row1_left");

    // Global properties reject non-zero areas; zoned properties reject zero or out-of-mask bits.
    assert!(PropertyKey::parse_signal_name("vehicle.speed@row1_left").is_none());
    assert!(PropertyKey::parse_signal_name("doors.ajar").is_none());
    assert!(PropertyKey::parse_signal_name("doors.ajar@0").is_none());
    assert!(PropertyKey::parse_signal_name("tires.pressure@0x100").is_none());
    assert!(!PropertyKey::new(VehicleProperty::PerfVehicleSpeed, 1).is_valid());
    assert!(!PropertyKey::new(VehicleProperty::DoorPos, 0).is_valid());
}

#[test]
fn property_specs_and_aosp_ids_are_consistent() {
    for &prop in VehicleProperty::ALL {
        let spec = prop.spec();
        assert_eq!(spec.property, prop);
        assert_eq!(spec.id, prop.aosp_id());
        assert_eq!(VehicleProperty::from_aosp_id(spec.id), Some(prop));
        assert_eq!(VehicleProperty::from_name(spec.name), Some(prop));
        assert_eq!(VehicleProperty::from_vhal_name(spec.vhal_name), Some(prop));
        assert_eq!(
            VehicleAreaType::from_str(spec.area_type.as_str()),
            Some(spec.area_type)
        );
        assert_eq!(AccessMode::from_str(spec.access.as_str()), Some(spec.access));
        assert_eq!(
            ChangeMode::from_str(spec.change_mode.as_str()),
            Some(spec.change_mode)
        );
    }

    assert_eq!(VehicleProperty::PerfVehicleSpeed.value_kind(), SignalKind::Number);
    assert_eq!(VehicleProperty::PerfVehicleSpeed.change_mode(), ChangeMode::Continuous);
    assert!(VehicleProperty::PerfVehicleSpeed.requires_freshness());

    assert_eq!(VehicleProperty::DoorLock.access(), AccessMode::ReadWrite);
    assert!(VehicleProperty::DoorLock.access().allows_read());
    assert!(VehicleProperty::DoorLock.access().allows_write());

    assert_eq!(VehicleProperty::HvacTemperatureSet.access(), AccessMode::ReadWrite);
    assert_eq!(VehicleProperty::HvacTemperatureSet.area_type(), VehicleAreaType::Hvac);

    assert!(VehicleGear::is_known(VehicleGear::DRIVE));
    assert_eq!(VehicleGear::label(VehicleGear::PARK), Some("P"));
    assert!(VehicleTurnSignal::is_valid(VehicleTurnSignal::LEFT));
    assert!(VehicleLightState::is_valid(VehicleLightState::DAYTIME_RUNNING));
}

#[test]
fn property_selectors_match_all_areas_and_exact_areas() {
    let all_doors = PropertySelector::parse("doors.ajar").unwrap();
    assert_eq!(all_doors, PropertySelector::AllAreas(VehicleProperty::DoorPos));
    assert!(all_doors.matches_signal_name("doors.driver.ajar"));
    assert!(all_doors.matches_signal_name("doors.ajar@row1_left"));
    assert!(all_doors.matches_signal_name("doors.ajar@row1_right"));
    assert!(all_doors.matches_signal_name("doors.ajar@rear"));
    assert!(!all_doors.matches_signal_name("doors.driver.locked"));

    let driver_only = PropertySelector::parse("doors.driver.ajar").unwrap();
    let row1_left = PropertySelector::parse("doors.ajar@row1_left").unwrap();
    assert_eq!(driver_only, row1_left);
    assert!(driver_only.matches_signal_name("doors.driver.ajar"));
    assert!(driver_only.matches_signal_name("doors.ajar@row1_left"));
    assert!(!driver_only.matches_signal_name("doors.ajar@row1_right"));

    let gear = PropertySelector::parse("transmission.gear").unwrap();
    assert_eq!(
        gear,
        PropertySelector::Exact(PropertyKey::global(VehicleProperty::GearSelection))
    );
    assert!(gear.matches_signal_name("transmission.gear"));
    assert!(!gear.matches_signal_name("vehicle.speed"));
}
