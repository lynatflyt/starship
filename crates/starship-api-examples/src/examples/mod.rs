use serde::{Deserialize, Serialize};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};

pub mod app_sandbox;
pub mod cluster_widget;
pub mod phone_connectivity;
pub mod vehicle_data;

#[derive(Clone, Serialize)]
pub struct ExampleCatalogEntry {
    pub id: &'static str,
    pub title: &'static str,
    pub api: &'static str,
    pub badge: String,
    pub tone: String,
}

#[derive(Clone, Serialize)]
pub struct BoardLinkSnapshot {
    pub widget_host_ready: bool,
    pub widget_board_present: bool,
    pub cluster_connected: bool,
    pub adapter_connected: bool,
    pub label: String,
    pub tone: String,
}

#[derive(Serialize)]
pub struct ApiExamplesSnapshot {
    pub catalog: Vec<ExampleCatalogEntry>,
    pub link: BoardLinkSnapshot,
    pub sandbox: app_sandbox::SandboxSnapshot,
    pub widget: cluster_widget::ClusterWidgetSnapshot,
    pub vehicle: vehicle_data::VehicleDataSnapshot,
    pub phone: phone_connectivity::PhoneConnectivitySnapshot,
}

#[derive(Deserialize)]
#[serde(tag = "module", rename_all = "snake_case")]
pub enum ExampleCommand {
    AppSandbox(app_sandbox::SandboxCommand),
    ClusterWidget(cluster_widget::WidgetCommand),
    VehicleData(vehicle_data::VehicleCommand),
    PhoneConnectivity(phone_connectivity::PhoneConnectivityCommand),
}

pub struct ExamplesEngine {
    pub sandbox: Arc<app_sandbox::AppSandboxModule>,
    pub widget: Arc<cluster_widget::ClusterWidgetModule>,
    pub vehicle: Arc<vehicle_data::VehicleDataModule>,
    pub phone: Arc<phone_connectivity::PhoneConnectivityModule>,
    monitor_started: AtomicBool,
    monitor_stop: Arc<AtomicBool>,
}

impl Drop for ExamplesEngine {
    fn drop(&mut self) {
        self.monitor_stop.store(true, Ordering::Relaxed);
    }
}

impl ExamplesEngine {
    pub fn new() -> Self {
        let sandbox = app_sandbox::AppSandboxModule::from_env();
        Self::with_sandbox(sandbox)
    }

    #[cfg(test)]
    pub fn with_broker_fd(broker_fd: Option<std::os::fd::OwnedFd>, wayland_fd: Option<i32>) -> Self {
        let sandbox = app_sandbox::AppSandboxModule::with_broker_fd(broker_fd, wayland_fd);
        Self::with_sandbox(sandbox)
    }

    fn with_sandbox(sandbox: Arc<app_sandbox::AppSandboxModule>) -> Self {
        Self {
            widget: cluster_widget::ClusterWidgetModule::new(Arc::clone(&sandbox)),
            vehicle: vehicle_data::VehicleDataModule::new(Arc::clone(&sandbox)),
            phone: phone_connectivity::PhoneConnectivityModule::new(Arc::clone(&sandbox)),
            sandbox,
            monitor_started: AtomicBool::new(false),
            monitor_stop: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn start_monitors(self: &Arc<Self>) {
        if self.monitor_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak = Arc::downgrade(self);
        let stop = Arc::clone(&self.monitor_stop);
        thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let Some(engine) = weak.upgrade() else {
                    break;
                };
                engine.widget.refresh_link_status();
                engine.vehicle.refresh_passive();
                engine.phone.refresh_passive();
                drop(engine);
                for _ in 0..12 {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            }
        });
    }

