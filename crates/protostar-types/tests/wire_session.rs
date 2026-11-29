use protostar_types::{
    adapter::AdapterSession,
    signals::{sim_basic, DriverDoorAjar, DriverDoorLocked, EngineRpm, SourceStatus, VehicleSpeed},
    wire::{cobs_decode, cobs_encode, crc16, decode_frame, encode_frame, HelloMatcher},
    HELLO, KIND_HEARTBEAT, KIND_MANIFEST, KIND_OBSERVATION, KIND_SOURCE_STATUS, MAX_PACKET,
};

#[test]
fn crc16_matches_standard_check_value() {
    assert_eq!(crc16(b"123456789"), 0x29B1);
}

#[test]
fn documented_hello_and_observation_vectors_roundtrip() {
    let mut scratch = [0u8; 64];
    let hello = decode_frame(&HELLO[1..HELLO.len() - 1], &mut scratch).unwrap();
    assert_eq!((hello.kind, hello.sequence, hello.payload), (1, 0, &[][..]));

    // Speed 27.00 km/h, seq 2, id 1
    let mut pkt = [0u8; 64];
    let written = encode_frame(KIND_OBSERVATION, 2, &[1, 0, 0x8C, 0x0A], &mut pkt, false).unwrap();
    assert_eq!(
        &pkt[..written],
        &[3, 3, 2, 2, 1, 5, 0x8C, 0x0A, 7, 0x2B, 0x00]
    );

    // Driver door open, seq 3, id 2
    let written = encode_frame(KIND_OBSERVATION, 3, &[2, 0, 1], &mut pkt, false).unwrap();
    assert_eq!(&pkt[..written], &[3, 3, 3, 2, 2, 4, 1, 0x63, 0x50, 0x00]);
}

#[test]
fn cobs_handles_long_runs_without_zeros_and_all_zeros() {
    let input = [0x5Au8; 600];
    let mut encoded = [0u8; 700];
    let mut decoded = [0u8; 700];
    let enc_len = cobs_encode(&input, &mut encoded).unwrap();
    assert!(!encoded[..enc_len].contains(&0));
    let dec_len = cobs_decode(&encoded[..enc_len], &mut decoded).unwrap();
    assert_eq!(&decoded[..dec_len], &input);

    let zeros = [0u8; 32];
    let enc_len = cobs_encode(&zeros, &mut encoded).unwrap();
    let dec_len = cobs_decode(&encoded[..enc_len], &mut decoded).unwrap();
    assert_eq!(&decoded[..dec_len], &zeros);
}

#[test]
fn hello_matcher_tolerates_noise_and_fragmentation() {
    let mut matcher = HelloMatcher::new();
    assert!(!matcher.push_slice(b"\x01\x02\x03\x04\x05\x06\x07\x08\x00"));
    for &b in &HELLO[..HELLO.len() - 1] {
        assert!(!matcher.push_byte(b));
    }
    assert!(matcher.push_byte(*HELLO.last().unwrap()));
}

#[test]
fn adapter_session_and_signal_casting_end_to_end() {
    let mut session = AdapterSession::new();
    let mut tx = [0u8; MAX_PACKET * 2];
    assert!(session.feed_rx(HELLO));

    let init_len = session
        .begin_session_from_def(&sim_basic::MANIFEST, SourceStatus::READY, &mut tx)
        .unwrap();
    assert!(session.is_active());
    assert!(session.source_ready());
    assert_eq!(session.sequence(), 1);

    // Verify first two delimited frames in init_len: MANIFEST (seq 0) then SOURCE_STATUS (seq 1).
    let mut frames = tx[..init_len]
        .split(|&b| b == 0)
        .filter(|slice| !slice.is_empty());
    let mut scratch = [0u8; 4096];

    let f0 = decode_frame(frames.next().unwrap(), &mut scratch).unwrap();
    assert_eq!((f0.kind, f0.sequence), (KIND_MANIFEST, 0));
    let manifest_json: serde_json::Value = serde_json::from_slice(f0.payload).unwrap();
    assert_eq!(manifest_json["adapter"]["profile"], "sim.basic");
    assert_eq!(manifest_json["signals"]["vehicle.speed"]["id"], 1);

    let f1 = decode_frame(frames.next().unwrap(), &mut scratch).unwrap();
    assert_eq!(
        (f1.kind, f1.sequence, f1.payload),
        (KIND_SOURCE_STATUS, 1, &[1][..])
    );
    assert!(frames.next().is_none());

    // Speed 27.35 km/h
    let speed = VehicleSpeed::try_from(27.35).unwrap();
    let n = session
        .encode_signal(&sim_basic::SPEED, speed, &mut tx)
        .unwrap();
    let f2 = decode_frame(&tx[..n - 1], &mut scratch).unwrap();
    assert_eq!(f2.sequence, 2);
    assert_eq!(f2.payload, &[1, 0, 0xAF, 0x0A]); // 2735 = 0x0AAF

    // RPM 3050
    let rpm = EngineRpm::from(3050_u16);
    let n = session
        .encode_signal(&sim_basic::RPM, rpm, &mut tx)
        .unwrap();
    let f3 = decode_frame(&tx[..n - 1], &mut scratch).unwrap();
    assert_eq!(f3.sequence, 3);
    assert_eq!(f3.payload, &[3, 0, 0xEA, 0x0B]);

    // Door & lock
    let n = session
        .encode_signal(&sim_basic::DOOR, DriverDoorAjar::OPEN, &mut tx)
        .unwrap();
    let f4 = decode_frame(&tx[..n - 1], &mut scratch).unwrap();
    assert_eq!((f4.sequence, f4.payload), (4, &[2, 0, 1][..]));

    let n = session
        .encode_signal(&sim_basic::LOCK, DriverDoorLocked::LOCKED, &mut tx)
        .unwrap();
    let f5 = decode_frame(&tx[..n - 1], &mut scratch).unwrap();
    assert_eq!((f5.sequence, f5.payload), (5, &[4, 0, 1][..]));

    let n = session.encode_heartbeat(&mut tx).unwrap();
    let f6 = decode_frame(&tx[..n - 1], &mut scratch).unwrap();
    assert_eq!(
        (f6.kind, f6.sequence, f6.payload),
        (KIND_HEARTBEAT, 6, &[][..])
    );

    // Source drop blocks observations
    let _ = session
        .encode_source_status(SourceStatus::UNAVAILABLE, &mut tx)
        .unwrap();
    assert!(matches!(
        session.encode_signal(&sim_basic::SPEED, speed, &mut tx),
        Err(protostar_types::Error::SourceUnavailable)
    ));
}
