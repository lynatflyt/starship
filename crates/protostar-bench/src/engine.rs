use crate::{
    cli::Options,
    ipc::{CommandRequest, WakeSignal},
    trace::{Direction, PacketRecord, WireTrace},
};
use anyhow::{bail, Context, Result};
use protostar_types::{
    adapter::AdapterSession,
    signals::{
        sim_basic, DriverDoorAjar, DriverDoorLocked, EngineRpm, ProtoStarSignal, SignalBinding,
        SourceStatus, VehicleSpeed,
    },
    wire::encode_frame_with_crc_xor,
    KIND_HEARTBEAT, KIND_OBSERVATION, MAX_PACKET, MAX_PAYLOAD,
};
use serde::{Deserialize, Serialize};
use starship_protocol::vehicle_ipc::State;
use std::{
    collections::VecDeque,
    env,
    ffi::CString,
    fs::{self, OpenOptions},
    io::{self, BufRead, BufReader, ErrorKind},
    os::unix::{
        fs::PermissionsExt,
        io::{AsRawFd, FromRawFd, OwnedFd},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, Sender},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const MAX_LOGS: usize = 30;
const TX_CAP: usize = 16384;
/// 115200 8N1 serial line rate (10 bits per byte = 11,520 bytes/sec).
const SERIAL_BYTES_PER_SEC: f64 = 11_520.0;
/// Small idle credit so a single live observation packet can start transmitting immediately.
const SERIAL_BURST_CAP: f64 = 32.0;

#[derive(Clone, Serialize)]
pub struct BenchInputSnapshot {
    pub speed: f64,
    pub door: &'static str,
    pub rpm: u32,
    pub lock: &'static str,
    pub paused: bool,
    pub source_ready: bool,
    pub link_up: bool,
    pub active: bool,
    pub attached: bool,
    pub fragment: bool,
}

#[derive(Clone, Serialize)]
pub struct BenchSnapshot {
    pub input: BenchInputSnapshot,
    pub device: String,
    pub managed: bool,
    pub receiver: &'static str,
    pub manifest: String,
    pub state: Option<State>,
    pub feed_error: Option<String>,
    pub packet_revision: u64,
    pub packets: Vec<PacketRecord>,
    pub logs: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandUpdate {
    pub speed: Option<f64>,
    pub door: Option<String>,
    pub rpm: Option<u32>,
    pub lock: Option<String>,
    pub paused: Option<bool>,
    pub source_ready: Option<bool>,
    pub link_up: Option<bool>,
    pub attached: Option<bool>,
    pub sample: Option<bool>,
    pub heartbeat: Option<bool>,
    pub fragment: Option<bool>,
    pub fault: Option<String>,
}

pub struct SharedState {
    snapshot: Mutex<BenchSnapshot>,
}

impl SharedState {
    pub fn new(initial: BenchSnapshot) -> Self {
        Self {
            snapshot: Mutex::new(initial),
        }
    }

    pub fn snapshot_json(&self) -> String {
        let guard = self.snapshot.lock().expect("snapshot mutex poisoned");
        serde_json::to_string(&*guard).unwrap_or_else(|_| "{}".to_owned())
    }

    pub fn set_vehicle_state(&self, state: Option<State>, feed_error: Option<String>) {
        let mut guard = self.snapshot.lock().expect("snapshot mutex poisoned");
        guard.state = state;
        guard.feed_error = feed_error;
    }

    pub fn push_log(&self, line: String) {
        let mut guard = self.snapshot.lock().expect("snapshot mutex poisoned");
        if guard.logs.len() >= MAX_LOGS {
            guard.logs.remove(0);
        }
        guard.logs.push(line);
    }

    fn update_from_engine(&self, input: BenchInputSnapshot, trace: &WireTrace) {
        let mut guard = self.snapshot.lock().expect("snapshot mutex poisoned");
        guard.input = input;
        if guard.packet_revision != trace.revision() {
            guard.packet_revision = trace.revision();
            guard.packets = trace.packets();
        }
    }
}

enum Endpoint {
    None,
    Pty { master: OwnedFd, _slave: OwnedFd },
    Socket(UnixStream),
}

impl Endpoint {
    fn is_attached(&self) -> bool {
        !matches!(self, Self::None)
    }

    fn fd(&self) -> Option<i32> {
        match self {
            Self::None => None,
            Self::Pty { master, .. } => Some(master.as_raw_fd()),
            Self::Socket(stream) => Some(stream.as_raw_fd()),
        }
    }
}

pub struct BenchEngine {
    pub shared: Arc<SharedState>,
    pub cmd_tx: Sender<CommandRequest>,
    wake: Arc<WakeSignal>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    children: Vec<Child>,
    _runtime_temp: Option<tempfile::TempDir>,
    _lock_file: fs::File,
    device_symlink: PathBuf,
}

impl BenchEngine {
    pub fn start(opts: &Options) -> Result<Self> {
        fs::create_dir_all(&opts.directory)?;
        let devices_dir = opts.directory.join("device");
        if opts.connect_socket.is_none() {
            fs::create_dir_all(&devices_dir)?;
            let _ = fs::set_permissions(&devices_dir, fs::Permissions::from_mode(0o755));
        }
        let device_symlink = devices_dir.join("adapter.tty");
        if device_symlink.is_symlink() {
            let _ = fs::remove_file(&device_symlink);
        }

        let lock_file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(opts.directory.join("simulator.lock"))?;
        let lock_rc = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if lock_rc != 0 {
            bail!(
                "another simulator instance is using {}",
                opts.directory.display()
            );
        }

        let mut json_buf = [0u8; MAX_PAYLOAD];
        let manifest_raw = sim_basic::MANIFEST.encode_json(&mut json_buf)?;
        let manifest_val: serde_json::Value = serde_json::from_slice(manifest_raw)?;
        let manifest_pretty = serde_json::to_string_pretty(&manifest_val)?;

        let managed = opts.vehicle_socket.is_none() && opts.connect_socket.is_none();
        let receiver = if opts.both {
            "both"
        } else if opts.cluster {
            "cluster"
        } else if managed {
            "standalone"
        } else {
            "external"
        };

        let endpoint_display = opts.connect_socket.as_ref().unwrap_or(&device_symlink);
        let endpoint_abs = fs::canonicalize(endpoint_display.parent().unwrap_or(Path::new(".")))
            .map(|p| p.join(endpoint_display.file_name().unwrap_or_default()))
            .unwrap_or_else(|_| endpoint_display.to_owned());

        let initial_input = BenchInputSnapshot {
            speed: opts.speed.kmh_f64(),
            door: if opts.door.is_open() {
                "open"
            } else {
                "closed"
            },
            rpm: opts.rpm.rpm(),
            lock: if opts.locked.is_locked() {
                "locked"
            } else {
                "unlocked"
            },
            paused: false,
            source_ready: true,
            link_up: true,
            active: false,
            attached: false,
            fragment: opts.fragment_packets,
        };

        let shared = Arc::new(SharedState::new(BenchSnapshot {
            input: initial_input,
            device: endpoint_abs.display().to_string(),
            managed,
            receiver,
            manifest: manifest_pretty,
            state: None,
            feed_error: None,
            packet_revision: 0,
            packets: Vec::new(),
            logs: Vec::new(),
        }));

        let stop = Arc::new(AtomicBool::new(false));
        let wake = Arc::new(WakeSignal::new().context("create simulator wake pipe")?);
        let mut threads = Vec::new();
        let mut children = Vec::new();
        let mut runtime_temp = None;

        // Spawn managed processes (starship-vehicled cluster and optionally starshipd cluster)
        let vehicle_socket_to_watch = if managed {
            let temp = tempfile::Builder::new()
                .prefix("protostar-ui-")
                .tempdir()
                .context("create managed bench runtime dir")?;
            fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700))
                .context("set managed bench runtime dir permissions")?;
            let sock = temp.path().join("vehicle.sock");
            let exe = env::current_exe()?;
            let bin_dir = exe.parent().context("resolve bench binary directory")?;
            let vehicled_bin = opts
                .vehicled
                .clone()
                .unwrap_or_else(|| bin_dir.join("starship-vehicled"));
            if !vehicled_bin.exists() {
                bail!(
                    "{} is unavailable. Run cargo build --locked -p starship-vehicled.",
                    vehicled_bin.display()
                );
            }

            let mut v_cmd = Command::new(&vehicled_bin);
            v_cmd
                .arg("cluster")
                .env("XDG_RUNTIME_DIR", temp.path())
                .env("STARSHIP_VEHICLE_LOCAL_SOCKET", &sock)
                .env("STARSHIP_PROTOSTAR_DEVICE", &endpoint_abs)
                .env("STARSHIP_VEHICLE_BENCH", "1")
                .env_remove("STARSHIP_VEHICLE_POLICY")
                .env_remove("STARSHIP_VEHICLE_BOARD_SOCKET")
                .env_remove("STARSHIP_VEHICLE_LOCAL_GROUP_ONLY")
                .stderr(Stdio::piped());
            let mut v_child = v_cmd.spawn().context("start starship-vehicled")?;
            if let Some(stderr) = v_child.stderr.take() {
                let s = Arc::clone(&shared);
                threads.push(thread::spawn(move || {
                    for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                        s.push_log(line);
                    }
                }));
            }
            children.push(v_child);

            if opts.cluster || opts.both {
                let starshipd_bin = bin_dir.join("starshipd");
                if !starshipd_bin.exists() {
                    bail!(
                        "{} is unavailable. Build starshipd first.",
                        starshipd_bin.display()
                    );
                }
                let profile_arg = if opts.both { "both" } else { "cluster" };
                let mut d_cmd = Command::new(&starshipd_bin);
                d_cmd
                    .arg(profile_arg)
                    .env("STARSHIP_RUNTIME_DIR", temp.path())
                    .env("STARSHIP_VEHICLE_LOCAL_SOCKET", &sock)
                    .env_remove("STARSHIP_VEHICLE_POLICY")
                    .env_remove("STARSHIP_VEHICLE_BOARD_SOCKET")
                    .env_remove("STARSHIP_VEHICLE_LOCAL_GROUP_ONLY")
                    .stderr(Stdio::piped());
                let mut d_child = d_cmd.spawn().context("start starshipd")?;
                if let Some(stderr) = d_child.stderr.take() {
                    let s = Arc::clone(&shared);
                    threads.push(thread::spawn(move || {
                        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                            s.push_log(line);
                        }
                    }));
                }
                children.push(d_child);
            }
            runtime_temp = Some(temp);
            Some(sock)
        } else {
            opts.vehicle_socket.clone()
        };

        if let Some(sock) = vehicle_socket_to_watch {
            let s = Arc::clone(&shared);
            let st = Arc::clone(&stop);
            threads.push(thread::spawn(move || {
                crate::ipc::run_vehicle_watcher(&sock, s, st);
            }));
        }

        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
        {
            let control_path = opts.directory.join("control.sock");
            let tx_clone = cmd_tx.clone();
            let wake_clone = Arc::clone(&wake);
            let st = Arc::clone(&stop);
            threads.push(thread::spawn(move || {
                crate::ipc::run_control_server(&control_path, tx_clone, wake_clone, st);
            }));
        }

        {
            let sim_opts = opts.clone();
            let symlink = device_symlink.clone();
            let s = Arc::clone(&shared);
            let wake_clone = Arc::clone(&wake);
            let st = Arc::clone(&stop);
            threads.push(thread::spawn(move || {
                run_sim_loop(sim_opts, symlink, s, cmd_rx, wake_clone, st);
            }));
        }

        Ok(Self {
            shared,
            cmd_tx,
            wake,
            stop,
            threads,
            children,
            _runtime_temp: runtime_temp,
            _lock_file: lock_file,
            device_symlink,
        })
    }

    pub fn send_command(&self, update: CommandUpdate) -> Result<(), String> {
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        self.cmd_tx
            .send(CommandRequest {
                update,
                reply: reply_tx,
            })
            .map_err(|_| "Simulator engine stopped".to_owned())?;
        self.wake.notify();
        reply_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|_| "Simulator did not respond".to_owned())?
    }
}

