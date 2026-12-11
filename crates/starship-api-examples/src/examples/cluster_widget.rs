use super::app_sandbox::AppSandboxModule;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use starship_common::widget_ctl::recv_with_fds;
use starship_protocol::widget_ipc::{
    checked_control_length, decode_control, encode_control, DataChannel, DataPacket,
    DataPacketHeader, DenyReason, HostEvent, HostRequest, Sha256Digest, WidgetControlMsg,
    ABI_VERSION, DATA_FLAG_EOF, DATA_FLAG_LATEST_WINS, MAX_BUNDLE_BYTES, MAX_DATA_PACKET_BYTES,
    WIDGET_BOARD_SOCKET, WIDGET_HOST_SOCKET,
};
use std::{
    collections::VecDeque,
    env, fs,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{fs::FileTypeExt, net::UnixStream},
    },
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

const WIDGET_ID: &str = "org.starship.examples.dash_widget";
const MAX_EVENTS: usize = 40;

#[derive(Clone, Serialize)]
pub struct ClusterWidgetSnapshot {
    pub host_socket: String,
    pub host_socket_ready: bool,
    pub board_socket_present: bool,
    pub bundle_status: String,
    pub bundle_sha_short: String,
    pub active: bool,
    pub phase: String,
    pub phase_tone: String,
    pub session_id: Option<u64>,
    pub upload_needed: bool,
    pub guest_loaded: bool,
    pub guest_abi: u32,
    pub guest_ready: bool,
    pub presented: bool,
    pub heartbeat_enabled: bool,
    pub auto_stream: bool,
    pub heartbeat_seq: u64,
    pub nav_sent: u64,
    pub asset_sent: u64,
    pub events: Vec<String>,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum WidgetCommand {
    Spawn,
    Close,
    Heartbeat,
    SetHeartbeatEnabled {
        enabled: bool,
    },
    SetAutoStream {
        enabled: bool,
    },
    SendAsset {
        name: String,
    },
    SendNavData {
        title: String,
        maneuver: String,
        subtitle: String,
        distance_m: u64,
        heading_deg: i32,
        accent: String,
    },
    ClearLog,
}

#[derive(Serialize)]
struct NavPayload<'a> {
    title: &'a str,
    subtitle: &'a str,
    maneuver: &'a str,
    distance_m: u64,
    heading_deg: i32,
    accent: &'a str,
    seq: u64,
}

struct ActiveSession {
    host_writer: UnixStream,
    data_fd: Arc<OwnedFd>,
    session_id: u64,
}

struct BundleInfo {
    path: PathBuf,
    bytes: Vec<u8>,
    sha256: Sha256Digest,
}

struct StateInner {
    generation: u64,
    host_socket: PathBuf,
    host_socket_ready: bool,
    board_socket_present: bool,
    bundle_status: String,
    bundle_sha_short: String,
    active: bool,
    phase: String,
    phase_tone: String,
    session_id: Option<u64>,
    upload_needed: bool,
    guest_loaded: bool,
    guest_abi: u32,
    guest_ready: bool,
    presented: bool,
    heartbeat_enabled: bool,
    auto_stream: bool,
    heartbeat_seq: u64,
    nav_sent: u64,
    asset_sent: u64,
    events: VecDeque<String>,
    session: Option<ActiveSession>,
    last_nav_title: String,
    last_nav_maneuver: String,
    last_nav_subtitle: String,
    last_nav_distance: u64,
    last_nav_heading: i32,
    last_nav_accent: String,
}

impl StateInner {
    fn push_event(&mut self, msg: impl Into<String>) {
        if self.events.len() >= MAX_EVENTS {
            self.events.pop_back();
        }
        self.events.push_front(msg.into());
    }
}

pub struct ClusterWidgetModule {
    sandbox: Arc<AppSandboxModule>,
    inner: Mutex<StateInner>,
}

