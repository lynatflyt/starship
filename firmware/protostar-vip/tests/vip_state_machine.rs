use protostar_vip::can_decoder::{
    decode_can_frame, CanFrame, CAN_ID_BODY_DOORS, CAN_ID_POWERTRAIN,
};
use protostar_vip::power::{PowerConfig, PowerInputs, PowerState, PowerSupervisor};
use protostar_vip::protostar_types::{
    area, decode_frame, ObservationValue, VehicleGear, VehicleProperty, WriteMode, FRAME_DELIMITER,
    HELLO, KIND_MANIFEST, KIND_OBSERVATION, KIND_SOURCE_STATUS, MAX_PACKET, MAX_PAYLOAD,
};
use protostar_vip::safety_gate::{
    AdasActuationRequest, AdasBounds, ChimeKind, SafetyGate, SafetyInputs, SafetyRejection,
};
use protostar_vip::VipController;

#[test]
fn door_unlock_wake_false_wake_shutdown_and_normal_key_off_holdup() {
    let config = PowerConfig {
        false_wake_can_quiet_ms: 90_000,
        false_wake_shutdown_grace_ms: 5_000,
        key_off_holdup_ms: 20_000,
        ..PowerConfig::default()
    };
    let mut sup = PowerSupervisor::new(config);
    assert_eq!(sup.state(), PowerState::DeepSleepStop2);
    assert!(!sup.outputs().buck_boost_en);
    assert!(sup.outputs().can_standby);

    // 1. Door unlock IRQ wakes MCU from STOP2 and asserts buck_boost_en.
    let out = sup.step(
        1_000,
        PowerInputs {
            door_wake_irq: true,
            can_activity: true,
            ..PowerInputs::default()
        },
    );
    assert_eq!(sup.state(), PowerState::PreBootWake);
    assert!(out.buck_boost_en);
    assert!(!out.can_standby);
    assert!(!out.linux_shutdown_req);

    // 2. False wake: no IGN/ACC and CAN stays quiet for 90 s -> signals Linux shutdown.
    let out = sup.step(91_000, PowerInputs::default());
    assert_eq!(sup.state(), PowerState::FalseWakeCooldown);
    assert!(out.buck_boost_en);
    assert!(out.linux_shutdown_req);

    // 3. After grace period (or Linux ack), drops buck_boost_en and returns to STOP2.
    let out = sup.step(96_000, PowerInputs::default());
    assert_eq!(sup.state(), PowerState::DeepSleepStop2);
    assert!(!out.buck_boost_en);
    assert!(out.can_standby);
    assert!(out.in_stop2_sleep);

    // 4. Normal drive cycle: wake -> IGN ON -> Running -> Key-Off 20 s hold-up -> STOP2.
    sup.step(
        100_000,
        PowerInputs {
            can_activity: true,
            ign_on: true,
            ..PowerInputs::default()
        },
    );
    assert_eq!(sup.state(), PowerState::Running);

    // Starter cranking dip to 7.8 V rides through without dropping buck_boost_en.
    let out = sup.step(
        101_000,
        PowerInputs {
            ign_on: true,
            battery_mv: 7_800,
            ..PowerInputs::default()
        },
    );
    assert_eq!(sup.state(), PowerState::CrankingRideThrough);
    assert!(out.buck_boost_en);

    // Voltage recovers -> back to Running.
    sup.step(
        102_500,
        PowerInputs {
            ign_on: true,
            battery_mv: 13_800,
            linux_heartbeat: true,
            ..PowerInputs::default()
        },
    );
    assert_eq!(sup.state(), PowerState::Running);

    // Key-off: keeps buck_boost_en high during 20 s hold-up for Linux flush/unmount.
    let out = sup.step(
        120_000,
        PowerInputs {
            ign_on: false,
            acc_on: false,
            ..PowerInputs::default()
        },
    );
    assert_eq!(sup.state(), PowerState::KeyOffHoldUp);
    assert!(out.buck_boost_en);
    assert!(out.linux_shutdown_req);

    // At 19 s (before 20 s hold-up expires), power is still held up.
    let out = sup.step(139_000, PowerInputs::default());
    assert_eq!(sup.state(), PowerState::KeyOffHoldUp);
    assert!(out.buck_boost_en);

    // At 20 s, buck_boost_en drops and MCU returns to STOP2.
    let out = sup.step(140_000, PowerInputs::default());
    assert_eq!(sup.state(), PowerState::DeepSleepStop2);
    assert!(!out.buck_boost_en);
    assert!(out.in_stop2_sleep);
}

