use serde::{Deserialize, Serialize};
use std::sync::Arc;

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

#[derive(Serialize)]
pub struct ApiExamplesSnapshot {
    pub catalog: Vec<ExampleCatalogEntry>,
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
}

impl ExamplesEngine {
    pub fn new() -> Self {
        Self {
            widget: cluster_widget::ClusterWidgetModule::new(),
            vehicle: vehicle_data::VehicleDataModule::new(),
        }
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

        serde_json::to_string(&ApiExamplesSnapshot {
            catalog,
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
}