impl ClusterWidgetModule {
    pub fn new(sandbox: Arc<AppSandboxModule>) -> Arc<Self> {
        let (host_socket, host_socket_ready, board_socket_present) = if sandbox.is_broker_active() {
            (
                PathBuf::from("broker://cluster_widget (STARSHIP_BROKER_FD)"),
                true,
                false,
            )
        } else {
            let hs = resolve_host_socket();
            let ready = is_socket_path(&hs);
            let board = resolve_board_socket().is_some_and(|p| p.exists());
            (hs, ready, board)
        };
        let (bundle_status, bundle_sha_short) = match load_widget_bundle() {
            Ok(info) => {
                let mb = info.bytes.len() as f64 / (1024.0 * 1024.0);
                let hex = info.sha256.to_hex();
                (
                    format!(
                        "{} ({:.2} MiB)",
                        info.path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("starship-example-widget"),
                        mb
                    ),
                    hex[..12].to_owned(),
                )
            }
            Err(err) => (format!("Unavailable: {err}"), "—".to_owned()),
        };

        let mut events = VecDeque::new();
        events.push_front(format!(
            "Ready. Widget host socket: {}",
            host_socket.display()
        ));

        let module = Arc::new(Self {
            sandbox,
            inner: Mutex::new(StateInner {
                generation: 0,
                host_socket,
                host_socket_ready,
                board_socket_present,
                bundle_status,
                bundle_sha_short,
                active: false,
                phase: "Idle".to_owned(),
                phase_tone: "muted".to_owned(),
                session_id: None,
                upload_needed: false,
                guest_loaded: false,
                guest_abi: 0,
                guest_ready: false,
                presented: false,
                heartbeat_enabled: true,
                auto_stream: false,
                heartbeat_seq: 0,
                nav_sent: 0,
                asset_sent: 0,
                events,
                session: None,
                last_nav_title: "Starship Navigation".to_owned(),
                last_nav_maneuver: "Turn Right onto Market St".to_owned(),
                last_nav_subtitle: "ClusterWidget Zero-Trust Demo".to_owned(),
                last_nav_distance: 250,
                last_nav_heading: 90,
                last_nav_accent: "#38bdf8".to_owned(),
            }),
        });

        let worker = Arc::clone(&module);
        thread::spawn(move || worker.keepalive_loop());

        module
    }

    pub fn refresh_link_status(&self) {
        let (host_socket, host_socket_ready, board_socket_present) =
            if self.sandbox.is_broker_active() {
                (
                    PathBuf::from("broker://cluster_widget (STARSHIP_BROKER_FD)"),
                    true,
                    false,
                )
            } else {
                let hs = resolve_host_socket();
                let ready = is_socket_path(&hs);
                let board = resolve_board_socket().is_some_and(|p| p.exists());
                (hs, ready, board)
            };
        let mut guard = self.inner.lock().expect("cluster widget mutex");
        guard.host_socket = host_socket;
        guard.host_socket_ready = host_socket_ready;
        guard.board_socket_present = board_socket_present;
    }

    pub fn snapshot(&self) -> ClusterWidgetSnapshot {
        let guard = self.inner.lock().expect("cluster widget mutex");
        ClusterWidgetSnapshot {
            host_socket: guard.host_socket.display().to_string(),
            host_socket_ready: guard.host_socket_ready,
            board_socket_present: guard.board_socket_present,
            bundle_status: guard.bundle_status.clone(),
            bundle_sha_short: guard.bundle_sha_short.clone(),
            active: guard.active,
            phase: guard.phase.clone(),
            phase_tone: guard.phase_tone.clone(),
            session_id: guard.session_id,
            upload_needed: guard.upload_needed,
            guest_loaded: guard.guest_loaded,
            guest_abi: guard.guest_abi,
            guest_ready: guard.guest_ready,
            presented: guard.presented,
            heartbeat_enabled: guard.heartbeat_enabled,
            auto_stream: guard.auto_stream,
            heartbeat_seq: guard.heartbeat_seq,
            nav_sent: guard.nav_sent,
            asset_sent: guard.asset_sent,
            events: guard.events.iter().cloned().collect(),
        }
    }

