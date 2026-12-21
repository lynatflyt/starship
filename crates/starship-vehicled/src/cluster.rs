use crate::{
    outbound::SessionQueue,
    source::{SourceEvent, VehicleSource},
};
use anyhow::Result;
use starship_protocol::{
    protostar::{Reading, Snapshot},
    vehicle_ipc::State,
    vehicle_signals::parse_property_value,
};
use std::collections::BTreeMap;
use tokio::{
    sync::{mpsc, watch},
    time::{interval, Duration, Instant},
};

const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Run any [`VehicleSource`] backend, feeding its normalized [`SourceEvent`] stream into
/// the cluster's freshness-tracked vehicle state view.
pub async fn run_source(
    source: &mut dyn VehicleSource,
    state: &watch::Sender<State>,
    commands: &mut SessionQueue,
) -> Result<()> {
    let _source_name = source.name();
    let (tx, mut rx) = mpsc::channel::<SourceEvent>(64);
    let consumer = async {
        let mut tracker = VehicleStateTracker::default();
        let mut tick = interval(POLL_INTERVAL);
        loop {
            tokio::select! {
                maybe_event = rx.recv() => {
                    match maybe_event {
                        Some(event) => {
                            if tracker.apply(event, Instant::now()) {
                                publish(state, &tracker.snapshot);
                            }
                        }
                        None => return Ok(()),
                    }
                }
                _ = tick.tick() => {
                    if tracker.expire(Instant::now()) {
                        publish(state, &tracker.snapshot);
                    }
                }
            }
        }
    };
    let producer = async move { source.run(tx, commands).await };
    tokio::try_join!(producer, consumer)?;
    Ok(())
}

fn publish(state: &watch::Sender<State>, snapshot: &Snapshot) {
    state.send_replace(State::from(snapshot));
}

#[derive(Default)]
pub(crate) struct VehicleStateTracker {
    pub(crate) snapshot: Snapshot,
    expiry: BTreeMap<String, Instant>,
}

impl VehicleStateTracker {
    pub(crate) fn apply(&mut self, event: SourceEvent, now: Instant) -> bool {
        match event {
            SourceEvent::Connected(manifest) => {
                self.snapshot = Snapshot {
                    manifest: Some(manifest),
                    source_ready: false,
                    readings: BTreeMap::new(),
                };
                self.expiry.clear();
                true
            }
            SourceEvent::SourceStatus { ready } => {
                if self.snapshot.manifest.is_none() {
                    return false;
                }
                let changed = self.snapshot.source_ready != ready;
                self.snapshot.source_ready = ready;
                if !ready {
                    self.snapshot.readings.clear();
                    self.expiry.clear();
                }
                changed
            }
            SourceEvent::Observation {
                name,
                key,
                value,
                stale_after_ms,
            } => {
                if self.snapshot.manifest.is_none() || !self.snapshot.source_ready {
                    return false;
                }
                if key.is_some_and(|k| parse_property_value(k.property, &value).is_none()) {
                    self.expiry.remove(&name);
                    return self.snapshot.readings.remove(&name).is_some();
                }
                if let Some(ms) = stale_after_ms {
                    self.expiry
                        .insert(name.clone(), now + Duration::from_millis(u64::from(ms)));
                }
                let next = Reading::Current(value);
                if self.snapshot.readings.get(&name) == Some(&next) {
                    return false;
                }
                self.snapshot.readings.insert(name, next);
                true
            }
            SourceEvent::ClearObservation { name } => {
                self.expiry.remove(&name);
                self.snapshot.readings.remove(&name).is_some()
            }
            SourceEvent::Disconnected => {
                let was_non_empty = self.snapshot.manifest.is_some()
                    || self.snapshot.source_ready
                    || !self.snapshot.readings.is_empty();
                self.snapshot = Snapshot::default();
                self.expiry.clear();
                was_non_empty
            }
        }
    }