#[test]
fn reverse_gear_asserts_rvc_mux_and_chime_while_linux_is_still_booting() {
    let mut vip = VipController::default();
    assert!(!vip.bridge.session().is_active());

    // Wake MCU on Body CAN (Linux is still cold-booting, no HELLO yet).
    let mut tx_out = [0u8; MAX_PACKET * 4];
    let reverse_can = CanFrame::standard(CAN_ID_POWERTRAIN as u16, [0, 0, 0x20, 0x03, 1, 0, 0, 0]);
    let (decoded, written) = vip.on_can_frame(&reverse_can, &mut tx_out).unwrap();
    assert_eq!(written, 0); // Session inactive while Linux boots, but RAM cache updated!
    assert_eq!(decoded.len(), 3);
    assert_eq!(vip.bridge.cache().gear, VehicleGear::REVERSE);

    // Tick at t = 25 ms (<50 ms chime, <200 ms RVC mux).
    let tick = vip.tick(
        25,
        PowerInputs {
            can_activity: true,
            ign_on: true,
            ..PowerInputs::default()
        },
    );
    assert_eq!(vip.power.state(), PowerState::Running);
    assert!(tick.safety.rvc_mux_en);
    assert!(tick.safety.chime.active);
    assert_eq!(tick.safety.chime.kind, Some(ChimeKind::Reverse));
}

#[test]
fn watchdog_timeout_triggers_linux_power_cycle_recovery() {
    let config = PowerConfig {
        boot_watchdog_grace_ms: 10_000,
        watchdog_timeout_ms: 4_000,
        recovery_reset_pulse_ms: 500,
        ..PowerConfig::default()
    };
    let mut vip = VipController::new(config, WriteMode::ListenOnly, AdasBounds::default());

    // Boot with IGN ON and establish a ProtoStar session.
    let mut tx_out = [0u8; MAX_PACKET * 4];
    let handshake_len = vip.on_uart_rx(HELLO, &mut tx_out).unwrap().unwrap();
    assert!(handshake_len > 0);
    assert!(vip.bridge.session().is_active());

    vip.tick(
        0,
        PowerInputs {
            ign_on: true,
            ..PowerInputs::default()
        },
    );
    assert_eq!(vip.power.state(), PowerState::Running);

    // Linux sends an initial heartbeat once booted at t = 1_000 ms.
    vip.tick(
        1_000,
        PowerInputs {
            ign_on: true,
            linux_heartbeat: true,
            ..PowerInputs::default()
        },
    );

    // Heartbeat stops -> at t = 5_000 ms (4_000 ms later) watchdog expires and drops buck_boost_en.
    let tick = vip.tick(
        5_000,
        PowerInputs {
            ign_on: true,
            linux_heartbeat: false,
            ..PowerInputs::default()
        },
    );
    assert_eq!(vip.power.state(), PowerState::WatchdogRecoveryReset);
    assert!(!tick.power.buck_boost_en);
    assert_eq!(vip.power.total_watchdog_resets(), 1);
    assert!(!vip.bridge.session().is_active());

    // After 500 ms reset pulse, buck_boost_en re-asserts and Linux reboots.
    let tick = vip.tick(
        5_500,
        PowerInputs {
            ign_on: true,
            linux_heartbeat: false,
            ..PowerInputs::default()
        },
    );
    assert_eq!(vip.power.state(), PowerState::Running);
    assert!(tick.power.buck_boost_en);
}