    pub fn handle_command(self: &Arc<Self>, cmd: WidgetCommand) -> Result<(), String> {
        match cmd {
            WidgetCommand::Spawn => self.spawn_widget(),
            WidgetCommand::Close => {
                self.close_widget("Closed by radio app");
                Ok(())
            }
            WidgetCommand::Heartbeat => self.send_heartbeat(),
            WidgetCommand::SetHeartbeatEnabled { enabled } => {
                let mut guard = self.inner.lock().expect("cluster widget mutex");
                guard.heartbeat_enabled = enabled;
                guard.push_event(if enabled {
                    "Auto-heartbeat resumed (1.5s interval)".to_owned()
                } else {
                    "Auto-heartbeat PAUSED (cluster lease expires after 4s)".to_owned()
                });
                Ok(())
            }
            WidgetCommand::SetAutoStream { enabled } => {
                let mut guard = self.inner.lock().expect("cluster widget mutex");
                guard.auto_stream = enabled;
                guard.push_event(if enabled {
                    "Auto NavData stream enabled".to_owned()
                } else {
                    "Auto NavData stream stopped".to_owned()
                });
                Ok(())
            }
            WidgetCommand::SendAsset { name } => self.send_sample_asset(&name),
            WidgetCommand::SendNavData {
                title,
                maneuver,
                subtitle,
                distance_m,
                heading_deg,
                accent,
            } => self.send_nav_data(
                &title,
                &maneuver,
                &subtitle,
                distance_m,
                heading_deg,
                &accent,
            ),
            WidgetCommand::ClearLog => {
                let mut guard = self.inner.lock().expect("cluster widget mutex");
                guard.events.clear();
                Ok(())
            }
        }
    }

    fn spawn_widget(self: &Arc<Self>) -> Result<(), String> {
        let bundle = load_widget_bundle()?;
        let mb = bundle.bytes.len() as f64 / (1024.0 * 1024.0);
        let sha_short = bundle.sha256.to_hex()[..12].to_owned();

        let (host_socket, generation) = {
            let mut guard = self.inner.lock().expect("cluster widget mutex");
            if let Some(mut prev) = guard.session.take() {
                let _ = send_control_on_fd(prev.data_fd.as_raw_fd(), &WidgetControlMsg::Shutdown);
                if let Ok(wire) = encode_control(&HostRequest::CloseSession {
                    session_id: prev.session_id,
                }) {
                    let _ = prev.host_writer.write_all(&wire);
                }
            }
            guard.generation += 1;
            guard.host_socket = if self.sandbox.is_broker_active() {
                PathBuf::from("broker://cluster_widget (STARSHIP_BROKER_FD)")
            } else {
                resolve_host_socket()
            };
            guard.bundle_status = format!(
                "{} ({:.2} MiB)",
                bundle
                    .path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("starship-example-widget"),
                mb
            );
            guard.bundle_sha_short = sha_short;
            guard.active = true;
            guard.phase = "Connecting".to_owned();
            guard.phase_tone = "pending".to_owned();
            guard.session_id = None;
            guard.upload_needed = false;
            guard.guest_loaded = false;
            guard.guest_abi = 0;
            guard.guest_ready = false;
            guard.presented = false;
            guard.heartbeat_seq = 0;
            guard.nav_sent = 0;
            guard.asset_sent = 0;
            let open_msg = format!(
                "OpenSession -> {} ({} bytes)",
                guard.host_socket.display(),
                bundle.bytes.len()
            );
            guard.push_event(open_msg);
            (guard.host_socket.clone(), guard.generation)
        };

        let module = Arc::clone(self);
        thread::spawn(move || module.run_session(generation, host_socket, bundle));
        Ok(())
    }