    pub fn snapshot_json(&self) -> String {
        let sandbox = self.sandbox.snapshot();
        let widget = self.widget.snapshot();
        let vehicle = self.vehicle.snapshot();
        let phone = self.phone.snapshot();

        let catalog = vec![
            ExampleCatalogEntry {
                id: "app_sandbox",
                title: "Sandbox & Audio",
                api: "app_broker",
                badge: sandbox.badge_label.clone(),
                tone: sandbox.badge_tone.clone(),
            },
            ExampleCatalogEntry {
                id: "cluster_widget",
                title: "Cluster Widget",
                api: "widget_ipc",
                badge: widget.phase.clone(),
                tone: widget.phase_tone.clone(),
            },
            ExampleCatalogEntry {
                id: "vehicle_data",
                title: "Vehicle Data",
                api: "vehicle_ipc",
                badge: vehicle.status_label.clone(),
                tone: vehicle.status_tone.clone(),
            },
            ExampleCatalogEntry {
                id: "phone_connectivity",
                title: "Phone & Location",
                api: "phone_ipc",
                badge: phone.status_label.clone(),
                tone: phone.status_tone.clone(),
            },
        ];

        let (link_label, link_tone) = if widget.host_socket_ready && vehicle.cluster_connected {
            ("Cluster Linked", "ok")
        } else if vehicle.cluster_connected {
            ("Vehicle Linked", "info")
        } else if widget.board_socket_present {
            ("Widget Linked", "pending")
        } else if sandbox.broker_active {
            ("Broker Active", "info")
        } else if widget.host_socket_ready {
            ("Waiting for Cluster", "warn")
        } else {
            ("Local / Unlinked", "muted")
        };
        let link = BoardLinkSnapshot {
            widget_host_ready: widget.host_socket_ready,
            widget_board_present: widget.board_socket_present,
            cluster_connected: vehicle.cluster_connected,
            adapter_connected: vehicle.adapter_connected,
            label: link_label.to_owned(),
            tone: link_tone.to_owned(),
        };

        serde_json::to_string(&ApiExamplesSnapshot {
            catalog,
            link,
            sandbox,
            widget,
            vehicle,
            phone,
        })
        .unwrap_or_else(|_| "{}".to_owned())
    }

