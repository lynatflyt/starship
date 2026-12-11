use serde::{Deserialize, Serialize};
use starship_common::widget_ctl::{recv_with_fds, send_with_fds};
use starship_protocol::{
    app_broker::{
        decode_datagram, encode_datagram, BrokerCapability, BrokerEvent, BrokerRequest,
        LifecycleState, BROKER_FD_ENV, MAX_MESSAGE_BYTES,
    },
    app_manifest::{AppManifest, AudioRole},
};
use std::{
    collections::{HashMap, VecDeque},
    env, fs, io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::Duration,
};

const EMBEDDED_MANIFEST: &str = include_str!("../../manifest.json");
const MAX_EVENTS: usize = 40;

#[derive(Clone, Serialize)]
pub struct DeclaredCapabilityRow {
    pub id: String,
    pub reason: String,
    pub granted: bool,
}

#[derive(Clone, Serialize)]
pub struct SandboxSnapshot {
    pub broker_active: bool,
    pub wayland_socket_fd: Option<i32>,
    pub broker_fd: Option<i32>,
    pub app_id: String,
    pub app_name: String,
    pub sandbox_mode: String,
    pub lifecycle: String,
    pub lifecycle_tone: String,
    pub audio_active: bool,
    pub audio_role: String,
    pub audio_lease_id: Option<u64>,
    pub audio_tone: String,
    pub checkpoint_status: String,
    pub auto_ack_revoke: bool,
    pub last_probe_result: String,
    pub last_probe_tone: String,
    pub badge_label: String,
    pub badge_tone: String,
    pub capabilities: Vec<DeclaredCapabilityRow>,
    pub events: Vec<String>,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SandboxCommand {
    RequestAudio { role: String },
    ReleaseAudio,
    SetAutoAckRevoke { enabled: bool },
    ProbeWidevine,
    PingBroker,
    ClearLog,
}

type PendingWaiter = mpsc::Sender<(BrokerEvent, Vec<OwnedFd>)>;

struct StateInner {
    broker_active: bool,
    wayland_socket_fd: Option<i32>,
    broker_fd_num: Option<i32>,
    app_id: String,
    app_name: String,
    sandbox_mode: String,
    lifecycle: String,
    lifecycle_tone: String,
    audio_active: bool,
    audio_role: String,
    audio_lease_id: Option<u64>,
    audio_tone: String,
    audio_fd: Option<OwnedFd>,
    checkpoint_status: String,
    auto_ack_revoke: bool,
    last_probe_result: String,
    last_probe_tone: String,
    capabilities: Vec<DeclaredCapabilityRow>,
    events: VecDeque<String>,
}

impl StateInner {
    fn push_event(&mut self, msg: impl Into<String>) {
        if self.events.len() >= MAX_EVENTS {
            self.events.pop_back();
        }
        self.events.push_front(msg.into());
    }
}

pub struct AppSandboxModule {
    broker_sock: Option<Arc<OwnedFd>>,
    write_lock: Mutex<()>,
    pending: Mutex<HashMap<u64, PendingWaiter>>,
    next_req_id: AtomicU64,
    next_ping_seq: AtomicU64,
    inner: Mutex<StateInner>,
}

impl AppSandboxModule {
    pub fn from_env() -> Arc<Self> {
        let wayland_fd = env::var("WAYLAND_SOCKET")
            .ok()
            .and_then(|v| v.parse::<i32>().ok())
            .filter(|&fd| fd >= 0);
        let broker_fd = env::var(BROKER_FD_ENV)
            .ok()
            .and_then(|v| v.parse::<RawFd>().ok())
            .filter(|&fd| fd >= 0)
            .map(|raw| unsafe { OwnedFd::from_raw_fd(raw) });
        Self::with_broker_fd(broker_fd, wayland_fd)
    }