    fn run_session(self: Arc<Self>, generation: u64, host_socket: PathBuf, bundle: BundleInfo) {
        let stream_res = if self.sandbox.is_broker_active() {
            self.sandbox.request_cluster_widget_stream()
        } else {
            UnixStream::connect(&host_socket)
        };
        let mut host_stream = match stream_res {
            Ok(s) => s,
            Err(err) => {
                self.fail_session(
                    generation,
                    "Host Unavailable",
                    "err",
                    format!("Connect {} failed: {err}", host_socket.display()),
                );
                return;
            }
        };
        let _ = host_stream.set_read_timeout(Some(Duration::from_secs(10)));
        let _ = host_stream.set_write_timeout(Some(Duration::from_secs(5)));

        let open_req = HostRequest::OpenSession {
            widget_id: WIDGET_ID.to_owned(),
            bundle_sha256: bundle.sha256,
            bundle_size: bundle.bytes.len() as u64,
            arch: env::consts::ARCH.to_owned(),
        };
        let wire = match encode_control(&open_req) {
            Ok(w) => w,
            Err(err) => {
                self.fail_session(generation, "Encode Error", "err", err.to_string());
                return;
            }
        };
        if let Err(err) = host_stream.write_all(&wire) {
            self.fail_session(
                generation,
                "Host Write Failed",
                "err",
                format!("Send OpenSession failed: {err}"),
            );
            return;
        }

        let first = match read_host_event(&mut host_stream) {
            Ok(Some(ev)) => ev,
            Ok(None) => {
                self.fail_session(
                    generation,
                    "Host Closed",
                    "err",
                    "widget-host closed before replying",
                );
                return;
            }
            Err(err) => {
                self.fail_session(
                    generation,
                    "Host Read Failed",
                    "err",
                    format!("Read OpenSession reply failed: {err}"),
                );
                return;
            }
        };

        let (event, mut fds) = first;
        let (session_id, upload_needed) = match event {
            HostEvent::Approved {
                session_id,
                upload_needed,
            } => (session_id, upload_needed),
            HostEvent::Denied { reason } => {
                let (phase, detail) = match reason {
                    DenyReason::ClusterUnavailable => (
                        "Cluster Offline".to_owned(),
                        "HostEvent::Denied(ClusterUnavailable) — cluster widget board endpoint unreachable (ensure cluster VM is running)".to_owned(),
                    ),
                    other => (
                        format!("Denied: {other:?}"),
                        format!("HostEvent::Denied({other:?})"),
                    ),
                };
                self.fail_session(generation, phase, "denied", detail);
                return;
            }
            HostEvent::UploadFailed { session_id, reason } => {
                self.fail_session(
                    generation,
                    "Upload Failed",
                    "err",
                    format!("Session #{session_id} upload failed: {reason}"),
                );
                return;
            }
            other => {
                self.fail_session(
                    generation,
                    "Unexpected Reply",
                    "err",
                    format!("Unexpected initial HostEvent: {other:?}"),
                );
                return;
            }
        };

        if fds.is_empty() {
            self.fail_session(
                generation,
                "Missing data_fd",
                "err",
                "HostEvent::Approved missing SCM_RIGHTS data_fd",
            );
            return;
        }

        let data_fd = Arc::new(fds.remove(0));
        let upload_fd = if upload_needed {
            if fds.is_empty() {
                self.fail_session(
                    generation,
                    "Missing upload_fd",
                    "err",
                    "upload_needed=true but SCM_RIGHTS upload_fd absent",
                );
                return;
            }
            Some(fds.remove(0))
        } else {
            None
        };

        let Ok(host_writer) = host_stream.try_clone() else {
            self.fail_session(
                generation,
                "Clone Failed",
                "err",
                "clone host stream failed",
            );
            return;
        };

        {
            let mut guard = self.inner.lock().expect("cluster widget mutex");
            if guard.generation != generation {
                return;
            }
            guard.session_id = Some(session_id);
            guard.upload_needed = upload_needed;
            guard.phase = if upload_needed {
                "Uploading ELF".to_owned()
            } else {
                "Starting (Cached)".to_owned()
            };
            guard.phase_tone = "pending".to_owned();
            guard.session = Some(ActiveSession {
                host_writer,
                data_fd: Arc::clone(&data_fd),
                session_id,
            });
            guard.push_event(format!(
                "HostEvent::Approved(session=#{session_id}, upload_needed={upload_needed})"
            ));
        }

        if let Some(up_fd) = upload_fd {
            let bytes = bundle.bytes;
            let module = Arc::clone(&self);
            thread::spawn(move || {
                let mut file = fs::File::from(up_fd);
                if let Err(err) = file.write_all(&bytes) {
                    let still_active = {
                        let guard = module.inner.lock().expect("cluster widget mutex");
                        guard.generation == generation && guard.active
                    };
                    if still_active {
                        module.fail_session(
                            generation,
                            "Upload Error",
                            "err",
                            format!("Write upload_fd failed: {err}"),
                        );
                    }
                }
                // Closing `file` signals EOF to widget-host so cluster finalizes the memfd.
            });
        }

        // Reader thread for `data_fd` (SOCK_SEQPACKET tunnel from guest widget).
        let data_reader_fd = Arc::clone(&data_fd);
        let data_module = Arc::clone(&self);
        thread::spawn(move || {
            let mut buf = vec![0u8; DataPacketHeader::SIZE + MAX_DATA_PACKET_BYTES];
            loop {
                let n = unsafe {
                    libc::recv(
                        data_reader_fd.as_raw_fd(),
                        buf.as_mut_ptr() as *mut libc::c_void,
                        buf.len(),
                        0,
                    )
                };
                if n <= 0 {
                    break;
                }
                let Ok(pkt) = DataPacket::decode(&buf[..n as usize]) else {
                    continue;
                };
                data_module.handle_guest_packet(generation, pkt);
            }
        });

        // Wait indefinitely for host lifecycle events on `host_stream`.
        let _ = host_stream.set_read_timeout(None);
        while let Ok(Some((ev, _))) = read_host_event(&mut host_stream) {
            let should_stop = self.handle_host_event(generation, ev);
            if should_stop {
                return;
            }
        }
        self.mark_closed_if_current(generation, "Host socket closed", "muted");
    }