impl Drop for BenchEngine {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.wake.notify();
        for child in &mut self.children {
            unsafe {
                libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
            }
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        for child in &mut self.children {
            loop {
                match child.try_wait() {
                    Ok(Some(_)) | Err(_) => break,
                    Ok(None) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(20))
                    }
                    Ok(None) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
        while let Some(handle) = self.threads.pop() {
            let _ = handle.join();
        }
        let _ = fs::remove_file(&self.device_symlink);
    }
}

struct SimCore {
    opts: Options,
    device_symlink: PathBuf,
    endpoint: Endpoint,
    want_attached: bool,
    session: AdapterSession,
    trace: WireTrace,
    tx_buf: VecDeque<u8>,
    tx_budget: f64,
    last_tx_refill: Instant,
    speed: VehicleSpeed,
    rpm: EngineRpm,
    door: DriverDoorAjar,
    locked: DriverDoorLocked,
    paused: bool,
    source_ready: bool,
    link_up: bool,
    fragment: bool,
    last_packet: Instant,
    next_frag_at: Instant,
}

impl SimCore {
    fn new(opts: Options, device_symlink: PathBuf) -> Self {
        let now = Instant::now();
        Self {
            speed: opts.speed,
            rpm: opts.rpm,
            door: opts.door,
            locked: opts.locked,
            fragment: opts.fragment_packets,
            want_attached: !opts.start_detached,
            opts,
            device_symlink,
            endpoint: Endpoint::None,
            session: AdapterSession::new(),
            trace: WireTrace::new(),
            tx_buf: VecDeque::new(),
            tx_budget: SERIAL_BURST_CAP,
            last_tx_refill: now,
            paused: false,
            source_ready: true,
            link_up: true,
            last_packet: now,
            next_frag_at: now,
        }
    }