    pub fn with_broker_fd(broker_fd: Option<OwnedFd>, wayland_socket_fd: Option<i32>) -> Arc<Self> {
        let manifest = load_local_manifest();
        let initial_caps: Vec<DeclaredCapabilityRow> = manifest
            .as_ref()
            .map(|m| {
                m.capabilities
                    .iter()
                    .map(|g| DeclaredCapabilityRow {
                        id: g.capability.as_id(),
                        reason: g.reason.clone(),
                        granted: false,
                    })
                    .collect()
            })
            .unwrap_or_default();

        let broker_fd_num = broker_fd.as_ref().map(AsRawFd::as_raw_fd);
        let broker_sock = broker_fd.map(Arc::new);
        let broker_active = broker_sock.is_some();

        let mut events = VecDeque::new();
        if let Some(fd_num) = broker_fd_num {
            events.push_front(format!(
                "Attached to AppBroker on {BROKER_FD_ENV}={fd_num} (SOCK_SEQPACKET); waiting for Welcome"
            ));
        } else {
            events.push_front(format!(
                "{BROKER_FD_ENV} not set — running in standalone preview mode with local manifest"
            ));
        }

        let module = Arc::new(Self {
            broker_sock: broker_sock.clone(),
            write_lock: Mutex::new(()),
            pending: Mutex::new(HashMap::new()),
            next_req_id: AtomicU64::new(1),
            next_ping_seq: AtomicU64::new(1),
            inner: Mutex::new(StateInner {
                broker_active,
                wayland_socket_fd,
                broker_fd_num,
                app_id: manifest
                    .as_ref()
                    .map(|m| m.app_id.clone())
                    .unwrap_or_else(|| "org.starship.examples".to_owned()),
                app_name: manifest
                    .as_ref()
                    .map(|m| m.name.clone())
                    .unwrap_or_else(|| "API Examples".to_owned()),
                sandbox_mode: if broker_active {
                    "connecting".to_owned()
                } else {
                    "standalone".to_owned()
                },
                lifecycle: "Foreground".to_owned(),
                lifecycle_tone: "ok".to_owned(),
                audio_active: false,
                audio_role: "None".to_owned(),
                audio_lease_id: None,
                audio_tone: "muted".to_owned(),
                audio_fd: None,
                checkpoint_status: "No active checkpoint flush yet".to_owned(),
                auto_ack_revoke: true,
                last_probe_result: "Click 'Probe Undeclared Widevine' to verify fail-closed denial"
                    .to_owned(),
                last_probe_tone: "muted".to_owned(),
                capabilities: initial_caps,
                events,
            }),
        });

        if let Some(sock) = broker_sock {
            let reader_mod = Arc::clone(&module);
            thread::spawn(move || reader_mod.reader_loop(sock));
        }

        module
    }

    pub fn is_broker_active(&self) -> bool {
        self.inner.lock().expect("sandbox mutex").broker_active
    }

    pub fn snapshot(&self) -> SandboxSnapshot {
        let guard = self.inner.lock().expect("sandbox mutex");
        let (badge_label, badge_tone) = if guard.broker_active {
            if guard.audio_active {
                (format!("Audio: {}", guard.audio_role), "ok".to_owned())
            } else {
                (guard.sandbox_mode.clone(), "info".to_owned())
            }
        } else {
            ("Standalone".to_owned(), "muted".to_owned())
        };

        SandboxSnapshot {
            broker_active: guard.broker_active,
            wayland_socket_fd: guard.wayland_socket_fd,
            broker_fd: guard.broker_fd_num,
            app_id: guard.app_id.clone(),
            app_name: guard.app_name.clone(),
            sandbox_mode: guard.sandbox_mode.clone(),
            lifecycle: guard.lifecycle.clone(),
            lifecycle_tone: guard.lifecycle_tone.clone(),
            audio_active: guard.audio_active,
            audio_role: guard.audio_role.clone(),
            audio_lease_id: guard.audio_lease_id,
            audio_tone: guard.audio_tone.clone(),
            checkpoint_status: guard.checkpoint_status.clone(),
            auto_ack_revoke: guard.auto_ack_revoke,
            last_probe_result: guard.last_probe_result.clone(),
            last_probe_tone: guard.last_probe_tone.clone(),
            badge_label,
            badge_tone,
            capabilities: guard.capabilities.clone(),
            events: guard.events.iter().cloned().collect(),
        }
    }

    pub fn handle_command(self: &Arc<Self>, cmd: SandboxCommand) -> Result<(), String> {
        match cmd {
            SandboxCommand::RequestAudio { role } => {
                let parsed = role.parse::<AudioRole>().map_err(|e| e.to_owned())?;
                self.request_audio_focus(parsed)
            }
            SandboxCommand::ReleaseAudio => self.release_audio_focus(),
            SandboxCommand::SetAutoAckRevoke { enabled } => {
                let mut guard = self.inner.lock().expect("sandbox mutex");
                guard.auto_ack_revoke = enabled;
                guard.push_event(if enabled {
                    "Cooperative FocusRevoking auto-AckRevoke enabled".to_owned()
                } else {
                    "Auto-AckRevoke disabled (broker will enforce 500ms hard revoke deadline)"
                        .to_owned()
                });
                Ok(())
            }
            SandboxCommand::ProbeWidevine => self.probe_widevine(),
            SandboxCommand::PingBroker => self.ping_broker(),
            SandboxCommand::ClearLog => {
                self.inner.lock().expect("sandbox mutex").events.clear();
                Ok(())
            }
        }
    }