    fn handle_host_event(self: &Arc<Self>, generation: u64, ev: HostEvent) -> bool {
        let initial_nav = {
            let mut guard = self.inner.lock().expect("cluster widget mutex");
            if guard.generation != generation {
                return true;
            }
            match ev {
                HostEvent::UploadComplete { session_id } => {
                    guard.phase = "Starting Widget".to_owned();
                    guard.phase_tone = "pending".to_owned();
                    guard.push_event(format!("HostEvent::UploadComplete(session=#{session_id})"));
                    None
                }
                HostEvent::UploadFailed { session_id, reason } => {
                    guard.active = false;
                    guard.session = None;
                    guard.phase = "Upload Failed".to_owned();
                    guard.phase_tone = "err".to_owned();
                    guard.push_event(format!(
                        "HostEvent::UploadFailed(session=#{session_id}, {reason})"
                    ));
                    return true;
                }
                HostEvent::Presented { session_id } => {
                    guard.presented = true;
                    guard.phase = "Presented".to_owned();
                    guard.phase_tone = "ok".to_owned();
                    guard.push_event(format!(
                        "HostEvent::Presented(session=#{session_id}) — live on cluster dash!"
                    ));
                    Some((
                        guard.last_nav_title.clone(),
                        guard.last_nav_maneuver.clone(),
                        guard.last_nav_subtitle.clone(),
                        guard.last_nav_distance,
                        guard.last_nav_heading,
                        guard.last_nav_accent.clone(),
                    ))
                }
                HostEvent::NotPresented { session_id, reason } => {
                    guard.active = false;
                    guard.presented = false;
                    guard.session = None;
                    guard.phase = format!("Dropped: {reason:?}");
                    guard.phase_tone = if matches!(
                        reason,
                        starship_protocol::widget_ipc::DropReason::SystemClosed
                    ) {
                        "muted".to_owned()
                    } else {
                        "err".to_owned()
                    };
                    guard.push_event(format!(
                        "HostEvent::NotPresented(session=#{session_id}, reason={reason:?})"
                    ));
                    return true;
                }
                other => {
                    guard.push_event(format!("HostEvent::{other:?}"));
                    None
                }
            }
        };

        if let Some((title, maneuver, subtitle, dist, deg, accent)) = initial_nav {
            let _ = self.send_nav_data(&title, &maneuver, &subtitle, dist, deg, &accent);
        }
        false
    }