#[test]
fn can_frame_decodes_to_vhal_and_emits_cobs_crc16_protostar_packets() {
    let mut vip = VipController::default();

    // 1. Handshake with starship-vehicled HELLO -> emits MANIFEST + SOURCE_STATUS.
    let mut handshake_buf = [0u8; MAX_PACKET * 2];
    let handshake_len = vip
        .on_uart_rx(HELLO, &mut handshake_buf)
        .unwrap()
        .expect("HELLO should trigger MANIFEST + SOURCE_STATUS");

    let mut scratch = [0u8; MAX_PAYLOAD + 5];
    let mut packets = handshake_buf[..handshake_len]
        .split(|&b| b == FRAME_DELIMITER)
        .filter(|s| !s.is_empty());

    let manifest_pkt = packets.next().expect("missing MANIFEST packet");
    let manifest_frame = decode_frame(manifest_pkt, &mut scratch).unwrap();
    assert_eq!(manifest_frame.kind, KIND_MANIFEST);
    assert_eq!(manifest_frame.sequence, 0);

    let status_pkt = packets.next().expect("missing SOURCE_STATUS packet");
    let status_frame = decode_frame(status_pkt, &mut scratch).unwrap();
    assert_eq!(status_frame.kind, KIND_SOURCE_STATUS);
    assert_eq!(status_frame.sequence, 1);
    assert_eq!(status_frame.payload, &[1]);
    assert!(packets.next().is_none());

    // 2. Powertrain CAN frame (45.25 km/h = 4525, 2100 rpm, Drive = 3).
    let speed_bytes = 4525u16.to_le_bytes();
    let rpm_bytes = 2100u16.to_le_bytes();
    let pt_frame = CanFrame::standard(
        CAN_ID_POWERTRAIN as u16,
        [
            speed_bytes[0],
            speed_bytes[1],
            rpm_bytes[0],
            rpm_bytes[1],
            3,
            0,
            0,
            0,
        ],
    );

    let mut obs_buf = [0u8; MAX_PACKET * 4];
    let (decoded_pt, obs_len) = vip.on_can_frame(&pt_frame, &mut obs_buf).unwrap();
    assert_eq!(decoded_pt.len(), 3);
    assert!(obs_len > 0);

    // Verify all 3 COBS+CRC-16 OBSERVATION frames decode cleanly.
    let mut obs_packets = obs_buf[..obs_len]
        .split(|&b| b == FRAME_DELIMITER)
        .filter(|s| !s.is_empty());
    let mut seqs = [0u16; 3];
    for seq_slot in &mut seqs {
        let pkt = obs_packets.next().expect("missing OBSERVATION packet");
        let frame = decode_frame(pkt, &mut scratch).unwrap();
        assert_eq!(frame.kind, KIND_OBSERVATION);
        *seq_slot = frame.sequence;
    }
    assert!(obs_packets.next().is_none());
    assert_eq!(seqs, [2, 3, 4]);

    // 3. Body doors CAN frame -> verify VHAL DoorPos + DoorLock area IDs.
    let body_frame = CanFrame::standard(CAN_ID_BODY_DOORS as u16, [0b0000_0001, 0b0000_0010, 0, 0, 0, 0, 0, 0]);
    let decoded_body = decode_can_frame(&body_frame);
    let mut saw_driver_ajar = false;
    let mut saw_pass_locked = false;
    for obs in decoded_body.iter() {
        if obs.property == VehicleProperty::DoorPos
            && obs.area_id == area::DOOR_ROW_1_LEFT
            && obs.value == ObservationValue::Bool(true)
        {
            saw_driver_ajar = true;
        }
        if obs.property == VehicleProperty::DoorLock
            && obs.area_id == area::DOOR_ROW_1_RIGHT
            && obs.value == ObservationValue::Bool(true)
        {
            saw_pass_locked = true;
        }
    }
    assert!(saw_driver_ajar);
    assert!(saw_pass_locked);
}