    pub fn request_vehicle_stream(&self) -> io::Result<UnixStream> {
        let (_lease_id, fd) = self
            .request_capability(BrokerCapability::Vehicle)
            .map_err(|err| io::Error::new(io::ErrorKind::PermissionDenied, err))?;
        let owned = fd.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "broker granted Vehicle without SCM_RIGHTS fd",
            )
        })?;
        Ok(UnixStream::from(owned))
    }

    pub fn request_cluster_widget_stream(&self) -> io::Result<UnixStream> {
        let (_lease_id, fd) = self
            .request_capability(BrokerCapability::ClusterWidget)
            .map_err(|err| io::Error::new(io::ErrorKind::PermissionDenied, err))?;
        let owned = fd.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "broker granted ClusterWidget without SCM_RIGHTS fd",
            )
        })?;
        Ok(UnixStream::from(owned))
    }

    pub fn request_phone_stream(&self) -> io::Result<UnixStream> {
        let (_lease_id, fd) = self
            .request_capability(BrokerCapability::Phone)
            .map_err(|err| io::Error::new(io::ErrorKind::PermissionDenied, err))?;
        let owned = fd.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "broker granted Phone without SCM_RIGHTS fd",
            )
        })?;
        Ok(UnixStream::from(owned))
    }

    pub fn request_companion_auth_stream(&self) -> io::Result<UnixStream> {
        let (_lease_id, fd) = self
            .request_capability(BrokerCapability::CompanionAuth)
            .map_err(|err| io::Error::new(io::ErrorKind::PermissionDenied, err))?;
        let owned = fd.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "broker granted CompanionAuth without SCM_RIGHTS fd",
            )
        })?;
        Ok(UnixStream::from(owned))
    }

    pub fn request_location_stream(&self) -> io::Result<UnixStream> {
        let (_lease_id, fd) = self
            .request_capability(BrokerCapability::Location)
            .map_err(|err| io::Error::new(io::ErrorKind::PermissionDenied, err))?;
        let owned = fd.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "broker granted Location without SCM_RIGHTS fd",
            )
        })?;
        Ok(UnixStream::from(owned))
    }

    fn request_audio_focus(&self, role: AudioRole) -> Result<(), String> {
        if !self.is_broker_active() {
            return Err("AppBroker is inactive in standalone mode".to_owned());
        }
        {
            let mut guard = self.inner.lock().expect("sandbox mutex");
            guard.push_event(format!("App -> RequestCapability(AudioPlayback({role}))"));
        }
        let (lease_id, fd) = self.request_capability(BrokerCapability::AudioPlayback { role })?;
        let fd_received = fd.is_some();
        let mut guard = self.inner.lock().expect("sandbox mutex");
        guard.audio_active = true;
        guard.audio_role = role.as_str().to_owned();
        guard.audio_lease_id = Some(lease_id);
        guard.audio_tone = "ok".to_owned();
        guard.audio_fd = fd;
        guard.push_event(format!(
            "App <- CapabilityGranted(AudioPlayback({role}), lease=#{lease_id}, fd_received={fd_received})"
        ));
        Ok(())
    }

    fn release_audio_focus(&self) -> Result<(), String> {
        let lease_id = {
            let guard = self.inner.lock().expect("sandbox mutex");
            guard
                .audio_lease_id
                .ok_or_else(|| "No active AudioPlayback lease".to_owned())?
        };
        {
            let mut guard = self.inner.lock().expect("sandbox mutex");
            guard.audio_fd = None;
            guard.push_event(format!("App -> ReleaseCapability(lease=#{lease_id})"));
        }
        self.send_request(&BrokerRequest::ReleaseCapability { lease_id })
            .map_err(|err| format!("send ReleaseCapability failed: {err}"))
    }

    fn probe_widevine(&self) -> Result<(), String> {
        if !self.is_broker_active() {
            let mut guard = self.inner.lock().expect("sandbox mutex");
            guard.last_probe_result =
                "Standalone mode: drm.widevine is NOT declared in manifest.json".to_owned();
            guard.last_probe_tone = "warn".to_owned();
            return Ok(());
        }
        {
            let mut guard = self.inner.lock().expect("sandbox mutex");
            guard.push_event(
                "App -> RequestCapability(MediaCdm(com.widevine.alpha)) [undeclared probe]",
            );
        }
        match self.request_capability(BrokerCapability::MediaCdm {
            system: "com.widevine.alpha".to_owned(),
        }) {
            Ok((lease_id, _)) => {
                let mut guard = self.inner.lock().expect("sandbox mutex");
                guard.last_probe_result = format!("Unexpectedly granted lease #{lease_id}");
                guard.last_probe_tone = "warn".to_owned();
                Ok(())
            }
            Err(err) => {
                let mut guard = self.inner.lock().expect("sandbox mutex");
                guard.last_probe_result = format!("Denied as expected: {err}");
                guard.last_probe_tone = "ok".to_owned();
                guard.push_event(format!("App <- CapabilityDenied(MediaCdm): {err}"));
                Ok(())
            }
        }
    }

    fn ping_broker(&self) -> Result<(), String> {
        if !self.is_broker_active() {
            return Err("AppBroker is inactive in standalone mode".to_owned());
        }
        let seq = self.next_ping_seq.fetch_add(1, Ordering::Relaxed);
        self.send_request(&BrokerRequest::Ping { seq })
            .map_err(|err| format!("Ping failed: {err}"))?;
        self.inner
            .lock()
            .expect("sandbox mutex")
            .push_event(format!("App -> BrokerRequest::Ping(seq={seq})"));
        Ok(())
    }

    pub fn request_capability(
        &self,
        capability: BrokerCapability,
    ) -> Result<(u64, Option<OwnedFd>), String> {
        if !self.is_broker_active() {
            return Err("AppBroker socket not active".to_owned());
        }
        let request_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        {
            self.pending
                .lock()
                .expect("pending map mutex")
                .insert(request_id, tx);
        }

        if let Err(err) = self.send_request(&BrokerRequest::RequestCapability {
            request_id,
            capability,
        }) {
            self.pending
                .lock()
                .expect("pending map mutex")
                .remove(&request_id);
            return Err(format!("send broker request failed: {err}"));
        }

        let (ev, mut fds) = rx.recv_timeout(Duration::from_secs(5)).map_err(|err| {
            self.pending
                .lock()
                .expect("pending map mutex")
                .remove(&request_id);
            format!("timed out waiting for broker response: {err}")
        })?;

        match ev {
            BrokerEvent::CapabilityGranted { lease_id, .. } => Ok((lease_id, fds.drain(..).next())),
            BrokerEvent::CapabilityDenied { reason, detail, .. } => {
                Err(format!("{reason:?}: {detail}"))
            }
            other => Err(format!("unexpected broker reply: {other:?}")),
        }
    }

    fn send_request(&self, req: &BrokerRequest) -> io::Result<()> {
        let Some(sock) = &self.broker_sock else {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "broker socket unavailable",
            ));
        };
        let wire = encode_datagram(req)?;
        let _guard = self.write_lock.lock().expect("broker write mutex");
        send_with_fds(sock.as_raw_fd(), &wire, &[]).map(|_| ())
    }

    fn reader_loop(self: Arc<Self>, sock: Arc<OwnedFd>) {
        let mut buf = vec![0u8; MAX_MESSAGE_BYTES];
        loop {
            let (n, fds) = match recv_with_fds(sock.as_raw_fd(), &mut buf) {
                Ok(res) => res,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    let mut guard = self.inner.lock().expect("sandbox mutex");
                    guard.broker_active = false;
                    guard.audio_active = false;
                    guard.audio_lease_id = None;
                    guard.audio_fd = None;
                    guard.push_event(format!("AppBroker socket read ended: {err}"));
                    break;
                }
            };
            if n == 0 {
                let mut guard = self.inner.lock().expect("sandbox mutex");
                guard.broker_active = false;
                guard.audio_active = false;
                guard.audio_lease_id = None;
                guard.audio_fd = None;
                guard.push_event("AppBroker closed connection".to_owned());
                break;
            }
            let Ok(ev) = decode_datagram::<BrokerEvent>(&buf[..n]) else {
                continue;
            };
            self.handle_broker_event(ev, fds);
        }
    }

    fn handle_broker_event(&self, ev: BrokerEvent, fds: Vec<OwnedFd>) {
        match ev {
            BrokerEvent::CapabilityGranted { request_id, .. }
            | BrokerEvent::CapabilityDenied { request_id, .. } => {
                if let Some(tx) = self
                    .pending
                    .lock()
                    .expect("pending map mutex")
                    .remove(&request_id)
                {
                    let _ = tx.send((ev, fds));
                }
            }
            BrokerEvent::Welcome {
                app_id,
                app_name,
                sandbox_mode,
                lifecycle,
                approved_capabilities,
            } => {
                let (lc_label, lc_tone) = format_lifecycle(lifecycle);
                let mut guard = self.inner.lock().expect("sandbox mutex");
                guard.app_id = app_id.clone();
                guard.app_name = app_name;
                guard.sandbox_mode = sandbox_mode.clone();
                guard.lifecycle = lc_label.to_owned();
                guard.lifecycle_tone = lc_tone.to_owned();
                guard.capabilities = approved_capabilities
                    .into_iter()
                    .map(|g| DeclaredCapabilityRow {
                        id: g.capability.as_id(),
                        reason: g.reason,
                        granted: true,
                    })
                    .collect();
                let cap_count = guard.capabilities.len();
                guard.push_event(format!(
                    "Broker <- Welcome(app={app_id}, mode={sandbox_mode}, caps={cap_count})"
                ));
            }
            BrokerEvent::FocusRevoking {
                lease_id,
                capability,
                reason,
                requested_by,
                deadline_ms,
            } => {
                let checkpoint_msg = flush_playback_checkpoint(lease_id, &requested_by);
                let auto_ack = {
                    let mut guard = self.inner.lock().expect("sandbox mutex");
                    guard.audio_fd = None;
                    guard.audio_tone = "warn".to_owned();
                    guard.checkpoint_status = checkpoint_msg.clone();
                    guard.push_event(format!(
                        "Broker <- FocusRevoking(lease=#{lease_id}, {capability:?}, reason={reason:?}, by={requested_by}, deadline={deadline_ms}ms) -> {checkpoint_msg}"
                    ));
                    guard.auto_ack_revoke
                };
                if auto_ack
                    && self
                        .send_request(&BrokerRequest::AckRevoke { lease_id })
                        .is_ok()
                {
                    self.inner
                        .lock()
                        .expect("sandbox mutex")
                        .push_event(format!("App -> AckRevoke(lease=#{lease_id})"));
                }
            }
            BrokerEvent::CapabilityRevoked {
                lease_id,
                capability,
                reason,
            } => {
                let mut guard = self.inner.lock().expect("sandbox mutex");
                if guard.audio_lease_id == Some(lease_id) {
                    guard.audio_active = false;
                    guard.audio_lease_id = None;
                    guard.audio_role = "None".to_owned();
                    guard.audio_tone = "muted".to_owned();
                    guard.audio_fd = None;
                }
                guard.push_event(format!(
                    "Broker <- CapabilityRevoked(lease=#{lease_id}, {capability:?}, reason={reason:?})"
                ));
            }
            BrokerEvent::LifecycleChanged { state } => {
                let (lc_label, lc_tone) = format_lifecycle(state);
                let mut guard = self.inner.lock().expect("sandbox mutex");
                guard.lifecycle = lc_label.to_owned();
                guard.lifecycle_tone = lc_tone.to_owned();
                guard.push_event(format!("Broker <- LifecycleChanged({lc_label})"));
            }
            BrokerEvent::Pong { seq } => {
                self.inner
                    .lock()
                    .expect("sandbox mutex")
                    .push_event(format!("Broker <- Pong(seq={seq})"));
            }
        }
    }
}