    fn handle_guest_packet(&self, generation: u64, pkt: DataPacket) {
        let mut guard = self.inner.lock().expect("cluster widget mutex");
        if guard.generation != generation {
            return;
        }
        match pkt.channel {
            DataChannel::Control => {
                if let Ok(msg) = serde_json::from_slice::<WidgetControlMsg>(&pkt.payload) {
                    match msg {
                        WidgetControlMsg::Loaded { abi_version } => {
                            guard.guest_loaded = true;
                            guard.guest_abi = abi_version;
                            guard.push_event(format!(
                                "Guest -> Control::Loaded(abi_version={abi_version})"
                            ));
                        }
                        WidgetControlMsg::Ready => {
                            guard.guest_ready = true;
                            guard.push_event("Guest -> Control::Ready".to_owned());
                        }
                        WidgetControlMsg::Heartbeat { seq } => {
                            guard.push_event(format!("Guest -> Control::Heartbeat(seq={seq})"));
                        }
                        other => {
                            guard.push_event(format!("Guest -> Control::{other:?}"));
                        }
                    }
                }
            }
            DataChannel::Asset => {
                guard.push_event(format!("Guest -> Asset({} B)", pkt.payload.len()));
            }
            DataChannel::NavData => {
                guard.push_event(format!("Guest -> NavData({} B)", pkt.payload.len()));
            }
        }
    }

    fn fail_session(
        &self,
        generation: u64,
        phase: impl Into<String>,
        tone: &str,
        log: impl Into<String>,
    ) {
        let mut guard = self.inner.lock().expect("cluster widget mutex");
        if guard.generation != generation {
            return;
        }
        guard.active = false;
        guard.presented = false;
        guard.session = None;
        guard.phase = phase.into();
        guard.phase_tone = tone.to_owned();
        guard.push_event(log);
    }

    fn mark_closed_if_current(&self, generation: u64, phase: &str, tone: &str) {
        let mut guard = self.inner.lock().expect("cluster widget mutex");
        if guard.generation != generation || !guard.active {
            return;
        }
        guard.active = false;
        guard.presented = false;
        guard.session = None;
        guard.phase = phase.to_owned();
        guard.phase_tone = tone.to_owned();
        guard.push_event(phase);
    }

    fn close_widget(&self, reason: &str) {
        let mut guard = self.inner.lock().expect("cluster widget mutex");
        guard.generation += 1;
        if let Some(mut sess) = guard.session.take() {
            let _ = send_control_on_fd(sess.data_fd.as_raw_fd(), &WidgetControlMsg::Shutdown);
            if let Ok(wire) = encode_control(&HostRequest::CloseSession {
                session_id: sess.session_id,
            }) {
                let _ = sess.host_writer.write_all(&wire);
            }
        }
        guard.active = false;
        guard.presented = false;
        guard.phase = "Idle".to_owned();
        guard.phase_tone = "muted".to_owned();
        guard.push_event(reason);
    }

    fn send_heartbeat(&self) -> Result<(), String> {
        let (data_fd, seq) = {
            let mut guard = self.inner.lock().expect("cluster widget mutex");
            let fd = guard
                .session
                .as_ref()
                .map(|sess| Arc::clone(&sess.data_fd))
                .ok_or_else(|| "No active widget session".to_owned())?;
            guard.heartbeat_seq += 1;
            let seq = guard.heartbeat_seq;
            (fd, seq)
        };
        send_control_on_fd(data_fd.as_raw_fd(), &WidgetControlMsg::Heartbeat { seq })
            .map_err(|err| format!("Send Heartbeat failed: {err}"))?;
        let mut guard = self.inner.lock().expect("cluster widget mutex");
        guard.push_event(format!("App -> Control::Heartbeat(seq={seq})"));
        Ok(())
    }