#[test]
fn safety_gate_enforces_listen_only_bounds_and_driver_override_latch() {
    // Default gate is ListenOnly -> rejects ADAS actuation.
    let mut listen_only = SafetyGate::default();
    let drive_inputs = SafetyInputs {
        gear: VehicleGear::DRIVE,
        ..SafetyInputs::default()
    };
    let valid_cmd = AdasActuationRequest {
        steering_torque_nm: 1.5,
        accel_mps2: 1.0,
    };
    assert_eq!(
        listen_only.validate_adas_command(valid_cmd, drive_inputs, 100),
        Err(SafetyRejection::ListenOnlyMode)
    );

    // Enabled gate enforces physical bounds and driver override latch.
    let mut gate = SafetyGate::new(WriteMode::Enabled, AdasBounds::default());
    assert_eq!(
        gate.validate_adas_command(valid_cmd, drive_inputs, 100),
        Ok(valid_cmd)
    );

    // Out-of-bounds steering torque rejected.
    assert_eq!(
        gate.validate_adas_command(
            AdasActuationRequest {
                steering_torque_nm: 4.5,
                accel_mps2: 0.5,
            },
            drive_inputs,
            120,
        ),
        Err(SafetyRejection::OutOfBoundsTorque)
    );

    // Out-of-bounds deceleration rejected.
    assert_eq!(
        gate.validate_adas_command(
            AdasActuationRequest {
                steering_torque_nm: 0.5,
                accel_mps2: -6.0,
            },
            drive_inputs,
            140,
        ),
        Err(SafetyRejection::OutOfBoundsAccel)
    );

    // Driver brake override disengages, latches, and triggers <50 ms AdasDisengage chime.
    let brake_inputs = SafetyInputs {
        gear: VehicleGear::DRIVE,
        driver_brake_pressed: true,
        ..SafetyInputs::default()
    };
    assert_eq!(
        gate.validate_adas_command(valid_cmd, brake_inputs, 200),
        Err(SafetyRejection::DriverOverride)
    );
    assert!(gate.is_adas_disengaged_latched());

    let out = gate.evaluate(210, brake_inputs);
    assert!(!out.adas_armed);
    assert!(out.adas_disengaged_latched);
    assert!(out.chime.active);
    assert_eq!(out.chime.kind, Some(ChimeKind::AdasDisengage));

    // Even after brake is released, ADAS stays latched off until explicit rearm_adas().
    assert_eq!(
        gate.validate_adas_command(valid_cmd, drive_inputs, 300),
        Err(SafetyRejection::AdasDisengagedLatched)
    );
    gate.rearm_adas(drive_inputs).unwrap();
    assert_eq!(
        gate.validate_adas_command(valid_cmd, drive_inputs, 350),
        Ok(valid_cmd)
    );
}

#[test]
fn manifest_declares_all_emitted_ids_1_through_13_and_matches_starship_protocol() {
    use std::collections::BTreeMap;

    let mut vip = VipController::default();
    let mut handshake_buf = [0u8; MAX_PACKET * 2];
    let handshake_len = vip
        .on_uart_rx(HELLO, &mut handshake_buf)
        .unwrap()
        .expect("HELLO should trigger MANIFEST + SOURCE_STATUS");

    let mut scratch = [0u8; MAX_PAYLOAD + 5];
    let mut packets = handshake_buf[..handshake_len]
        .split(|&b| b == FRAME_DELIMITER)
        .filter(|s| !s.is_empty());

    let manifest_frame = decode_frame(packets.next().unwrap(), &mut scratch).unwrap();
    assert_eq!(manifest_frame.kind, KIND_MANIFEST);

    let manifest: starship_protocol::protostar::Manifest =
        serde_json::from_slice(manifest_frame.payload).expect("valid ProtoStar manifest JSON");

    let mut by_id = BTreeMap::new();
    for (name, sig) in &manifest.signals {
        assert!(sig.valid_definition(), "invalid definition for {name}");
        let key = starship_protocol::vehicle_signals::PropertyKey::parse_signal_name(name)
            .unwrap_or_else(|| panic!("unrecognized signal name {name}"));
        assert!(
            starship_protocol::vehicle_signals::accepts_property_definition(key, sig),
            "signal {name} rejected by accepts_property_definition"
        );
        assert!(
            by_id.insert(sig.id, (name.as_str(), sig)).is_none(),
            "duplicate signal ID {}",
            sig.id
        );
    }

    for expected_id in 1u16..=13 {
        assert!(
            by_id.contains_key(&expected_id),
            "manifest missing wire ID {expected_id}"
        );
    }

    // Emit both powertrain (IDs 1, 3, 5) and body/doors (IDs 2, 4, 6..=13) frames.
    let pt_frame = CanFrame::standard(CAN_ID_POWERTRAIN as u16, [0x64, 0x00, 0xB8, 0x0B, 3, 0, 0, 0]);
    let body_frame = CanFrame::standard(
        CAN_ID_BODY_DOORS as u16,
        [0b0011_1111, 0b0000_1111, 0, 0, 0, 0, 0, 0],
    );

    let mut obs_buf = [0u8; MAX_PACKET * 16];
    let (_, pt_len) = vip.on_can_frame(&pt_frame, &mut obs_buf).unwrap();
    let (_, body_len) = vip.on_can_frame(&body_frame, &mut obs_buf[pt_len..]).unwrap();
    let total_len = pt_len + body_len;

    let mut seen_ids = Vec::new();
    for pkt in obs_buf[..total_len]
        .split(|&b| b == FRAME_DELIMITER)
        .filter(|s| !s.is_empty())
    {
        let frame = decode_frame(pkt, &mut scratch).unwrap();
        assert_eq!(frame.kind, KIND_OBSERVATION);
        let id = u16::from_le_bytes([frame.payload[0], frame.payload[1]]);
        let (name, sig) = by_id
            .get(&id)
            .unwrap_or_else(|| panic!("emitted undeclared wire ID {id}"));
        sig.decode(&frame.payload[2..])
            .unwrap_or_else(|| panic!("failed to decode {name} (id {id})"));
        seen_ids.push(id);
    }

    seen_ids.sort_unstable();
    assert_eq!(seen_ids, (1u16..=13).collect::<Vec<_>>());
}

