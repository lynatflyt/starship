use serde::{Deserialize, Serialize};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};

pub mod cluster_widget;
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
    pub widget: cluster_widget::ClusterWidgetSnapshot,
    pub vehicle: vehicle_data::VehicleDataSnapshot,
}

#[derive(Deserialize)]
#[serde(tag = "module", rename_all = "snake_case")]
pub enum ExampleCommand {
    ClusterWidget(cluster_widget::WidgetCommand),
    VehicleData(vehicle_data::VehicleCommand),
}

pub struct ExamplesEngine {
    pub widget: Arc<cluster_widget::ClusterWidgetModule>,
    pub vehicle: Arc<vehicle_data::VehicleDataModule>,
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
        Self {
            widget: cluster_widget::ClusterWidgetModule::new(),
            vehicle: vehicle_data::VehicleDataModule::new(),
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
        let widget = self.widget.snapshot();
        let vehicle = self.vehicle.snapshot();

        let catalog = vec![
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
        ];

        let (link_label, link_tone) = if widget.host_socket_ready && vehicle.cluster_connected {
            ("Cluster Linked", "ok")
        } else if vehicle.cluster_connected {
            ("Vehicle Linked", "info")
        } else if widget.board_socket_present {
            ("Widget Linked", "pending")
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
            widget,
            vehicle,
        })
        .unwrap_or_else(|_| "{}".to_owned())
    }

    pub fn dispatch_json(&self, raw: &str) -> Result<(), String> {
        let cmd: ExampleCommand =
            serde_json::from_str(raw).map_err(|err| format!("invalid command JSON: {err}"))?;
        match cmd {
            ExampleCommand::ClusterWidget(action) => self.widget.handle_command(action),
            ExampleCommand::VehicleData(action) => self.vehicle.handle_command(action),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use starship_common::widget_ctl::send_with_fds;
    use starship_protocol::{
        protostar::{Adapter, Reading, WriteMode},
        vehicle_ipc::{
            checked_length, decode as decode_veh, encode as encode_veh, AdapterDetails,
            CommandStatus, Request as VehRequest, Response as VehResponse, State as VehState,
        },
        widget_ipc::{
            checked_control_length, decode_control, encode_control, DataChannel, DataPacket,
            HostEvent, HostRequest, WidgetControlMsg,
        },
    };
    use std::{
        collections::BTreeMap,
        env, fs,
        io::{Read, Write},
        os::{
            fd::{AsRawFd, OwnedFd},
            unix::net::UnixListener,
        },
        sync::Mutex,
        time::Duration,
    };

    static ENV_LOCK: Mutex<()> = Mutex::new(());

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
        let engine = ExamplesEngine::new();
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
    fn cluster_widget_module_opens_uploads_streams_and_closes() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = env::temp_dir().join(format!("api-examples-wgt-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let fake_elf = dir.join("fake-widget");
        fs::write(&fake_elf, b"\x7fELFmock_widget_payload").unwrap();

        let host_sock = dir.join("widget-host.sock");
        let listener = UnixListener::bind(&host_sock).unwrap();

        let srv = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut hdr = [0u8; 4];
            stream.read_exact(&mut hdr).unwrap();
            let len = checked_control_length(u32::from_be_bytes(hdr)).unwrap();
            let mut body = vec![0u8; len];
            stream.read_exact(&mut body).unwrap();
            let req: HostRequest = decode_control(&body).unwrap();
            assert!(matches!(req, HostRequest::OpenSession { .. }));

            let (host_data, app_data) = socketpair_seqpacket_std();
            let (mut host_up, app_up) = std::os::unix::net::UnixStream::pair().unwrap();

            let approved = encode_control(&HostEvent::Approved {
                session_id: 7,
                upload_needed: true,
            })
            .unwrap();
            send_with_fds(
                stream.as_raw_fd(),
                &approved,
                &[app_data.as_raw_fd(), app_up.as_raw_fd()],
            )
            .unwrap();
            drop(app_data);
            drop(app_up);

            let mut uploaded = Vec::new();
            host_up.read_to_end(&mut uploaded).unwrap();
            assert_eq!(uploaded, b"\x7fELFmock_widget_payload");

            let up_done = encode_control(&HostEvent::UploadComplete { session_id: 7 }).unwrap();
            stream.write_all(&up_done).unwrap();

            let loaded = DataPacket {
                channel: DataChannel::Control,
                flags: 0,
                payload: serde_json::to_vec(&WidgetControlMsg::Loaded { abi_version: 1 }).unwrap(),
            }
            .encode()
            .unwrap();
            unsafe {
                libc::send(
                    host_data.as_raw_fd(),
                    loaded.as_ptr() as *const _,
                    loaded.len(),
                    0,
                );
            }

            let ready = DataPacket {
                channel: DataChannel::Control,
                flags: 0,
                payload: serde_json::to_vec(&WidgetControlMsg::Ready).unwrap(),
            }
            .encode()
            .unwrap();
            unsafe {
                libc::send(
                    host_data.as_raw_fd(),
                    ready.as_ptr() as *const _,
                    ready.len(),
                    0,
                );
            }

            let presented = encode_control(&HostEvent::Presented { session_id: 7 }).unwrap();
            stream.write_all(&presented).unwrap();

            // Receive initial NavData + manual NavData + Asset
            let mut pkt_buf = [0u8; 4096];
            let mut got_nav = false;
            let mut got_asset = false;
            while !got_nav || !got_asset {
                let n = unsafe {
                    libc::recv(
                        host_data.as_raw_fd(),
                        pkt_buf.as_mut_ptr() as *mut _,
                        pkt_buf.len(),
                        0,
                    )
                };
                assert!(n > 0);
                let pkt = DataPacket::decode(&pkt_buf[..n as usize]).unwrap();
                match pkt.channel {
                    DataChannel::NavData => got_nav = true,
                    DataChannel::Asset => got_asset = true,
                    DataChannel::Control => {}
                }
            }

            // Wait for CloseSession
            let mut hdr2 = [0u8; 4];
            stream.read_exact(&mut hdr2).unwrap();
            let len2 = checked_control_length(u32::from_be_bytes(hdr2)).unwrap();
            let mut body2 = vec![0u8; len2];
            stream.read_exact(&mut body2).unwrap();
            let close_req: HostRequest = decode_control(&body2).unwrap();
            assert_eq!(close_req, HostRequest::CloseSession { session_id: 7 });
        });

        fn socketpair_seqpacket_std() -> (OwnedFd, OwnedFd) {
            starship_common::widget_ctl::socketpair_seqpacket().unwrap()
        }

        env::set_var("STARSHIP_WIDGET_HOST_SOCKET", &host_sock);
        env::set_var("STARSHIP_EXAMPLE_WIDGET_BIN", &fake_elf);
        let engine = ExamplesEngine::new();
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
                r##"{"module":"cluster_widget","action":"send_nav_data","title":"Test","maneuver":"Turn Left","subtitle":"Sub","distance_m":100,"heading_deg":270,"accent":"#34d399"}"##,
            )
            .unwrap();
        engine
            .dispatch_json(r#"{"module":"cluster_widget","action":"send_asset","name":"tile.bin"}"#)
            .unwrap();
        std::thread::sleep(Duration::from_millis(50));
        engine
            .dispatch_json(r#"{"module":"cluster_widget","action":"close"}"#)
            .unwrap();

        srv.join().unwrap();
        env::remove_var("STARSHIP_WIDGET_HOST_SOCKET");
        env::remove_var("STARSHIP_EXAMPLE_WIDGET_BIN");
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
                    },
                };
                stream.write_all(&encode_veh(&resp).unwrap()).unwrap();
            }
        });

        env::set_var("STARSHIP_VEHICLE_LOCAL_SOCKET", &sock_path);
        let engine = ExamplesEngine::new();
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

        let fake_elf = dir.join("fake-widget");
        fs::write(&fake_elf, b"\x7fELFmock").unwrap();

        let host_sock = dir.join("widget-host.sock");
        let listener = UnixListener::bind(&host_sock).unwrap();
        let srv = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut hdr = [0u8; 4];
            stream.read_exact(&mut hdr).unwrap();
            let len = checked_control_length(u32::from_be_bytes(hdr)).unwrap();
            let mut body = vec![0u8; len];
            stream.read_exact(&mut body).unwrap();
            let denied = encode_control(&HostEvent::Denied {
                reason: starship_protocol::widget_ipc::DenyReason::ClusterUnavailable,
            })
            .unwrap();
            stream.write_all(&denied).unwrap();
        });

        env::set_var("STARSHIP_WIDGET_HOST_SOCKET", &host_sock);
        env::set_var("STARSHIP_EXAMPLE_WIDGET_BIN", &fake_elf);
        let engine = ExamplesEngine::new();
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
        env::remove_var("STARSHIP_EXAMPLE_WIDGET_BIN");
        let _ = fs::remove_dir_all(&dir);
    }
}