fn format_lifecycle(state: LifecycleState) -> (&'static str, &'static str) {
    match state {
        LifecycleState::Foreground => ("Foreground", "ok"),
        LifecycleState::Background => ("Background", "warn"),
        LifecycleState::Suspending => ("Suspending", "err"),
    }
}

fn flush_playback_checkpoint(lease_id: u64, requested_by: &str) -> String {
    let dir = env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(env::temp_dir);
    let path = dir.join("starship-playback-checkpoint.json");
    let body = format!(
        "{{\"flushed_lease_id\":{lease_id},\"preempted_by\":\"{requested_by}\",\"position_ms\":42150}}\n"
    );
    match fs::write(&path, body) {
        Ok(()) => format!("Flushed checkpoint to {}", path.display()),
        Err(err) => format!("Checkpoint write skipped ({err})"),
    }
}

fn load_local_manifest() -> Option<AppManifest> {
    if let Some(path) = env::var_os("STARSHIP_APP_MANIFEST") {
        if let Ok(bytes) = fs::read(&path) {
            if let Ok(m) = AppManifest::parse_json(&bytes) {
                return Some(m);
            }
        }
    }
    for path in [
        "/app/manifest.json",
        "/etc/starship/apps/org.starship.examples/manifest.json",
    ] {
        if let Ok(bytes) = fs::read(path) {
            if let Ok(m) = AppManifest::parse_json(&bytes) {
                return Some(m);
            }
        }
    }
    AppManifest::parse_json(EMBEDDED_MANIFEST.as_bytes()).ok()
}