#[test]
fn key_off_at_constant_low_battery_reaches_shutdown_within_120s() {
    let mut sup = PowerSupervisor::new(PowerConfig::default());

    // Enter Running with IGN ON.
    sup.step(
        1_000,
        PowerInputs {
            can_activity: true,
            ign_on: true,
            battery_mv: 12_600,
            ..PowerInputs::default()
        },
    );
    assert_eq!(sup.state(), PowerState::Running);

    // Key-off while battery sits at a constant 9.0 V (<= 9.5 V cranking threshold).
    let out = sup.step(
        2_000,
        PowerInputs {
            ign_on: false,
            acc_on: false,
            battery_mv: 9_000,
            ..PowerInputs::default()
        },
    );
    assert_eq!(sup.state(), PowerState::KeyOffHoldUp);
    assert!(out.linux_shutdown_req);

    let mut reached_sleep = false;
    for sec in 3..=120 {
        let out = sup.step(
            sec * 1_000,
            PowerInputs {
                ign_on: false,
                acc_on: false,
                battery_mv: 9_000,
                ..PowerInputs::default()
            },
        );
        if sup.state() == PowerState::DeepSleepStop2 {
            assert!(!out.buck_boost_en);
            assert!(out.in_stop2_sleep);
            reached_sleep = true;
            break;
        }
    }
    assert!(reached_sleep, "failed to reach DeepSleepStop2 at 9.0 V within 120 s");

    // Also verify key-off mid-CrankingRideThrough at 9.0 V exits to shutdown.
    sup.step(
        200_000,
        PowerInputs {
            ign_on: true,
            battery_mv: 9_000,
            ..PowerInputs::default()
        },
    );
    assert_eq!(sup.state(), PowerState::Running);
    sup.step(
        201_000,
        PowerInputs {
            ign_on: true,
            battery_mv: 9_000,
            ..PowerInputs::default()
        },
    );
    assert_eq!(sup.state(), PowerState::CrankingRideThrough);

    sup.step(
        202_000,
        PowerInputs {
            ign_on: false,
            acc_on: false,
            battery_mv: 9_000,
            ..PowerInputs::default()
        },
    );
    assert_eq!(sup.state(), PowerState::KeyOffHoldUp);
    let out = sup.step(
        222_000,
        PowerInputs {
            ign_on: false,
            acc_on: false,
            battery_mv: 9_000,
            ..PowerInputs::default()
        },
    );
    assert_eq!(sup.state(), PowerState::DeepSleepStop2);
    assert!(!out.buck_boost_en);
}