    fn refill_tx_budget(&mut self, now: Instant) {
        let dt = now
            .saturating_duration_since(self.last_tx_refill)
            .as_secs_f64();
        self.last_tx_refill = now;
        self.tx_budget = (self.tx_budget + dt * SERIAL_BYTES_PER_SEC).min(SERIAL_BURST_CAP);
    }

    fn can_flush_now(&mut self, now: Instant) -> bool {
        if self.tx_buf.is_empty() {
            return false;
        }
        if self.fragment {
            return now >= self.next_frag_at;
        }
        self.refill_tx_budget(now);
        self.tx_budget >= 1.0
    }

    fn attach(&mut self) {
        self.want_attached = true;
        if self.endpoint.is_attached() {
            return;
        }
        if let Some(sock_path) = &self.opts.connect_socket {
            let Ok(stream) = UnixStream::connect(sock_path) else {
                return;
            };
            if stream.set_nonblocking(true).is_err() {
                return;
            }
            self.endpoint = Endpoint::Socket(stream);
            self.trace.reset_streams();
            return;
        }

        if let Ok((master, slave, pty_path)) = open_raw_pty(self.opts.group) {
            let _ = fs::remove_file(&self.device_symlink);
            if std::os::unix::fs::symlink(&pty_path, &self.device_symlink).is_ok() {
                self.endpoint = Endpoint::Pty {
                    master,
                    _slave: slave,
                };
                self.trace.reset_streams();
            }
        }
    }