    fn send_sample_asset(&self, name: &str) -> Result<(), String> {
        let (data_fd, asset_num) = {
            let mut guard = self.inner.lock().expect("cluster widget mutex");
            let fd = guard
                .session
                .as_ref()
                .map(|sess| Arc::clone(&sess.data_fd))
                .ok_or_else(|| "No active widget session".to_owned())?;
            guard.asset_sent += 1;
            (fd, guard.asset_sent)
        };
        let payload = format!(
            "{{\"asset_name\":\"{name}\",\"chunk\":{asset_num},\"abi\":{ABI_VERSION},\"bytes\":512}}"
        )
        .into_bytes();
        let len = payload.len();
        send_packet_on_fd(
            data_fd.as_raw_fd(),
            DataChannel::Asset,
            DATA_FLAG_EOF,
            payload,
        )
        .map_err(|err| format!("Send Asset failed: {err}"))?;
        let mut guard = self.inner.lock().expect("cluster widget mutex");
        guard.push_event(format!("App -> DataChannel::Asset(#{asset_num}, {len} B)"));
        Ok(())
    }

    fn send_nav_data(
        &self,
        title: &str,
        maneuver: &str,
        subtitle: &str,
        distance_m: u64,
        heading_deg: i32,
        accent: &str,
    ) -> Result<(), String> {
        let (data_fd, seq) = {
            let mut guard = self.inner.lock().expect("cluster widget mutex");
            guard.last_nav_title = title.to_owned();
            guard.last_nav_maneuver = maneuver.to_owned();
            guard.last_nav_subtitle = subtitle.to_owned();
            guard.last_nav_distance = distance_m;
            guard.last_nav_heading = heading_deg;
            guard.last_nav_accent = accent.to_owned();

            let fd = guard
                .session
                .as_ref()
                .map(|sess| Arc::clone(&sess.data_fd))
                .ok_or_else(|| "No active widget session".to_owned())?;
            guard.nav_sent += 1;
            (fd, guard.nav_sent)
        };

        let payload = serde_json::to_vec(&NavPayload {
            title,
            subtitle,
            maneuver,
            distance_m,
            heading_deg,
            accent,
            seq,
        })
        .map_err(|err| err.to_string())?;

        send_packet_on_fd(
            data_fd.as_raw_fd(),
            DataChannel::NavData,
            DATA_FLAG_LATEST_WINS,
            payload,
        )
        .map_err(|err| format!("Send NavData failed: {err}"))?;

        if seq <= 3 || seq % 5 == 0 {
            let mut guard = self.inner.lock().expect("cluster widget mutex");
            guard.push_event(format!(
                "App -> DataChannel::NavData(#{seq}: {maneuver}, {distance_m} m)"
            ));
        }
        Ok(())
    }

    fn keepalive_loop(self: Arc<Self>) {
        let mut last_hb = Instant::now();
        let mut last_stream = Instant::now();
        loop {
            thread::sleep(Duration::from_millis(250));

            let (active, presented, hb_due, stream_due, stream_params) = {
                let mut guard = self.inner.lock().expect("cluster widget mutex");
                let active = guard.active && guard.session.is_some();
                let presented = guard.presented;
                let hb_due = active
                    && guard.heartbeat_enabled
                    && last_hb.elapsed() >= Duration::from_millis(1500);
                let stream_due = active
                    && presented
                    && guard.auto_stream
                    && last_stream.elapsed() >= Duration::from_millis(450);

                if stream_due {
                    guard.last_nav_distance = if guard.last_nav_distance <= 20 {
                        350
                    } else {
                        guard.last_nav_distance - 20
                    };
                    guard.last_nav_heading = (guard.last_nav_heading + 15) % 360;
                }

                let params = (
                    guard.last_nav_title.clone(),
                    guard.last_nav_maneuver.clone(),
                    guard.last_nav_subtitle.clone(),
                    guard.last_nav_distance,
                    guard.last_nav_heading,
                    guard.last_nav_accent.clone(),
                );
                (active, presented, hb_due, stream_due, params)
            };

            if !active {
                continue;
            }
            if hb_due {
                last_hb = Instant::now();
                let _ = self.send_heartbeat();
            }
            if presented && stream_due {
                last_stream = Instant::now();
                let (title, maneuver, subtitle, dist, deg, accent) = stream_params;
                let _ = self.send_nav_data(&title, &maneuver, &subtitle, dist, deg, &accent);
            }
        }
    }
}