    pub fn dispatch_json(&self, raw: &str) -> Result<(), String> {
        let cmd: ExampleCommand =
            serde_json::from_str(raw).map_err(|err| format!("invalid command JSON: {err}"))?;
        match cmd {
            ExampleCommand::AppSandbox(action) => self.sandbox.handle_command(action),
            ExampleCommand::ClusterWidget(action) => self.widget.handle_command(action),
            ExampleCommand::VehicleData(action) => self.vehicle.handle_command(action),
            ExampleCommand::PhoneConnectivity(action) => self.phone.handle_command(action),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use starship_common::widget_ctl::{recv_with_fds, send_with_fds, socketpair_seqpacket};
    use starship_protocol::{
        app_broker::{
            decode_datagram, encode_datagram, BrokerCapability, BrokerEvent, BrokerRequest,
            DenyReason as BrokerDenyReason, LifecycleState, RevokeReason,
        },
        app_manifest::{AudioRole, Capability, CapabilityGrant},
        protostar::{Adapter, Reading, WriteMode},
        vehicle_ipc::{
            checked_length, decode as decode_veh, encode as encode_veh, AdapterDetails,
            CommandStatus, Request as VehRequest, Response as VehResponse, State as VehState,
        },
        widget_ipc::{
            checked_board_frame_length, decode_card_frame, decode_control, decode_pixel_frame,
            encode_board_frame, encode_control, BoardFrameKind, CardPayload, DenyReason,
            HostEvent, HostRequest, WidgetPayloadMode,
        },
    };
    use std::{
        collections::BTreeMap,
        env, fs,
        io::{Read, Write},
        os::{fd::AsRawFd, unix::net::UnixListener},
        sync::Mutex,
        time::Duration,
    };

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn app_sandbox_handles_welcome_audio_focus_handoff_and_undeclared_probe() {
        let (broker_end, app_end) = socketpair_seqpacket().unwrap();

        let broker_thread = std::thread::spawn(move || {
            let welcome = BrokerEvent::Welcome {
                app_id: "org.starship.examples".to_owned(),
                app_name: "API Examples".to_owned(),
                sandbox_mode: "libcontainer".to_owned(),
                lifecycle: LifecycleState::Foreground,
                approved_capabilities: vec![
                    CapabilityGrant {
                        capability: Capability::UiMain,
                        reason: "Renders showcase window.".to_owned(),
                    },
                    CapabilityGrant {
                        capability: Capability::AudioPlayback(AudioRole::Media),
                        reason: "Plays media audio.".to_owned(),
                    },
                ],
            };
            let w_wire = encode_datagram(&welcome).unwrap();
            send_with_fds(broker_end.as_raw_fd(), &w_wire, &[]).unwrap();

            let mut buf = vec![0u8; 16384];

            // 1. Request Media Audio
            let (n, _) = recv_with_fds(broker_end.as_raw_fd(), &mut buf).unwrap();
            let req1: BrokerRequest = decode_datagram(&buf[..n]).unwrap();
            let req_id1 = match req1 {
                BrokerRequest::RequestCapability {
                    request_id,
                    capability:
                        BrokerCapability::AudioPlayback {
                            role: AudioRole::Media,
                        },
                } => request_id,
                other => panic!("unexpected req1: {other:?}"),
            };
            let (srv_a, cli_a) = socketpair_seqpacket().unwrap();
            let mut active_media_fd = Some(srv_a);
            let g1 = encode_datagram(&BrokerEvent::CapabilityGranted {
                request_id: req_id1,
                capability: BrokerCapability::AudioPlayback {
                    role: AudioRole::Media,
                },
                lease_id: 10,
                fd_count: 1,
            })
            .unwrap();
            send_with_fds(broker_end.as_raw_fd(), &g1, &[cli_a.as_raw_fd()]).unwrap();
            drop(cli_a);

            // 2. Request Navigation -> trigger FocusRevoking -> receive AckRevoke -> drop old FD -> grant Navigation
            let (n, _) = recv_with_fds(broker_end.as_raw_fd(), &mut buf).unwrap();
            let req2: BrokerRequest = decode_datagram(&buf[..n]).unwrap();
            let req_id2 = match req2 {
                BrokerRequest::RequestCapability {
                    request_id,
                    capability:
                        BrokerCapability::AudioPlayback {
                            role: AudioRole::Navigation,
                        },
                } => request_id,
                other => panic!("unexpected req2: {other:?}"),
            };
            let revoking = encode_datagram(&BrokerEvent::FocusRevoking {
                lease_id: 10,
                capability: BrokerCapability::AudioPlayback {
                    role: AudioRole::Media,
                },
                reason: RevokeReason::Preempted,
                requested_by: "org.starship.examples".to_owned(),
                deadline_ms: 500,
            })
            .unwrap();
            send_with_fds(broker_end.as_raw_fd(), &revoking, &[]).unwrap();

            let (n_ack, _) = recv_with_fds(broker_end.as_raw_fd(), &mut buf).unwrap();
            let ack: BrokerRequest = decode_datagram(&buf[..n_ack]).unwrap();
            assert_eq!(ack, BrokerRequest::AckRevoke { lease_id: 10 });

            drop(active_media_fd.take());
            let revoked = encode_datagram(&BrokerEvent::CapabilityRevoked {
                lease_id: 10,
                capability: BrokerCapability::AudioPlayback {
                    role: AudioRole::Media,
                },
                reason: RevokeReason::Preempted,
            })
            .unwrap();
            send_with_fds(broker_end.as_raw_fd(), &revoked, &[]).unwrap();

            let (srv_b, cli_b) = socketpair_seqpacket().unwrap();
            let g2 = encode_datagram(&BrokerEvent::CapabilityGranted {
                request_id: req_id2,
                capability: BrokerCapability::AudioPlayback {
                    role: AudioRole::Navigation,
                },
                lease_id: 11,
                fd_count: 1,
            })
            .unwrap();
            send_with_fds(broker_end.as_raw_fd(), &g2, &[cli_b.as_raw_fd()]).unwrap();
            drop(cli_b);

            // 3. Undeclared MediaCdm probe -> Denied
            let (n3, _) = recv_with_fds(broker_end.as_raw_fd(), &mut buf).unwrap();
            let req3: BrokerRequest = decode_datagram(&buf[..n3]).unwrap();
            let req_id3 = match req3 {
                BrokerRequest::RequestCapability { request_id, .. } => request_id,
                other => panic!("unexpected req3: {other:?}"),
            };
            let denied = encode_datagram(&BrokerEvent::CapabilityDenied {
                request_id: req_id3,
                capability: BrokerCapability::MediaCdm {
                    system: "com.widevine.alpha".to_owned(),
                },
                reason: BrokerDenyReason::NotDeclaredInManifest,
                detail: "App manifest does not declare drm.widevine".to_owned(),
            })
            .unwrap();
            send_with_fds(broker_end.as_raw_fd(), &denied, &[]).unwrap();
            drop(srv_b);
        });

        let engine = ExamplesEngine::with_broker_fd(Some(app_end), Some(3));
        for _ in 0..50 {
            if engine.sandbox.snapshot().sandbox_mode == "libcontainer" {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(engine.sandbox.snapshot().sandbox_mode, "libcontainer");
        assert_eq!(engine.sandbox.snapshot().capabilities.len(), 2);

        engine
            .dispatch_json(r#"{"module":"app_sandbox","action":"request_audio","role":"media"}"#)
            .unwrap();
        assert_eq!(engine.sandbox.snapshot().audio_lease_id, Some(10));

        engine
            .dispatch_json(
                r#"{"module":"app_sandbox","action":"request_audio","role":"navigation"}"#,
            )
            .unwrap();
        let snap_after = engine.sandbox.snapshot();
        assert_eq!(snap_after.audio_lease_id, Some(11));
        assert_eq!(snap_after.audio_role, "navigation");
        assert!(snap_after.checkpoint_status.contains("Flushed checkpoint"));

        engine
            .dispatch_json(r#"{"module":"app_sandbox","action":"probe_widevine"}"#)
            .unwrap();
        assert!(engine
            .sandbox
            .snapshot()
            .last_probe_result
            .contains("NotDeclaredInManifest"));

        drop(engine);
        broker_thread.join().unwrap();
    }

    #[test]
    fn vehicle_get_state_and_command_roundtrip_via_engine() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = env::temp_dir().join(format!("api-examples-veh-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let sock_path = dir.join("vehicle.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();

        let srv = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut hdr = [0u8; 4];
                stream.read_exact(&mut hdr).unwrap();
                let len = checked_length(u32::from_be_bytes(hdr)).unwrap();
                let mut body = vec![0u8; len];
                stream.read_exact(&mut body).unwrap();
                let req: VehRequest = decode_veh(&body).unwrap();
                let resp = match req {
                    VehRequest::GetState => {
                        let mut signals = BTreeMap::new();
                        signals.insert(
                            "vehicle.speed".to_owned(),
                            Some(Reading::Current(json!(42.5))),
                        );
                        signals.insert("engine.rpm".to_owned(), Some(Reading::Stale));
                        VehResponse::State {
                            state: VehState {
                                cluster_connected: true,
                                adapter_connected: true,
                                source_ready: true,
                                adapter: Some(AdapterDetails {
                                    adapter: Adapter {
                                        name: "TestAdapter".to_owned(),
                                        profile: "sim.basic".to_owned(),
                                        firmware_version: "1.0".to_owned(),
                                    },
                                    protocol_version: "1.0".to_owned(),
                                    write_mode: WriteMode::ListenOnly,
                                }),
                                signals,
                                properties: BTreeMap::new(),
                            },
                        }
                    }
                    VehRequest::Command { id, .. } => VehResponse::CommandResult {
                        id,
                        status: CommandStatus::Unsupported,
                    },
                    VehRequest::Subscribe => VehResponse::Denied,
                };
                stream.write_all(&encode_veh(&resp).unwrap()).unwrap();
            }
        });

        env::set_var("STARSHIP_VEHICLE_LOCAL_SOCKET", &sock_path);
        let engine = ExamplesEngine::with_broker_fd(None, None);
        engine
            .dispatch_json(r#"{"module":"vehicle_data","action":"get_state"}"#)
            .unwrap();

        let snap = engine.vehicle.snapshot();
        assert_eq!(snap.status_label, "Source Ready");
        assert!(snap.cluster_connected);
        assert!(snap.source_ready);
        let speed = snap
            .signals
            .iter()
            .find(|r| r.name == "vehicle.speed")
            .unwrap();
        assert_eq!(speed.value, "42.50 km/h");
        assert_eq!(speed.state, "CURRENT");
        let rpm = snap
            .signals
            .iter()
            .find(|r| r.name == "engine.rpm")
            .unwrap();
        assert_eq!(rpm.state, "STALE");
        let door = snap
            .signals
            .iter()
            .find(|r| r.name == "doors.driver.ajar")
            .unwrap();
        assert_eq!(door.state, "OMITTED");

        engine
            .dispatch_json(
                r#"{"module":"vehicle_data","action":"send_command","tenths_celsius":215}"#,
            )
            .unwrap();
        let snap2 = engine.vehicle.snapshot();
        assert!(snap2.last_command.contains("Unsupported"));

        env::remove_var("STARSHIP_VEHICLE_LOCAL_SOCKET");
        srv.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cluster_widget_module_streams_native_cards_and_frames_zero_untrusted_code() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = env::temp_dir().join(format!("api-examples-wgt-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let host_sock = dir.join("widget-host.sock");
        let listener = UnixListener::bind(&host_sock).unwrap();

        fn read_frame(stream: &mut std::os::unix::net::UnixStream) -> (BoardFrameKind, Vec<u8>) {
            let mut hdr = [0u8; 4];
            stream.read_exact(&mut hdr).unwrap();
            let total = checked_board_frame_length(u32::from_be_bytes(hdr)).unwrap();
            let mut body = vec![0u8; total];
            stream.read_exact(&mut body).unwrap();
            let kind = BoardFrameKind::from_u8(body[0]).unwrap();
            (kind, body[1..].to_vec())
        }

        fn send_ev(stream: &mut std::os::unix::net::UnixStream, ev: &HostEvent) {
            let ctrl = encode_control(ev).unwrap();
            let frame = encode_board_frame(BoardFrameKind::Control, &ctrl[4..]).unwrap();
            stream.write_all(&frame).unwrap();
        }

        let srv = std::thread::spawn(move || {
            // Session 1: StructuredCard (initial TurnByTurn + NowPlaying + StatusCard + Close)
            {
                let (mut stream, _) = listener.accept().unwrap();
                let (kind, body) = read_frame(&mut stream);
                assert_eq!(kind, BoardFrameKind::Control);
                let req: HostRequest = decode_control(&body).unwrap();
                assert!(matches!(
                    req,
                    HostRequest::OpenSession {
                        mode: WidgetPayloadMode::StructuredCard,
                        ..
                    }
                ));
                send_ev(
                    &mut stream,
                    &HostEvent::Approved {
                        session_id: 7,
                        mode: WidgetPayloadMode::StructuredCard,
                        geometry: Some(starship_protocol::widget_ipc::SlotGeometry::default_cluster_slot()),
                        credit_window: starship_protocol::widget_ipc::DEFAULT_CREDIT_WINDOW,
                    },
                );

                // Initial TurnByTurn card
                let (k1, b1) = read_frame(&mut stream);
                assert_eq!(k1, BoardFrameKind::CardPayload);
                let (sid1, card1) = decode_card_frame(&b1).unwrap();
                assert_eq!(sid1, 7);
                assert!(matches!(card1, CardPayload::TurnByTurn { .. }));
                send_ev(&mut stream, &HostEvent::Presented { session_id: 7 });

                // NowPlaying + StatusCard + CloseSession
                let mut got_np = false;
                let mut got_status = false;
                loop {
                    let (k, b) = read_frame(&mut stream);
                    match k {
                        BoardFrameKind::CardPayload => {
                            let (_, card) = decode_card_frame(&b).unwrap();
                            match card {
                                CardPayload::NowPlaying { .. } => got_np = true,
                                CardPayload::StatusCard { .. } => got_status = true,
                                _ => {}
                            }
                        }
                        BoardFrameKind::Control => {
                            let ctrl: HostRequest = decode_control(&b).unwrap();
                            if matches!(ctrl, HostRequest::CloseSession { session_id: 7 }) {
                                break;
                            }
                        }
                        BoardFrameKind::FramePayload => panic!("unexpected pixel frame"),
                    }
                }
                assert!(got_np && got_status);
            }

            // Session 2: FrameStream (negotiates HiDPI 960x640 @ 2.0x JPEG frame + FrameAck + Close)
            {
                let (mut stream, _) = listener.accept().unwrap();
                let (kind, body) = read_frame(&mut stream);
                assert_eq!(kind, BoardFrameKind::Control);
                let HostRequest::OpenSession { mode, .. } = decode_control(&body).unwrap() else {
                    panic!("expected OpenSession");
                };
                assert!(matches!(mode, WidgetPayloadMode::FrameStream { .. }));
                let geom = starship_protocol::widget_ipc::SlotGeometry::from_logical_and_scale(
                    480, 320, 200,
                );
                let negotiated = geom.negotiate_mode(mode);
                send_ev(
                    &mut stream,
                    &HostEvent::Approved {
                        session_id: 8,
                        mode: negotiated,
                        geometry: Some(geom),
                        credit_window: 2,
                    },
                );

                let (k1, b1) = read_frame(&mut stream);
                assert_eq!(k1, BoardFrameKind::FramePayload);
                let (sid, frame) = decode_pixel_frame(&b1).unwrap();
                assert_eq!(sid, 8);
                assert_eq!(frame.width, 960);
                assert_eq!(frame.height, 640);
                assert_eq!(frame.format, starship_protocol::widget_ipc::FrameFormat::Jpeg);
                assert_eq!(frame.seq, 1);
                send_ev(&mut stream, &HostEvent::Presented { session_id: 8 });
                send_ev(
                    &mut stream,
                    &HostEvent::FrameAck {
                        session_id: 8,
                        seq: 1,
                        credits: 1,
                    },
                );

                loop {
                    let (k, b) = read_frame(&mut stream);
                    if k == BoardFrameKind::Control {
                        let ctrl: HostRequest = decode_control(&b).unwrap();
                        if matches!(ctrl, HostRequest::CloseSession { session_id: 8 }) {
                            break;
                        }
                    }
                }
            }
        });

        env::set_var("STARSHIP_WIDGET_HOST_SOCKET", &host_sock);
        let engine = ExamplesEngine::with_broker_fd(None, None);
        engine
            .dispatch_json(r#"{"module":"cluster_widget","action":"spawn"}"#)
            .unwrap();

        for _ in 0..100 {
            if engine.widget.snapshot().presented {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(engine.widget.snapshot().presented);

        engine
            .dispatch_json(
                r#"{"module":"cluster_widget","action":"send_now_playing","title":"Starlight","artist":"Muse","album":"BHaR","progress_ms":15000,"duration_ms":240000,"playing":true}"#,
            )
            .unwrap();
        engine
            .dispatch_json(
                r#"{"module":"cluster_widget","action":"send_status_card","title":"Battery","subtitle":"Ready","badge":"OK","items":[["SoC","82%"]]}"#,
            )
            .unwrap();
        std::thread::sleep(Duration::from_millis(50));
        engine
            .dispatch_json(r#"{"module":"cluster_widget","action":"close"}"#)
            .unwrap();

        // Now exercise Mode B FrameStream
        engine
            .dispatch_json(r#"{"module":"cluster_widget","action":"spawn_frame_stream"}"#)
            .unwrap();
        for _ in 0..100 {
            if engine.widget.snapshot().presented {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(engine.widget.snapshot().presented);
        assert!(engine.widget.snapshot().frames_sent >= 1);
        engine
            .dispatch_json(r#"{"module":"cluster_widget","action":"close"}"#)
            .unwrap();

        srv.join().unwrap();
        env::remove_var("STARSHIP_WIDGET_HOST_SOCKET");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn passive_refresh_preserves_command_result_and_subscription_eof_reports_feed_closed() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = env::temp_dir().join(format!("api-examples-sub-eof-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let sock_path = dir.join("vehicle.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();

        let srv = std::thread::spawn(move || {
            // 1. SendCommand
            {
                let (mut stream, _) = listener.accept().unwrap();
                let mut hdr = [0u8; 4];
                stream.read_exact(&mut hdr).unwrap();
                let len = checked_length(u32::from_be_bytes(hdr)).unwrap();
                let mut body = vec![0u8; len];
                stream.read_exact(&mut body).unwrap();
                let req: VehRequest = decode_veh(&body).unwrap();
                let id = match req {
                    VehRequest::Command { id, .. } => id,
                    other => panic!("unexpected req: {other:?}"),
                };
                let resp = VehResponse::CommandResult {
                    id,
                    status: CommandStatus::Denied,
                };
                stream.write_all(&encode_veh(&resp).unwrap()).unwrap();
            }
            // 2. Passive refresh GetState
            {
                let (mut stream, _) = listener.accept().unwrap();
                let mut hdr = [0u8; 4];
                stream.read_exact(&mut hdr).unwrap();
                let len = checked_length(u32::from_be_bytes(hdr)).unwrap();
                let mut body = vec![0u8; len];
                stream.read_exact(&mut body).unwrap();
                let _req: VehRequest = decode_veh(&body).unwrap();
                let resp = VehResponse::State {
                    state: VehState {
                        cluster_connected: true,
                        adapter_connected: false,
                        source_ready: false,
                        adapter: None,
                        signals: BTreeMap::new(),
                        properties: BTreeMap::new(),
                    },
                };
                stream.write_all(&encode_veh(&resp).unwrap()).unwrap();
            }
            // 3. Subscribe -> emits one State, then drops connection cleanly (EOF)
            {
                let (mut stream, _) = listener.accept().unwrap();
                let mut hdr = [0u8; 4];
                stream.read_exact(&mut hdr).unwrap();
                let len = checked_length(u32::from_be_bytes(hdr)).unwrap();
                let mut body = vec![0u8; len];
                stream.read_exact(&mut body).unwrap();
                let req: VehRequest = decode_veh(&body).unwrap();
                assert!(matches!(req, VehRequest::Subscribe));
                let resp = VehResponse::State {
                    state: VehState {
                        cluster_connected: true,
                        adapter_connected: false,
                        source_ready: false,
                        adapter: None,
                        signals: BTreeMap::new(),
                        properties: BTreeMap::new(),
                    },
                };
                stream.write_all(&encode_veh(&resp).unwrap()).unwrap();
            }
        });

        env::set_var("STARSHIP_VEHICLE_LOCAL_SOCKET", &sock_path);
        let engine = ExamplesEngine::with_broker_fd(None, None);
        engine
            .dispatch_json(
                r#"{"module":"vehicle_data","action":"send_command","tenths_celsius":220}"#,
            )
            .unwrap();
        let after_cmd = engine.vehicle.snapshot();
        assert!(after_cmd.raw_json.contains("command_result"));

        engine.vehicle.refresh_passive();
        let after_passive = engine.vehicle.snapshot();
        assert!(after_passive.cluster_connected);
        assert!(after_passive.raw_json.contains("command_result"));

        let snap_val: serde_json::Value = serde_json::from_str(&engine.snapshot_json()).unwrap();
        assert_eq!(snap_val["link"]["cluster_connected"], json!(true));

        engine
            .dispatch_json(r#"{"module":"vehicle_data","action":"toggle_subscribe"}"#)
            .unwrap();
        for _ in 0..50 {
            if !engine.vehicle.snapshot().subscribing {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let after_sub_eof = engine.vehicle.snapshot();
        assert!(!after_sub_eof.subscribing);
        assert_eq!(after_sub_eof.status_label, "Feed Closed");

        env::remove_var("STARSHIP_VEHICLE_LOCAL_SOCKET");
        srv.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cluster_widget_reports_cluster_offline_when_denied_unavailable() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = env::temp_dir().join(format!("api-examples-wgt-unavail-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let host_sock = dir.join("widget-host.sock");
        let listener = UnixListener::bind(&host_sock).unwrap();
        let srv = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut hdr = [0u8; 4];
            stream.read_exact(&mut hdr).unwrap();
            let len = checked_board_frame_length(u32::from_be_bytes(hdr)).unwrap();
            let mut body = vec![0u8; len];
            stream.read_exact(&mut body).unwrap();
            let denied = encode_control(&HostEvent::Denied {
                reason: DenyReason::ClusterUnavailable,
            })
            .unwrap();
            let frame = encode_board_frame(BoardFrameKind::Control, &denied[4..]).unwrap();
            stream.write_all(&frame).unwrap();
        });

        env::set_var("STARSHIP_WIDGET_HOST_SOCKET", &host_sock);
        let engine = ExamplesEngine::with_broker_fd(None, None);
        engine
            .dispatch_json(r#"{"module":"cluster_widget","action":"spawn"}"#)
            .unwrap();

        for _ in 0..50 {
            let snap = engine.widget.snapshot();
            if !snap.active && snap.phase != "Idle" {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let snap = engine.widget.snapshot();
        assert_eq!(snap.phase, "Cluster Offline");
        assert_eq!(snap.phase_tone, "denied");

        srv.join().unwrap();
        env::remove_var("STARSHIP_WIDGET_HOST_SOCKET");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn phone_connectivity_queries_state_auth_and_location_via_engine() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = env::temp_dir().join(format!("api-examples-phone-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let phone_sock = dir.join("phone.sock");
        let loc_sock = dir.join("location.sock");
        let phone_listener = UnixListener::bind(&phone_sock).unwrap();
        let loc_listener = UnixListener::bind(&loc_sock).unwrap();

        let phone_srv = std::thread::spawn(move || {
            use starship_protocol::phone_ipc::{
                checked_length as p_len, decode as p_decode, encode as p_encode,
                AuthHandoffResult, AuthHandoffStatus, PhoneBattery, PhoneState,
                Request as PReq, Response as PResp, TransportState,
            };
            for _ in 0..2 {
                let (mut stream, _) = phone_listener.accept().unwrap();
                let mut hdr = [0u8; 4];
                stream.read_exact(&mut hdr).unwrap();
                let len = p_len(u32::from_be_bytes(hdr)).unwrap();
                let mut body = vec![0u8; len];
                stream.read_exact(&mut body).unwrap();
                let req: PReq = p_decode(&body).unwrap();
                let resp = match req {
                    PReq::GetState => PResp::State {
                        state: PhoneState {
                            paired: true,
                            device_name: Some("Test iPhone".to_owned()),
                            current_time_iso: Some("2026-12-10T23:30:00Z".to_owned()),
                            transports: TransportState {
                                usb_tether: true,
                                usb_companion: true,
                                ble_connected: true,
                                a2dp_connected: true,
                                internet_online: true,
                            },
                            battery: Some(PhoneBattery {
                                percent: 91,
                                charging: true,
                            }),
                            media: None,
                            notifications: Vec::new(),
                            last_navigation_handoff: None,
                        },
                    },
                    PReq::RequestAuthHandoff {
                        request_id,
                        app_id,
                        provider,
                        ..
                    } => PResp::AuthHandoff {
                        result: AuthHandoffResult {
                            request_id,
                            app_id,
                            provider,
                            status: AuthHandoffStatus::Approved,
                            access_token: Some("starship_ios_tok_apple_music_0001".to_owned()),
                            expires_in_secs: Some(3600),
                            detail: "Approved via Face ID".to_owned(),
                        },
                    },
                    other => panic!("unexpected phone req: {other:?}"),
                };
                stream.write_all(&p_encode(&resp).unwrap()).unwrap();
            }
        });

        let loc_srv = std::thread::spawn(move || {
            use starship_protocol::location_ipc::{
                checked_length as l_len, decode as l_decode, encode as l_encode, FixQuality,
                LocationFix, LocationSourceKind, LocationState, Request as LReq,
                Response as LResp,
            };
            let (mut stream, _) = loc_listener.accept().unwrap();
            let mut hdr = [0u8; 4];
            stream.read_exact(&mut hdr).unwrap();
            let len = l_len(u32::from_be_bytes(hdr)).unwrap();
            let mut body = vec![0u8; len];
            stream.read_exact(&mut body).unwrap();
            let req: LReq = l_decode(&body).unwrap();
            assert_eq!(req, LReq::GetState);
            let resp = LResp::State {
                state: LocationState {
                    source_ready: true,
                    stale: false,
                    device: Some("/dev/ttyACM0".to_owned()),
                    fix: Some(LocationFix {
                        lat: 37.7955,
                        lon: -122.3937,
                        altitude_m: 5.0,
                        speed_mps: 10.0,
                        heading_deg: 45.0,
                        accuracy_m: 4.0,
                        timestamp_ms: 1_700_000_000_000,
                        source: LocationSourceKind::HardwareGnss,
                        quality: FixQuality::Fix3D,
                        satellites: Some(11),
                    }),
                },
            };
            stream.write_all(&l_encode(&resp).unwrap()).unwrap();
        });

        env::set_var("STARSHIP_PHONE_LOCAL_SOCKET", &phone_sock);
        env::set_var("STARSHIP_LOCATION_LOCAL_SOCKET", &loc_sock);
        let engine = ExamplesEngine::with_broker_fd(None, None);
        engine
            .dispatch_json(r#"{"module":"phone_connectivity","action":"refresh"}"#)
            .unwrap();
        let snap = engine.phone.snapshot();
        assert_eq!(snap.device_name, "Test iPhone");
        assert_eq!(snap.battery_percent, 91);
        assert_eq!(snap.location_status, "3D Fix");
        assert_eq!(snap.location_device, "/dev/ttyACM0");

        engine
            .dispatch_json(
                r#"{"module":"phone_connectivity","action":"request_music_auth","provider":"apple_music"}"#,
            )
            .unwrap();
        let snap2 = engine.phone.snapshot();
        assert!(snap2.last_auth_result.contains("starship_ios_tok_apple_music_0001"));

        env::remove_var("STARSHIP_PHONE_LOCAL_SOCKET");
        env::remove_var("STARSHIP_LOCATION_LOCAL_SOCKET");
        phone_srv.join().unwrap();
        loc_srv.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }
}