    fn detach(&mut self, keep_wanted: bool) {
        if !keep_wanted {
            self.want_attached = false;
        }
        self.session.reset();
        self.tx_buf.clear();
        if matches!(self.endpoint, Endpoint::Pty { .. }) {
            let _ = fs::remove_file(&self.device_symlink);
        }
        self.endpoint = Endpoint::None;
    }

    fn queue_bytes(&mut self, bytes: &[u8]) {
        if !self.endpoint.is_attached() || self.tx_buf.len() + bytes.len() > TX_CAP {
            if self.tx_buf.len() + bytes.len() > TX_CAP {
                self.session.reset();
                self.tx_buf.clear();
            }
            return;
        }
        self.tx_buf.extend(bytes);
    }

    fn start_session(&mut self) {
        self.tx_buf.clear();
        let mut frame_buf = [0u8; MAX_PACKET * 2];
        if let Ok(len) = self.session.begin_session_from_def(
            &sim_basic::MANIFEST,
            SourceStatus::from(self.source_ready),
            &mut frame_buf,
        ) {
            self.queue_bytes(&frame_buf[..len]);
            self.last_packet = Instant::now();
            self.publish_initial_observations();
        }
    }

    fn publish_initial_observations(&mut self) {
        if !self.source_ready {
            return;
        }
        if !self.paused {
            self.send_signal(&sim_basic::SPEED, self.speed);
        }
        self.send_signal(&sim_basic::DOOR, self.door);
        self.send_signal(&sim_basic::RPM, self.rpm);
        self.send_signal(&sim_basic::LOCK, self.locked);
    }