fn resolve_host_socket() -> PathBuf {
    if let Some(path) = env::var_os("STARSHIP_WIDGET_HOST_SOCKET") {
        return PathBuf::from(path);
    }
    if let Some(runtime) = env::var_os("XDG_RUNTIME_DIR") {
        let runtime_dir = PathBuf::from(runtime);
        let direct = runtime_dir.join(WIDGET_HOST_SOCKET);
        if direct.exists() {
            return direct;
        }
        if let Some(parent) = runtime_dir.parent() {
            let parent_sock = parent.join(WIDGET_HOST_SOCKET);
            if parent_sock.exists() {
                return parent_sock;
            }
        }
        return direct;
    }
    PathBuf::from("/run/starship").join(WIDGET_HOST_SOCKET)
}

fn resolve_board_socket() -> Option<PathBuf> {
    if let Some(path) = env::var_os("STARSHIP_WIDGET_BOARD_SOCKET") {
        if path.to_str().is_some_and(|s| s.starts_with("tcp://")) {
            return None;
        }
        return Some(PathBuf::from(path));
    }
    let candidate = PathBuf::from("/run/starship").join(WIDGET_BOARD_SOCKET);
    if candidate.exists() {
        return Some(candidate);
    }
    if let Some(runtime) = env::var_os("XDG_RUNTIME_DIR") {
        let runtime_dir = PathBuf::from(runtime);
        if let Some(parent) = runtime_dir.parent() {
            let parent_sock = parent.join(WIDGET_BOARD_SOCKET);
            if parent_sock.exists() {
                return Some(parent_sock);
            }
        }
    }
    None
}

fn is_socket_path(path: &PathBuf) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_socket())
        .unwrap_or(false)
}

fn load_widget_bundle() -> Result<BundleInfo, String> {
    let path = if let Some(explicit) = env::var_os("STARSHIP_EXAMPLE_WIDGET_BIN") {
        PathBuf::from(explicit)
    } else {
        let exe = env::current_exe().map_err(|err| format!("current_exe failed: {err}"))?;
        let dir = exe
            .parent()
            .ok_or_else(|| "cannot locate binary directory".to_owned())?;
        dir.join("starship-example-widget")
    };

    let bytes =
        fs::read(&path).map_err(|err| format!("read widget ELF {}: {err}", path.display()))?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_BUNDLE_BYTES {
        return Err(format!(
            "widget ELF {} size {} outside 1..={MAX_BUNDLE_BYTES} bytes",
            path.display(),
            bytes.len()
        ));
    }
    let digest: [u8; 32] = Sha256::digest(&bytes).into();
    Ok(BundleInfo {
        path,
        bytes,
        sha256: Sha256Digest(digest),
    })
}

fn send_packet_on_fd(fd: i32, channel: DataChannel, flags: u8, payload: Vec<u8>) -> io::Result<()> {
    let wire = DataPacket {
        channel,
        flags,
        payload,
    }
    .encode()?;
    let n = unsafe {
        libc::send(
            fd,
            wire.as_ptr() as *const libc::c_void,
            wire.len(),
            libc::MSG_NOSIGNAL,
        )
    };
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn send_control_on_fd(fd: i32, msg: &WidgetControlMsg) -> io::Result<()> {
    let payload = serde_json::to_vec(msg)?;
    send_packet_on_fd(fd, DataChannel::Control, 0, payload)
}

fn read_host_event(stream: &mut UnixStream) -> io::Result<Option<(HostEvent, Vec<OwnedFd>)>> {
    let mut hdr = [0u8; 4];
    let (mut pos, mut fds) = recv_with_fds(stream.as_raw_fd(), &mut hdr)?;
    if pos == 0 {
        return Ok(None);
    }
    while pos < 4 {
        let (n, extra_fds) = recv_with_fds(stream.as_raw_fd(), &mut hdr[pos..])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated HostEvent header",
            ));
        }
        fds.extend(extra_fds);
        pos += n;
    }
    let len = checked_control_length(u32::from_be_bytes(hdr))?;
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body)?;
    let ev: HostEvent = decode_control(&body)?;
    Ok(Some((ev, fds)))
}