    pub(crate) fn expire(&mut self, now: Instant) -> bool {
        let mut changed = false;
        self.expiry.retain(|name, deadline| {
            if now < *deadline {
                return true;
            }
            self.snapshot
                .readings
                .insert(name.clone(), Reading::Stale);
            changed = true;
            false
        });
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ipc::{Audience, Endpoint, Listener},
        outbound,
        policy::Policy,
        protostar_source::ProtoStarSession,
        vhal_source::VhalSource,
    };
    use serde_json::json;
    use starship_protocol::{
        protostar::{Frame, WriteMode, MANIFEST, OBSERVATION, SOURCE_STATUS},
        vehicle_ipc::{
            checked_length, decode, encode, Action, CommandStatus, Request, Response, State,
        },
        vehicle_signals::{
            area, ChassisSignal, PropertyKey, PropertyValue, SecuritySignal, VehicleGear,
            VehicleProperty, VehicleSignal, VehicleValue,
        },
        vhal_wire::{
            checked_length as vhal_checked_len, decode as vhal_decode, encode as vhal_encode,
            VhalClientMessage, VhalPropConfig, VhalPropStatus, VhalPropValue, VhalServerMessage,
            VhalStatusCode,
        },
    };
    use std::sync::Arc;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, UnixStream},
        time::sleep,
    };

    #[test]
    fn invalid_canonical_observations_clear_reading_and_freshness() {
        let mut session = ProtoStarSession::default();
        let mut tracker = VehicleStateTracker::default();
        let now = Instant::now();
        let mut accept = |kind, sequence, payload: &[u8]| {
            let maybe_event = session
                .accept(
                    Frame {
                        kind,
                        sequence,
                        payload,
                    },
                    None,
                )
                .unwrap();
            maybe_event.is_some_and(|event| tracker.apply(event, now))
        };
        let manifest = br#"{
            "protocol_version": "1.0",
            "adapter": {"name": "Example", "profile": "custom", "firmware_version": "1"},
            "write_mode": "listen_only",
            "signals": {
                "vehicle.speed": {
                    "id": 42, "type": "integer", "encoding": "i16",
                    "unit": "km/h", "stale_after_ms": 500
                }
            }
        }"#;

        assert!(accept(MANIFEST, 0, manifest));
        assert!(accept(SOURCE_STATUS, 1, &[1]));
        assert!(!accept(OBSERVATION, 2, &[42, 0, 255, 255])); // -1 before a valid reading
        assert!(accept(OBSERVATION, 3, &[42, 0, 27, 0]));
        assert!(accept(OBSERVATION, 4, &[42, 0, 255, 255])); // -1 clears the 27 km/h reading
        assert!(!tracker.expire(now + Duration::from_secs(1)));
        assert!(!tracker
            .snapshot
            .readings
            .contains_key(VehicleSignal::Chassis(ChassisSignal::Speed).name()));
        assert_eq!(
            State::from(&tracker.snapshot)
                .signals
                .get(VehicleSignal::Chassis(ChassisSignal::Speed).name()),
            Some(&None)
        );
    }

    #[tokio::test]
    async fn vhal_source_end_to_end_flows_through_policy_to_cluster_and_infotainment() {
        // 1. Start an in-process mock VHAL bridge server over loopback TCP.
        let vhal_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let vhal_addr = vhal_listener.local_addr().unwrap();

        let mock_vhal = tokio::spawn(async move {
            let (mut stream, _) = vhal_listener.accept().await.unwrap();
            let mut hdr = [0u8; 4];
            stream.read_exact(&mut hdr).await.unwrap();
            let len = vhal_checked_len(u32::from_be_bytes(hdr)).unwrap();
            let mut body = vec![0u8; len];
            stream.read_exact(&mut body).await.unwrap();
            let req: VhalClientMessage = vhal_decode(&body).unwrap();
            assert!(matches!(req, VhalClientMessage::Subscribe { .. }));

            // Advertise global + zoned VHAL properties (speed in m/s to test unit conversion).
            let config = VhalServerMessage::Config {
                adapter_name: "Mock AOSP VHAL".to_owned(),
                profile: "vhal.sim".to_owned(),
                firmware_version: "2.0.0".to_owned(),
                write_mode: WriteMode::Enabled,
                properties: vec![
                    VhalPropConfig {
                        prop: VehicleProperty::PerfVehicleSpeed.aosp_id(),
                        area_ids: vec![area::GLOBAL],
                        access: None,
                        change_mode: None,
                        unit: Some("m/s".to_owned()),
                        stale_after_ms: Some(2000),
                    },
                    VhalPropConfig {
                        prop: VehicleProperty::DoorPos.aosp_id(),
                        area_ids: vec![area::DOOR_ROW_1_LEFT, area::DOOR_ROW_1_RIGHT],
                        access: None,
                        change_mode: None,
                        unit: None,
                        stale_after_ms: None,
                    },
                    VhalPropConfig {
                        prop: VehicleProperty::GearSelection.aosp_id(),
                        area_ids: vec![area::GLOBAL],
                        access: None,
                        change_mode: None,
                        unit: None,
                        stale_after_ms: None,
                    },
                    VhalPropConfig {
                        prop: VehicleProperty::HvacTemperatureSet.aosp_id(),
                        area_ids: vec![area::SEAT_ROW_1_LEFT],
                        access: None,
                        change_mode: None,
                        unit: Some("°C".to_owned()),
                        stale_after_ms: None,
                    },
                ],
            };
            stream.write_all(&vhal_encode(&config).unwrap()).await.unwrap();
            stream
                .write_all(&vhal_encode(&VhalServerMessage::SourceStatus { ready: true }).unwrap())
                .await
                .unwrap();

            // Publish speed = 20 m/s (= 72 km/h), driver door ajar (1), passenger door closed (0), gear = DRIVE.
            let event = VhalServerMessage::PropertyEvent {
                values: vec![
                    VhalPropValue {
                        prop: VehicleProperty::PerfVehicleSpeed.aosp_id(),
                        area_id: area::GLOBAL,
                        timestamp_ns: 100,
                        status: VhalPropStatus::Available,
                        float_values: vec![20.0],
                        ..VhalPropValue::default()
                    },
                    VhalPropValue {
                        prop: VehicleProperty::DoorPos.aosp_id(),
                        area_id: area::DOOR_ROW_1_LEFT,
                        timestamp_ns: 101,
                        status: VhalPropStatus::Available,
                        int32_values: vec![1],
                        ..VhalPropValue::default()
                    },
                    VhalPropValue {
                        prop: VehicleProperty::DoorPos.aosp_id(),
                        area_id: area::DOOR_ROW_1_RIGHT,
                        timestamp_ns: 102,
                        status: VhalPropStatus::Available,
                        int32_values: vec![0],
                        ..VhalPropValue::default()
                    },
                    VhalPropValue {
                        prop: VehicleProperty::GearSelection.aosp_id(),
                        area_id: area::GLOBAL,
                        timestamp_ns: 103,
                        status: VhalPropStatus::Available,
                        int32_values: vec![VehicleGear::DRIVE],
                        ..VhalPropValue::default()
                    },
                ],
            };
            stream.write_all(&vhal_encode(&event).unwrap()).await.unwrap();

            // Wait for SetValue command from client and reply Ok + updated HVAC property!
            stream.read_exact(&mut hdr).await.unwrap();
            let len = vhal_checked_len(u32::from_be_bytes(hdr)).unwrap();
            let mut body = vec![0u8; len];
            stream.read_exact(&mut body).await.unwrap();
            let set_req: VhalClientMessage = vhal_decode(&body).unwrap();
            match set_req {
                VhalClientMessage::SetValue { request_id, value } => {
                    assert_eq!(value.prop, VehicleProperty::HvacTemperatureSet.aosp_id());
                    assert_eq!(value.area_id, area::SEAT_ROW_1_LEFT);
                    assert!((value.float_values[0] - 21.5).abs() < 0.01);
                    stream
                        .write_all(
                            &vhal_encode(&VhalServerMessage::SetResult {
                                request_id,
                                status: VhalStatusCode::Ok,
                            })
                            .unwrap(),
                        )
                        .await
                        .unwrap();
                    stream
                        .write_all(
                            &vhal_encode(&VhalServerMessage::PropertyEvent {
                                values: vec![value],
                            })
                            .unwrap(),
                        )
                        .await
                        .unwrap();
                }
                other => panic!("expected SetValue, got {other:?}"),
            }

            // Keep alive with heartbeats until aborted.
            loop {
                sleep(Duration::from_millis(250)).await;
                if stream
                    .write_all(&vhal_encode(&VhalServerMessage::Heartbeat).unwrap())
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });

        // 2. Wire VhalSource -> cluster::run_source -> IPC server with area-scoped policies.
        let my_uid = unsafe { libc::geteuid() };
        let policy: Arc<Policy> = Arc::new(
            serde_json::from_value(json!({
                "adapter_profile": "vhal.sim",
                "local": {
                    my_uid.to_string(): {
                        "read": {
                            "signals": ["vehicle.speed", "doors.ajar", "transmission.gear", "hvac.temperature_set@row1_left"],
                            "adapter_details": true
                        },
                        "commands": ["set_cabin_temperature"]
                    }
                },
                "board": {
                    "uid": my_uid,
                    "grant": {
                        "read": {
                            "signals": ["vehicle.speed", "doors.ajar@row1_left"]
                        }
                    }
                }
            }))
            .unwrap(),
        );

        let dir = std::env::temp_dir().join(format!("vehicled-vhal-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let local_sock = dir.join("cluster.sock");
        let board_sock = dir.join("board.sock");

        let (state_tx, state_rx) = watch::channel(State::from(&Snapshot::default()));
        let (queue, mut commands) = outbound::channel();

        let mut source = VhalSource::new(Some(Endpoint::Tcp(vhal_addr)), Some("vhal.sim".into()));
        let source_task = tokio::spawn({
            let tx = state_tx.clone();
            async move { run_source(&mut source, &tx, &mut commands).await }
        });

        let local_listener = Listener::bind(&local_sock, 0o660).unwrap();
        let local_task = tokio::spawn({
            let rx = state_rx.clone();
            let p = policy.clone();
            let q = queue.clone();
            async move { local_listener.serve(rx, &p, Audience::Local(q)).await }
        });

        let board_listener = Listener::bind(&board_sock, 0o660).unwrap();
        let board_task = tokio::spawn({
            let rx = state_rx.clone();
            let p = policy.clone();
            let q = queue.clone();
            async move { board_listener.serve(rx, &p, Audience::Board(q)).await }
        });

        // Wait until VHAL observations reach cluster state.
        for _ in 0..80 {
            if state_rx
                .borrow()
                .property_reading(PropertyKey::global(VehicleProperty::GearSelection))
                .is_some()
            {
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }

        // Helper to send a single request over Unix IPC.
        async fn query(sock: &std::path::Path, req: &Request) -> Response {
            let mut s = UnixStream::connect(sock).await.unwrap();
            s.write_all(&encode(req).unwrap()).await.unwrap();
            let mut hdr = [0u8; 4];
            s.read_exact(&mut hdr).await.unwrap();
            let len = checked_length(u32::from_be_bytes(hdr)).unwrap();
            let mut body = vec![0u8; len];
            s.read_exact(&mut body).await.unwrap();
            decode(&body).unwrap()
        }

        // 3. Verify Cluster local client receives all granted areas + legacy signals!
        let Response::State { state: cluster_view } = query(&local_sock, &Request::GetState).await else {
            panic!("expected cluster state");
        };
        assert_eq!(
            cluster_view.reading(VehicleSignal::Chassis(ChassisSignal::Speed)),
            Some(Reading::Current(VehicleValue::SpeedKmh(72.0)))
        );
        assert_eq!(
            cluster_view.reading(VehicleSignal::Security(SecuritySignal::DriverDoorAjar)),
            Some(Reading::Current(VehicleValue::DriverDoorAjar(true)))
        );
        assert_eq!(
            cluster_view.property_reading(PropertyKey::new(
                VehicleProperty::DoorPos,
                area::DOOR_ROW_1_RIGHT
            )),
            Some(Reading::Current(PropertyValue::Bool(false)))
        );
        assert_eq!(
            cluster_view.property_reading(PropertyKey::global(VehicleProperty::GearSelection)),
            Some(Reading::Current(PropertyValue::Int(i64::from(
                VehicleGear::DRIVE
            ))))
        );

        // 4. Verify Board (Infotainment) client only receives speed + row1_left (NOT row1_right, NOT gear)!
        let Response::State { state: board_view } = query(&board_sock, &Request::GetState).await else {
            panic!("expected board state");
        };
        assert!(board_view.adapter.is_none());
        assert_eq!(
            board_view.reading(VehicleSignal::Security(SecuritySignal::DriverDoorAjar)),
            Some(Reading::Current(VehicleValue::DriverDoorAjar(true)))
        );
        assert!(board_view
            .property(PropertyKey::new(
                VehicleProperty::DoorPos,
                area::DOOR_ROW_1_RIGHT
            ))
            .is_none());
        assert!(board_view
            .property(PropertyKey::global(VehicleProperty::GearSelection))
            .is_none());

        // 5. Verify SetCabinTemperature command flows through VhalSource and returns Accepted!
        let cmd_resp = query(
            &local_sock,
            &Request::Command {
                id: 42,
                action: Action::SetCabinTemperature {
                    tenths_celsius: 215,
                },
            },
        )
        .await;
        assert!(matches!(
            cmd_resp,
            Response::CommandResult {
                id: 42,
                status: CommandStatus::Accepted
            }
        ));

        // Verify updated HVAC setpoint observation arrived back in state!
        for _ in 0..40 {
            if state_rx
                .borrow()
                .property_reading(PropertyKey::new(
                    VehicleProperty::HvacTemperatureSet,
                    area::SEAT_ROW_1_LEFT,
                ))
                .is_some()
            {
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(
            state_rx.borrow().property_reading(PropertyKey::new(
                VehicleProperty::HvacTemperatureSet,
                area::SEAT_ROW_1_LEFT,
            )),
            Some(Reading::Current(PropertyValue::Float(21.5)))
        );

        source_task.abort();
        local_task.abort();
        board_task.abort();
        mock_vhal.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn protostar_session_accepts_zoned_vhal_properties_and_tracks_freshness() {
        let mut session = ProtoStarSession::default();
        let mut tracker = VehicleStateTracker::default();
        let now = Instant::now();
        let mut accept = |kind, sequence, payload: &[u8], at: Instant| {
            let maybe_event = session
                .accept(
                    Frame {
                        kind,
                        sequence,
                        payload,
                    },
                    None,
                )
                .unwrap();
            maybe_event.is_some_and(|event| tracker.apply(event, at))
        };
        let manifest = br#"{
            "protocol_version": "1.0",
            "adapter": {"name": "Zoned Adapter", "profile": "vhal.can", "firmware_version": "1.0"},
            "write_mode": "listen_only",
            "signals": {
                "doors.driver.ajar": { "id": 1, "type": "boolean", "encoding": "bool" },
                "doors.ajar@row1_right": { "id": 2, "type": "boolean", "encoding": "bool" },
                "transmission.gear": { "id": 3, "type": "integer", "encoding": "i16" },
                "tires.pressure@front_left": {
                    "id": 4, "type": "number", "encoding": "u16", "scale": 0.1,
                    "unit": "kPa", "stale_after_ms": 500
                }
            }
        }"#;

        assert!(accept(MANIFEST, 0, manifest, now));
        assert!(accept(SOURCE_STATUS, 1, &[1], now));
        assert!(accept(OBSERVATION, 2, &[1, 0, 1], now)); // driver door open
        assert!(accept(OBSERVATION, 3, &[2, 0, 0], now)); // passenger door closed
        assert!(accept(OBSERVATION, 4, &[3, 0, 8, 0], now)); // gear DRIVE (0x08)
        assert!(accept(OBSERVATION, 5, &[4, 0, 0x06, 0x09], now)); // 2310 * 0.1 = 231.0 kPa

        let state = State::from(&tracker.snapshot);
        assert_eq!(
            state.reading(VehicleSignal::Security(SecuritySignal::DriverDoorAjar)),
            Some(Reading::Current(VehicleValue::DriverDoorAjar(true)))
        );
        assert_eq!(
            state.property_reading(PropertyKey::new(
                VehicleProperty::DoorPos,
                area::DOOR_ROW_1_RIGHT
            )),
            Some(Reading::Current(PropertyValue::Bool(false)))
        );
        assert_eq!(
            state.property_reading(PropertyKey::global(VehicleProperty::GearSelection)),
            Some(Reading::Current(PropertyValue::Int(i64::from(
                VehicleGear::DRIVE
            ))))
        );
        assert_eq!(
            state.property_reading(PropertyKey::new(
                VehicleProperty::TirePressure,
                area::WHEEL_LEFT_FRONT
            )),
            Some(Reading::Current(PropertyValue::Float(231.0)))
        );

        // Expire tire pressure freshness after 500ms while on-change properties stay current.
        assert!(tracker.expire(now + Duration::from_millis(600)));
        let expired = State::from(&tracker.snapshot);
        assert_eq!(
            expired.property_reading(PropertyKey::new(
                VehicleProperty::TirePressure,
                area::WHEEL_LEFT_FRONT
            )),
            Some(Reading::Stale)
        );
        assert_eq!(
            expired.property_reading(PropertyKey::global(VehicleProperty::GearSelection)),
            Some(Reading::Current(PropertyValue::Int(i64::from(
                VehicleGear::DRIVE
            ))))
        );
    }

    #[tokio::test]
    async fn vhal_source_over_unix_feeds_infotainment_import_and_handles_source_loss() {
        use crate::ipc::receive_feed;
        use tokio::net::UnixListener;

        let dir = std::env::temp_dir().join(format!("vehicled-vhal-unix-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let vhal_sock = dir.join("vhal.sock");
        let board_sock = dir.join("board.sock");

        let vhal_listener = UnixListener::bind(&vhal_sock).unwrap();
        let mock_vhal = tokio::spawn(async move {
            let (mut stream, _) = vhal_listener.accept().await.unwrap();
            let mut hdr = [0u8; 4];
            stream.read_exact(&mut hdr).await.unwrap();
            let len = vhal_checked_len(u32::from_be_bytes(hdr)).unwrap();
            let mut body = vec![0u8; len];
            stream.read_exact(&mut body).await.unwrap();
            let _: VhalClientMessage = vhal_decode(&body).unwrap();

            let cfg = VhalServerMessage::Config {
                adapter_name: "Unix VHAL".to_owned(),
                profile: "vhal.unix".to_owned(),
                firmware_version: "1.0".to_owned(),
                write_mode: WriteMode::ListenOnly,
                properties: vec![
                    VhalPropConfig {
                        prop: VehicleProperty::PerfVehicleSpeed.aosp_id(),
                        area_ids: vec![area::GLOBAL],
                        access: None,
                        change_mode: None,
                        unit: Some("km/h".to_owned()),
                        stale_after_ms: Some(2000),
                    },
                    VhalPropConfig {
                        prop: VehicleProperty::DoorPos.aosp_id(),
                        area_ids: vec![area::DOOR_ROW_1_LEFT],
                        access: None,
                        change_mode: None,
                        unit: None,
                        stale_after_ms: None,
                    },
                ],
            };
            stream.write_all(&vhal_encode(&cfg).unwrap()).await.unwrap();
            stream
                .write_all(&vhal_encode(&VhalServerMessage::SourceStatus { ready: true }).unwrap())
                .await
                .unwrap();
            stream
                .write_all(
                    &vhal_encode(&VhalServerMessage::PropertyEvent {
                        values: vec![
                            VhalPropValue {
                                prop: VehicleProperty::PerfVehicleSpeed.aosp_id(),
                                area_id: area::GLOBAL,
                                status: VhalPropStatus::Available,
                                float_values: vec![48.5],
                                ..VhalPropValue::default()
                            },
                            VhalPropValue {
                                prop: VehicleProperty::DoorPos.aosp_id(),
                                area_id: area::DOOR_ROW_1_LEFT,
                                status: VhalPropStatus::Available,
                                bool_value: Some(true),
                                ..VhalPropValue::default()
                            },
                        ],
                    })
                    .unwrap(),
                )
                .await
                .unwrap();

            sleep(Duration::from_millis(300)).await;
            // Source continuity loss clears active readings.
            stream
                .write_all(&vhal_encode(&VhalServerMessage::SourceStatus { ready: false }).unwrap())
                .await
                .unwrap();

            loop {
                sleep(Duration::from_millis(250)).await;
                if stream
                    .write_all(&vhal_encode(&VhalServerMessage::Heartbeat).unwrap())
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });

        let my_uid = unsafe { libc::geteuid() };
        let cluster_policy: Arc<Policy> = Arc::new(
            serde_json::from_value(json!({
                "board": {
                    "uid": my_uid,
                    "grant": { "read": { "signals": ["vehicle.speed", "doors.ajar"] } }
                }
            }))
            .unwrap(),
        );
        let info_policy: Arc<Policy> = Arc::new(
            serde_json::from_value(json!({
                "board": {
                    "uid": my_uid,
                    "grant": { "read": { "signals": ["vehicle.speed", "doors.ajar@row1_left"] } }
                }
            }))
            .unwrap(),
        );

        let (cluster_tx, cluster_rx) = watch::channel(State::from(&Snapshot::default()));
        let (queue, mut commands) = outbound::channel();
        let mut source = VhalSource::new(Some(Endpoint::Unix(vhal_sock)), None);
        let source_task = tokio::spawn({
            let tx = cluster_tx.clone();
            async move { run_source(&mut source, &tx, &mut commands).await }
        });

        let board_listener = Listener::bind(&board_sock, 0o660).unwrap();
        let board_task = tokio::spawn({
            let rx = cluster_rx.clone();
            let p = cluster_policy.clone();
            async move { board_listener.serve(rx, &p, Audience::Board(queue)).await }
        });

        let (info_tx, info_rx) = watch::channel(State::default());
        let feed_task = tokio::spawn({
            let ep = Endpoint::Unix(board_sock.clone());
            let p = info_policy.clone();
            async move { receive_feed(&ep, p.board.as_ref().unwrap(), &info_tx).await }
        });

        // Wait for infotainment to import VHAL state cleanly over board IPC.
        for _ in 0..80 {
            if info_rx
                .borrow()
                .reading(VehicleSignal::Chassis(ChassisSignal::Speed))
                == Some(Reading::Current(VehicleValue::SpeedKmh(48.5)))
            {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            info_rx
                .borrow()
                .reading(VehicleSignal::Chassis(ChassisSignal::Speed)),
            Some(Reading::Current(VehicleValue::SpeedKmh(48.5)))
        );
        assert_eq!(
            info_rx
                .borrow()
                .property_reading(PropertyKey::new(
                    VehicleProperty::DoorPos,
                    area::DOOR_ROW_1_LEFT
                )),
            Some(Reading::Current(PropertyValue::Bool(true)))
        );

        // Wait for source loss to propagate and clear readings cleanly on infotainment.
        for _ in 0..80 {
            let source_lost = {
                let v = info_rx.borrow();
                v.adapter_connected && !v.source_ready
            };
            if source_lost {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        {
            let v = info_rx.borrow();
            assert!(v.cluster_connected);
            assert!(v.adapter_connected);
            assert!(!v.source_ready);
            assert_eq!(v.signals.get("vehicle.speed"), Some(&None));
            assert_eq!(
                v.property(PropertyKey::new(
                    VehicleProperty::DoorPos,
                    area::DOOR_ROW_1_LEFT
                ))
                .and_then(|p| p.reading.as_ref()),
                None
            );
        }

        feed_task.abort();
        board_task.abort();
        source_task.abort();
        mock_vhal.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