    fn send_signal<T: ProtoStarSignal>(&mut self, binding: &SignalBinding<T>, value: T) {
        let mut buf = [0u8; 64];
        if let Ok(n) = self.session.encode_signal(binding, value, &mut buf) {
            self.queue_bytes(&buf[..n]);
            self.last_packet = Instant::now();
        }
    }

    fn send_source_status(&mut self) {
        let mut buf = [0u8; 64];
        if let Ok(n) = self
            .session
            .encode_source_status(SourceStatus::from(self.source_ready), &mut buf)
        {
            self.queue_bytes(&buf[..n]);
            self.last_packet = Instant::now();
        }
        if self.source_ready {
            self.publish_initial_observations();
        }
    }

    fn send_heartbeat(&mut self) {
        let mut buf = [0u8; 64];
        if let Ok(n) = self.session.encode_heartbeat(&mut buf) {
            self.queue_bytes(&buf[..n]);
            self.last_packet = Instant::now();
        }
    }

    fn apply_update(&mut self, upd: CommandUpdate) -> Result<(), String> {
        let mut speed = self.speed;
        if let Some(v) = upd.speed {
            speed = VehicleSpeed::try_from(v).map_err(|e| e.to_string())?;
            if speed.kmh_x100() > u32::from(u16::MAX) {
                return Err("speed must be between 0 and 655.35 km/h".to_owned());
            }
        }
        let mut rpm = self.rpm;
        if let Some(v) = upd.rpm {
            let v16 = u16::try_from(v)
                .map_err(|_| "RPM must be a whole number between 0 and 65535".to_owned())?;
            rpm = EngineRpm::from(v16);
        }
        let door = match upd.door.as_deref() {
            Some("open") => DriverDoorAjar::OPEN,
            Some("closed") => DriverDoorAjar::CLOSED,
            Some(other) => return Err(format!("invalid door value {other:?}")),
            None => self.door,
        };
        let locked = match upd.lock.as_deref() {
            Some("locked") => DriverDoorLocked::LOCKED,
            Some("unlocked") => DriverDoorLocked::UNLOCKED,
            Some(other) => return Err(format!("invalid lock value {other:?}")),
            None => self.locked,
        };
        let paused = upd.paused.unwrap_or(self.paused);
        let source_ready = upd.source_ready.unwrap_or(self.source_ready);
        let link_up = upd.link_up.unwrap_or(self.link_up);
        let attached = upd.attached.unwrap_or(self.endpoint.is_attached());
        let fragment = upd.fragment.unwrap_or(self.fragment);
        let sample = upd.sample.unwrap_or(false);
        let heartbeat = upd.heartbeat.unwrap_or(false);

        if let Some(fault) = upd.fault.as_deref() {
            if !matches!(fault, "crc" | "gap" | "payload" | "oversize") {
                return Err(format!("unknown fault {fault:?}"));
            }
            if !(self.session.is_active() && link_up && attached) {
                return Err("wait for the host to establish a session".to_owned());
            }
        }
        if (heartbeat || sample) && !(self.session.is_active() && link_up && attached) {
            return Err("wait for the host to establish a session".to_owned());
        }
        if sample && !source_ready {
            return Err("make the vehicle source ready to send an observation".to_owned());
        }

        if attached && !self.endpoint.is_attached() {
            self.attach();
        } else if !attached && self.endpoint.is_attached() {
            self.detach(false);
        }

        let speed_changed = speed != self.speed;
        let rpm_changed = rpm != self.rpm;
        let door_changed = door != self.door;
        let lock_changed = locked != self.locked;
        let source_changed = source_ready != self.source_ready;

        self.speed = speed;
        self.rpm = rpm;
        self.door = door;
        self.locked = locked;
        self.paused = paused;
        self.fragment = fragment;
        self.link_up = link_up;

        if !link_up {
            self.session.reset();
            self.tx_buf.clear();
        }

        self.source_ready = source_ready;
        if source_changed {
            self.send_source_status();
        } else if source_ready {
            if door_changed {
                self.send_signal(&sim_basic::DOOR, self.door);
            }
            if lock_changed {
                self.send_signal(&sim_basic::LOCK, self.locked);
            }
            if rpm_changed {
                self.send_signal(&sim_basic::RPM, self.rpm);
            }
            if sample || speed_changed {
                self.send_signal(&sim_basic::SPEED, self.speed);
            }
        }

        if heartbeat {
            self.send_heartbeat();
        }

        if let Some(fault) = upd.fault.as_deref() {
            let mut pkt = [0u8; 64];
            let next_seq = self.session.sequence().wrapping_add(1);
            match fault {
                "crc" => {
                    if let Ok(n) =
                        encode_frame_with_crc_xor(KIND_HEARTBEAT, next_seq, &[], &mut pkt, false, 1)
                    {
                        self.queue_bytes(&pkt[..n]);
                    }
                }
                "gap" => {
                    let gap_seq = next_seq.wrapping_add(1);
                    if let Ok(n) =
                        encode_frame_with_crc_xor(KIND_HEARTBEAT, gap_seq, &[], &mut pkt, false, 0)
                    {
                        self.queue_bytes(&pkt[..n]);
                    }
                }
                "payload" => {
                    if let Ok(n) = encode_frame_with_crc_xor(
                        KIND_OBSERVATION,
                        next_seq,
                        &[2, 0, 2],
                        &mut pkt,
                        false,
                        0,
                    ) {
                        self.queue_bytes(&pkt[..n]);
                    }
                }
                "oversize" => {
                    self.queue_bytes(&[0x01; 4119]);
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn flush_tx(&mut self) {
        let Some(fd) = self.endpoint.fd() else {
            return;
        };
        if self.tx_buf.is_empty() {
            return;
        }
        let now = Instant::now();
        if self.fragment && now < self.next_frag_at {
            return;
        }
        let budget_limit = if self.fragment {
            32
        } else {
            self.refill_tx_budget(now);
            let avail = self.tx_budget.floor() as usize;
            if avail == 0 {
                return;
            }
            avail
        };
        let contiguous = self.tx_buf.make_contiguous();
        let limit = contiguous.len().min(budget_limit);
        let written = unsafe { libc::write(fd, contiguous.as_ptr().cast(), limit) };
        if written < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == ErrorKind::WouldBlock {
                return;
            }
            self.detach(self.opts.connect_socket.is_some());
            return;
        }
        let n = written as usize;
        if n > 0 {
            if !self.fragment {
                self.tx_budget = (self.tx_budget - n as f64).max(0.0);
            }
            self.trace.feed(Direction::Adapter, &contiguous[..n]);
            self.tx_buf.drain(..n);
            if self.fragment && !self.tx_buf.is_empty() {
                self.next_frag_at = Instant::now() + Duration::from_millis(5);
            }
        }
    }

    fn read_rx(&mut self) {
        let Some(fd) = self.endpoint.fd() else {
            return;
        };
        let mut buf = [0u8; 1024];
        loop {
            let count = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            if count < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == ErrorKind::WouldBlock {
                    return;
                }
                self.detach(self.opts.connect_socket.is_some());
                return;
            }
            if count == 0 {
                self.detach(self.opts.connect_socket.is_some());
                return;
            }
            let chunk = &buf[..count as usize];
            self.trace.feed(Direction::Host, chunk);
            if self.session.feed_rx(chunk) && self.link_up {
                self.start_session();
            }
        }
    }

    fn snapshot(&self) -> BenchInputSnapshot {
        BenchInputSnapshot {
            speed: self.speed.kmh_f64(),
            door: if self.door.is_open() {
                "open"
            } else {
                "closed"
            },
            rpm: self.rpm.rpm(),
            lock: if self.locked.is_locked() {
                "locked"
            } else {
                "unlocked"
            },
            paused: self.paused,
            source_ready: self.source_ready,
            link_up: self.link_up,
            active: self.session.is_active(),
            attached: self.endpoint.is_attached(),
            fragment: self.fragment,
        }
    }
}

fn run_sim_loop(
    opts: Options,
    device_symlink: PathBuf,
    shared: Arc<SharedState>,
    cmd_rx: Receiver<CommandRequest>,
    wake: Arc<WakeSignal>,
    stop: Arc<AtomicBool>,
) {
    let mut core = SimCore::new(opts, device_symlink);
    if !core.opts.start_detached {
        core.attach();
    }
    shared.update_from_engine(core.snapshot(), &core.trace);
    let mut next_tick = Instant::now() + Duration::from_millis(200);

    while !stop.load(Ordering::Relaxed) {
        while let Ok(req) = cmd_rx.try_recv() {
            let res = core.apply_update(req.update);
            let _ = req.reply.send(res);
        }

        let now = Instant::now();
        let can_flush = core.can_flush_now(now);
        let timeout_ms = if !core.tx_buf.is_empty() && !can_flush {
            if core.fragment {
                core.next_frag_at
                    .saturating_duration_since(now)
                    .as_millis()
                    .clamp(1, 20) as libc::c_int
            } else {
                1
            }
        } else {
            next_tick
                .saturating_duration_since(now)
                .as_millis()
                .clamp(1, 20) as libc::c_int
        };

        let wake_fd = wake.read_fd();
        if let Some(fd) = core.endpoint.fd() {
            let mut events = libc::POLLIN;
            if can_flush {
                events |= libc::POLLOUT;
            }
            let mut pfds = [
                libc::pollfd {
                    fd,
                    events,
                    revents: 0,
                },
                libc::pollfd {
                    fd: wake_fd,
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let _ =
                unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, timeout_ms) };
            if (pfds[1].revents & libc::POLLIN) != 0 {
                wake.drain();
            }
            if (pfds[0].revents & libc::POLLIN) != 0 {
                core.read_rx();
            }
            if (pfds[0].revents & libc::POLLOUT) != 0 {
                core.flush_tx();
            }
            if (pfds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0
                && !matches!(core.endpoint, Endpoint::None)
            {
                core.read_rx();
            }
        } else {
            let mut pfd = libc::pollfd {
                fd: wake_fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let _ = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
            if (pfd.revents & libc::POLLIN) != 0 {
                wake.drain();
            }
        }

        if Instant::now() >= next_tick {
            next_tick = Instant::now() + Duration::from_millis(200);
            if core.opts.connect_socket.is_some()
                && core.want_attached
                && !core.endpoint.is_attached()
            {
                core.attach();
            }
            if core.session.is_active() {
                if core.source_ready {
                    if !core.paused {
                        core.send_signal(&sim_basic::SPEED, core.speed);
                    }
                    core.send_signal(&sim_basic::RPM, core.rpm);
                } else if core.last_packet.elapsed() >= Duration::from_secs(1) {
                    core.send_heartbeat();
                }
            }
        }

        shared.update_from_engine(core.snapshot(), &core.trace);
    }
}

fn open_raw_pty(group: Option<u32>) -> Result<(OwnedFd, OwnedFd, PathBuf)> {
    let mut master_raw: libc::c_int = -1;
    let mut slave_raw: libc::c_int = -1;
    let rc = unsafe {
        libc::openpty(
            &mut master_raw,
            &mut slave_raw,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error()).context("openpty");
    }
    let master = unsafe { OwnedFd::from_raw_fd(master_raw) };
    let slave = unsafe { OwnedFd::from_raw_fd(slave_raw) };

    let mut termios = unsafe { std::mem::zeroed::<libc::termios>() };
    if unsafe { libc::tcgetattr(slave.as_raw_fd(), &mut termios) } != 0 {
        return Err(io::Error::last_os_error()).context("tcgetattr");
    }
    unsafe { libc::cfmakeraw(&mut termios) };
    if unsafe { libc::tcsetattr(slave.as_raw_fd(), libc::TCSANOW, &termios) } != 0 {
        return Err(io::Error::last_os_error()).context("tcsetattr");
    }

    let flags = unsafe { libc::fcntl(master.as_raw_fd(), libc::F_GETFL) };
    if flags < 0
        || unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
    {
        return Err(io::Error::last_os_error()).context("set non-blocking PTY master");
    }

    let slave_path = fs::read_link(format!("/proc/self/fd/{}", slave.as_raw_fd()))
        .context("resolve PTY slave path")?;
    let c_path = CString::new(slave_path.as_os_str().as_encoded_bytes())
        .map_err(|_| anyhow::anyhow!("invalid PTY path"))?;
    let mode: libc::mode_t = if group.is_some() { 0o660 } else { 0o666 };
    if unsafe { libc::chmod(c_path.as_ptr(), mode) } != 0 {
        return Err(io::Error::last_os_error()).context("chmod PTY slave");
    }
    if let Some(gid) = group {
        if unsafe { libc::chown(c_path.as_ptr(), libc::uid_t::MAX, gid as libc::gid_t) } != 0 {
            return Err(io::Error::last_os_error()).context("chown PTY slave");
        }
    }
    Ok((master, slave, slave_path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use protostar_types::HELLO;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;

    #[test]
    fn connect_socket_handshakes_and_updates_via_control_socket() {
        let dir = tempfile::tempdir().unwrap();
        let chardev = dir.path().join("protostar.sock");
        let sim_dir = dir.path().join("sim");

        let listener = UnixListener::bind(&chardev).unwrap();
        let opts = Options::parse_from([
            "--directory",
            sim_dir.to_str().unwrap(),
            "--connect-socket",
            chardev.to_str().unwrap(),
            "--speed",
            "12.5",
        ])
        .unwrap();

        let engine = BenchEngine::start(&opts).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        peer.write_all(HELLO).unwrap();

        let mut buf = [0u8; 1024];
        let mut received = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && received.len() < 120 {
            let n = peer.read(&mut buf).unwrap();
            assert!(n > 0);
            received.extend_from_slice(&buf[..n]);
        }
        assert!(received.len() >= 120 && received.contains(&0));

        // Send a command through BenchEngine and verify snapshot reflects it
        engine
            .send_command(CommandUpdate {
                speed: Some(42.5),
                rpm: Some(3200),
                ..Default::default()
            })
            .unwrap();
        thread::sleep(Duration::from_millis(60));
        let snap: serde_json::Value = serde_json::from_str(&engine.shared.snapshot_json()).unwrap();
        assert_eq!(snap["receiver"], "external");
        assert_eq!(snap["managed"], false);
        assert_eq!(snap["input"]["attached"], true);
        assert_eq!(snap["input"]["active"], true);
        assert_eq!(snap["input"]["speed"], 42.5);
        assert_eq!(snap["input"]["rpm"], 3200);
        assert!(!snap["packets"].as_array().unwrap().is_empty());
    }

    #[test]
    fn live_updates_wake_immediately_and_emit_packets() {
        let dir = tempfile::tempdir().unwrap();
        let chardev = dir.path().join("protostar.sock");
        let sim_dir = dir.path().join("sim");

        let listener = UnixListener::bind(&chardev).unwrap();
        let opts = Options::parse_from([
            "--directory",
            sim_dir.to_str().unwrap(),
            "--connect-socket",
            chardev.to_str().unwrap(),
        ])
        .unwrap();

        let engine = BenchEngine::start(&opts).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        peer.write_all(HELLO).unwrap();

        // Drain initial handshake + observations
        let mut buf = [0u8; 1024];
        let mut received = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            match peer.read(&mut buf) {
                Ok(n) if n > 0 => received.extend_from_slice(&buf[..n]),
                _ => break,
            }
            if received.iter().filter(|&&b| b == 0).count() >= 7 {
                break;
            }
        }
        assert!(received.iter().filter(|&&b| b == 0).count() >= 7);

        // Emit rapid 40 Hz updates (every 25ms) simulating gas/revs
        let start = Instant::now();
        for step in 1..=5 {
            engine
                .send_command(CommandUpdate {
                    speed: Some(f64::from(step) * 12.5),
                    rpm: Some(900 + step * 400),
                    ..Default::default()
                })
                .unwrap();
            thread::sleep(Duration::from_millis(25));
        }
        assert!(start.elapsed() < Duration::from_millis(500));

        let mut extra = Vec::new();
        let read_deadline = Instant::now() + Duration::from_millis(200);
        peer.set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        while Instant::now() < read_deadline {
            match peer.read(&mut buf) {
                Ok(n) if n > 0 => extra.extend_from_slice(&buf[..n]),
                _ => break,
            }
        }
        // 5 updates * 2 signals (speed + rpm) = 10 delimited packets
        assert!(extra.iter().filter(|&&b| b == 0).count() >= 10);
    }
}
