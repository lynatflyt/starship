use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use starship_common::{
    launch::WIDGET_CTL_SOCKET,
    widget_ctl::{
        send_with_fds, socketpair_seqpacket, socketpair_stream, CompositorCtlCmd,
        CompositorCtlEvent, WidgetDropCause,
    },
};
use starship_protocol::widget_ipc::{
    checked_control_length, decode_binary_chunk, decode_control, decode_tunnel_data,
    encode_binary_chunk, encode_board_frame, encode_control, encode_tunnel_data, BoardControlEvent,
    BoardControlRequest, BoardFrameKind, DataChannel, DataPacket, DataPacketHeader, DenyReason,
    DropReason, HostEvent, HostRequest, Sha256Digest, WidgetControlMsg, WidgetDataQueue,
    MAX_BUNDLE_BYTES, MAX_DATA_PACKET_BYTES,
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    ffi::CString,
    fs,
    io::{self, Seek, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{fs::PermissionsExt, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tokio::{
    io::{unix::AsyncFd, AsyncReadExt, AsyncWriteExt, Interest},
    net::{UnixListener, UnixStream},
};

use crate::identity;

const MAX_BUNDLE_CACHE_BYTES: u64 = 32 * 1024 * 1024;
const WIDGET_START_TIMEOUT: Duration = Duration::from_secs(10);
const WIDGET_LEASE_TIMEOUT: Duration = Duration::from_secs(4);
const GPU_SAMPLE_INTERVAL: Duration = Duration::from_millis(250);
const GPU_HIGH_UTIL_THRESHOLD: f64 = 0.75;
const GPU_HIGH_UTIL_WINDOW: Duration = Duration::from_secs(3);
const GPU_MAX_RESIDENT_BYTES: u64 = 128 * 1024 * 1024;
const UPLOAD_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DrmFdStats {
    pub client_id: Option<u64>,
    pub gpu_ns: u64,
    pub resident_bytes: u64,
}

/// Parse a single `/proc/<pid>/fdinfo/<fd>` file for DRM engine time & memory stats
/// (supports Panthor, Freedreno/MSM, VirtIO-GPU, AMDGPU, i915 fdinfo conventions).
pub fn parse_drm_fdinfo(content: &str) -> Option<DrmFdStats> {
    let mut is_drm = false;
    let mut stats = DrmFdStats::default();

    for line in content.lines() {
        let Some((raw_key, raw_val)) = line.split_once(':') else {
            continue;
        };
        let key = raw_key.trim();
        let val = raw_val.trim();
        if key == "drm-driver" {
            is_drm = true;
        } else if key == "drm-client-id" {
            stats.client_id = val.parse::<u64>().ok();
        } else if key.starts_with("drm-engine-") {
            if let Some(ns) = parse_ns_value(val) {
                stats.gpu_ns = stats.gpu_ns.saturating_add(ns);
            }
        } else if key == "drm-resident-memory" || key == "drm-resident-gtt" {
            if let Some(bytes) = parse_size_bytes(val) {
                stats.resident_bytes = stats.resident_bytes.max(bytes);
            }
        }
    }

    is_drm.then_some(stats)
}

fn parse_ns_value(val: &str) -> Option<u64> {
    let mut parts = val.split_whitespace();
    let num = parts.next()?.parse::<u64>().ok()?;
    let unit = parts.next().unwrap_or("ns");
    match unit {
        "ns" => Some(num),
        "us" => Some(num.saturating_mul(1_000)),
        "ms" => Some(num.saturating_mul(1_000_000)),
        "s" => Some(num.saturating_mul(1_000_000_000)),
        _ => None,
    }
}

fn parse_size_bytes(val: &str) -> Option<u64> {
    let mut parts = val.split_whitespace();
    let num = parts.next()?.parse::<u64>().ok()?;
    let mult = match parts.next().unwrap_or("B") {
        "B" | "bytes" => 1,
        "KiB" | "KB" | "kB" => 1024,
        "MiB" | "MB" => 1024 * 1024,
        "GiB" | "GB" => 1024 * 1024 * 1024,
        _ => 1,
    };
    Some(num.saturating_mul(mult))
}

fn read_process_drm_totals(pid: u32) -> (u64, u64) {
    let fdinfo_dir = format!("/proc/{pid}/fdinfo");
    let Ok(entries) = fs::read_dir(fdinfo_dir) else {
        return (0, 0);
    };
    let mut seen_clients = HashSet::new();
    let mut total_gpu_ns = 0u64;
    let mut total_resident = 0u64;

    for entry in entries.flatten() {
        let Ok(content) = fs::read_to_string(entry.path()) else {
            continue;
        };
        if let Some(stats) = parse_drm_fdinfo(&content) {
            if let Some(cid) = stats.client_id {
                if !seen_clients.insert(cid) {
                    continue;
                }
            }
            total_gpu_ns = total_gpu_ns.saturating_add(stats.gpu_ns);
            total_resident = total_resident.saturating_add(stats.resident_bytes);
        }
    }
    (total_gpu_ns, total_resident)
}

#[derive(Debug)]
pub struct GpuWatchdog {
    last_gpu_ns: Option<u64>,
    last_sample: Option<Instant>,
    high_since: Option<Instant>,
    max_resident_bytes: u64,
    util_threshold: f64,
    high_window: Duration,
}

impl Default for GpuWatchdog {
    fn default() -> Self {
        Self {
            last_gpu_ns: None,
            last_sample: None,
            high_since: None,
            max_resident_bytes: GPU_MAX_RESIDENT_BYTES,
            util_threshold: GPU_HIGH_UTIL_THRESHOLD,
            high_window: GPU_HIGH_UTIL_WINDOW,
        }
    }
}

impl GpuWatchdog {
    pub fn evaluate_sample(
        &mut self,
        gpu_ns: u64,
        resident_bytes: u64,
        now: Instant,
    ) -> Option<DropReason> {
        if resident_bytes > self.max_resident_bytes {
            return Some(DropReason::GpuBudgetExceeded);
        }
        if let (Some(prev_ns), Some(prev_at)) = (self.last_gpu_ns, self.last_sample) {
            let wall_ns = now.saturating_duration_since(prev_at).as_nanos() as f64;
            if wall_ns > 0.0 && gpu_ns >= prev_ns {
                let util = (gpu_ns - prev_ns) as f64 / wall_ns;
                if util >= self.util_threshold {
                    let since = *self.high_since.get_or_insert(now);
                    if now.duration_since(since) >= self.high_window {
                        return Some(DropReason::GpuBudgetExceeded);
                    }
                } else {
                    self.high_since = None;
                }
            }
        }
        self.last_gpu_ns = Some(gpu_ns);
        self.last_sample = Some(now);
        None
    }

    pub fn poll_pid(&mut self, pid: u32, now: Instant) -> Option<DropReason> {
        let (gpu_ns, resident_bytes) = read_process_drm_totals(pid);
        self.evaluate_sample(gpu_ns, resident_bytes, now)
    }
}

struct CachedBundle {
    sha256: Sha256Digest,
    size: u64,
    memfd: OwnedFd,
}

struct BundleCache {
    entries: HashMap<Sha256Digest, CachedBundle>,
    order: VecDeque<Sha256Digest>,
    total_bytes: u64,
    quarantined: HashSet<Sha256Digest>,
}

impl Default for BundleCache {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            total_bytes: 0,
            quarantined: HashSet::new(),
        }
    }
}

impl BundleCache {
    fn is_quarantined(&self, sha: &Sha256Digest) -> bool {
        self.quarantined.contains(sha)
    }

    fn quarantine(&mut self, sha: Sha256Digest) {
        self.quarantined.insert(sha);
        if let Some(removed) = self.entries.remove(&sha) {
            self.total_bytes = self.total_bytes.saturating_sub(removed.size);
        }
        self.order.retain(|item| item != &sha);
    }

    fn get(&self, sha: &Sha256Digest) -> Option<&OwnedFd> {
        self.entries.get(sha).map(|entry| &entry.memfd)
    }

    fn insert(&mut self, bundle: CachedBundle) {
        if self.entries.contains_key(&bundle.sha256) {
            return;
        }
        while self.total_bytes + bundle.size > MAX_BUNDLE_CACHE_BYTES {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.size);
            }
        }
        self.total_bytes += bundle.size;
        self.order.push_back(bundle.sha256);
        self.entries.insert(bundle.sha256, bundle);
    }
}

struct StagedUpload {
    session_id: u64,
    expected_sha256: Sha256Digest,
    expected_size: u64,
    file: fs::File,
    hasher: Sha256,
    received: u64,
}

impl StagedUpload {
    fn new(session_id: u64, expected_sha256: Sha256Digest, expected_size: u64) -> io::Result<Self> {
        let name = CString::new("starship-widget-bin").unwrap();
        let fd = unsafe {
            libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING)
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let file = unsafe { fs::File::from_raw_fd(fd) };
        Ok(Self {
            session_id,
            expected_sha256,
            expected_size,
            file,
            hasher: Sha256::new(),
            received: 0,
        })
    }

    fn write_chunk(&mut self, offset: u64, data: &[u8]) -> Result<(), String> {
        if offset != self.received {
            return Err("non-contiguous binary upload offset".to_owned());
        }
        let next = self.received.saturating_add(data.len() as u64);
        if next > self.expected_size || next > MAX_BUNDLE_BYTES {
            return Err("binary upload exceeded declared size".to_owned());
        }
        self.file
            .write_all(data)
            .map_err(|e| format!("write memfd failed: {e}"))?;
        self.hasher.update(data);
        self.received = next;
        Ok(())
    }

    fn finalize(mut self) -> Result<CachedBundle, String> {
        if self.received != self.expected_size {
            return Err(format!(
                "incomplete upload: got {} of {} bytes",
                self.received, self.expected_size
            ));
        }
        let digest: [u8; 32] = self.hasher.finalize().into();
        if digest != self.expected_sha256.0 {
            return Err("bundle sha256 mismatch".to_owned());
        }
        self.file
            .rewind()
            .map_err(|e| format!("rewind memfd failed: {e}"))?;
        let raw = self.file.as_raw_fd();
        let seals =
            libc::F_SEAL_SEAL | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE;
        if unsafe { libc::fcntl(raw, libc::F_ADD_SEALS, seals) } < 0 {
            return Err(format!("seal memfd failed: {}", io::Error::last_os_error()));
        }
        Ok(CachedBundle {
            sha256: self.expected_sha256,
            size: self.expected_size,
            memfd: OwnedFd::from(self.file),
        })
    }
}

fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn spawn_sandboxed_widget(
    memfd: &OwnedFd,
    guest_wl_fd: OwnedFd,
    guest_chan_fd: OwnedFd,
    isolate: bool,
    headless: bool,
) -> Result<Child> {
    let exec_path = format!("/proc/self/fd/{}", memfd.as_raw_fd());
    let mut command = Command::new(&exec_path);
    command
        .env_clear()
        .env("WAYLAND_SOCKET", "3")
        .env("STARSHIP_WIDGET_CHAN_FD", "4")
        .env("XDG_RUNTIME_DIR", "/nonexistent")
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());

    if headless {
        command
            .env("LIBGL_ALWAYS_SOFTWARE", "1")
            .env("QSG_RHI_BACKEND", "software");
    }

    if isolate {
        identity::launch(&mut command, identity::USERLAND, identity::USERLAND);
    }

    let wl_raw = guest_wl_fd.as_raw_fd();
    let chan_raw = guest_chan_fd.as_raw_fd();

    unsafe {
        command.pre_exec(move || {
            let mut a = wl_raw;
            let mut b = chan_raw;
            if a == 3 || a == 4 {
                a = libc::fcntl(a, libc::F_DUPFD_CLOEXEC, 5);
                if a < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            if b == 3 || b == 4 {
                b = libc::fcntl(b, libc::F_DUPFD_CLOEXEC, 5);
                if b < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            if libc::dup2(a, 3) < 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::dup2(b, 4) < 0 {
                return Err(io::Error::last_os_error());
            }
            if a > 4 {
                libc::close(a);
            }
            if b > 4 {
                libc::close(b);
            }

            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);

            let zero_core = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            let _ = libc::setrlimit(libc::RLIMIT_CORE, &zero_core);
            Ok(())
        });
    }

    let child = command.spawn().context("spawn sandboxed cluster widget")?;
    drop(guest_wl_fd);
    drop(guest_chan_fd);
    Ok(child)
}

async fn read_board_frame<R: AsyncReadExt + Unpin>(
    reader: &mut R,
) -> io::Result<Option<(BoardFrameKind, Vec<u8>)>> {
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err),
    }
    let total_len = u32::from_be_bytes(len_buf) as usize;
    if total_len == 0 || total_len > MAX_DATA_PACKET_BYTES + 64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid board frame length",
        ));
    }
    let mut payload = vec![0u8; total_len];
    reader.read_exact(&mut payload).await?;
    let kind = BoardFrameKind::from_u8(payload[0])
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unknown board frame kind"))?;
    Ok(Some((kind, payload[1..].to_vec())))
}

struct ActiveClusterWidget {
    session_id: u64,
    bundle_sha256: Sha256Digest,
    child: Child,
    started_at: Instant,
    last_lease_activity: Instant,
    guest_ready: bool,
    compositor_pid: Option<u32>,
    presented_sent: bool,
    chan_fd: AsyncFd<OwnedFd>,
    outbound_queue: WidgetDataQueue,
    gpu_watchdog: GpuWatchdog,
}

impl ActiveClusterWidget {
    fn kill_and_cleanup(&mut self, ctl_stream: &mut Option<std::os::unix::net::UnixStream>) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(ctl) = ctl_stream.as_ref() {
            let _ = send_with_fds(
                ctl.as_raw_fd(),
                &[CompositorCtlCmd::DetachWidget as u8],
                &[],
            );
        }
    }
}

async fn send_board_control<T: serde::Serialize>(
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    msg: &T,
) -> io::Result<()> {
    let encoded = encode_control(msg)?;
    let frame = encode_board_frame(BoardFrameKind::Control, &encoded[4..])?;
    writer.write_all(&frame).await
}

pub async fn run_cluster_widget_supervisor(
    display_runtime: PathBuf,
    board_socket_path: PathBuf,
    isolate: bool,
    headless: bool,
) -> Result<()> {
    match fs::remove_file(&board_socket_path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        res => res.context("remove stale widget board socket")?,
    }
    let listener = UnixListener::bind(&board_socket_path).context("bind widget board socket")?;
    if isolate {
        fs::set_permissions(&board_socket_path, fs::Permissions::from_mode(0o660))?;
    } else {
        fs::set_permissions(&board_socket_path, fs::Permissions::from_mode(0o600))?;
    }

    let ctl_path = display_runtime.join(WIDGET_CTL_SOCKET);
    let mut cache = BundleCache::default();

    loop {
        let (board_stream, _) = listener.accept().await?;
        if let Err(err) =
            handle_cluster_board_client(board_stream, &ctl_path, &mut cache, isolate, headless)
                .await
        {
            eprintln!("Cluster widget board session ended: {err:#}");
        }
    }
}

async fn connect_widget_ctl(ctl_path: &Path) -> Option<std::os::unix::net::UnixStream> {
    for _ in 0..20 {
        if let Ok(stream) = UnixStream::connect(ctl_path).await {
            if let Ok(std_s) = stream.into_std() {
                if std_s.set_nonblocking(true).is_ok() {
                    return Some(std_s);
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    None
}

async fn handle_cluster_board_client(
    board_stream: UnixStream,
    ctl_path: &Path,
    cache: &mut BundleCache,
    isolate: bool,
    headless: bool,
) -> Result<()> {
    let (mut board_rd, mut board_wr) = board_stream.into_split();
    let mut ctl_std = connect_widget_ctl(ctl_path).await;

    let mut staged: Option<StagedUpload> = None;
    let mut active: Option<ActiveClusterWidget> = None;
    let mut tick = tokio::time::interval(GPU_SAMPLE_INTERVAL);

    loop {
        if let Some(widget) = active.as_mut() {
            while !widget.outbound_queue.is_empty() {
                if let Ok(mut guard) = widget.chan_fd.writable().await {
                    if let Some(pkt) = widget.outbound_queue.pop_next() {
                        if let Ok(encoded) = pkt.encode() {
                            let rc = unsafe {
                                libc::send(
                                    widget.chan_fd.as_raw_fd(),
                                    encoded.as_ptr() as *const _,
                                    encoded.len(),
                                    libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
                                )
                            };
                            if rc < 0 {
                                let err = io::Error::last_os_error();
                                if err.kind() == io::ErrorKind::WouldBlock {
                                    widget.outbound_queue.push(pkt);
                                    guard.clear_ready();
                                    break;
                                }
                            }
                        }
                    }
                } else {
                    break;
                }
            }
        }

        tokio::select! {
            _ = tick.tick() => {
                if let Some(ctl) = ctl_std.as_mut() {
                    let mut ev_buf = [0u8; 5];
                    loop {
                        match io::Read::read(ctl, &mut ev_buf) {
                            Ok(5) => {
                                if let Ok(ev) = CompositorCtlEvent::decode(&ev_buf) {
                                    if let Some(widget) = active.as_mut() {
                                        match ev {
                                            CompositorCtlEvent::Presented(pid) => {
                                                widget.compositor_pid = Some(pid);
                                                if widget.guest_ready && !widget.presented_sent {
                                                    widget.presented_sent = true;
                                                    let _ = send_board_control(&mut board_wr, &BoardControlEvent::Presented { session_id: widget.session_id }).await;
                                                }
                                            }
                                            CompositorCtlEvent::Disconnected => {
                                                let sid = widget.session_id;
                                                widget.kill_and_cleanup(&mut ctl_std);
                                                active = None;
                                                let _ = send_board_control(&mut board_wr, &BoardControlEvent::NotPresented { session_id: sid, reason: DropReason::Crashed }).await;
                                                break;
                                            }
                                            CompositorCtlEvent::Dropped(WidgetDropCause::CommitFlood) => {
                                                let sid = widget.session_id;
                                                let sha = widget.bundle_sha256;
                                                widget.kill_and_cleanup(&mut ctl_std);
                                                active = None;
                                                cache.quarantine(sha);
                                                let _ = send_board_control(&mut board_wr, &BoardControlEvent::NotPresented { session_id: sid, reason: DropReason::GpuBudgetExceeded }).await;
                                                break;
                                            }
                                            CompositorCtlEvent::Dropped(WidgetDropCause::ProtocolViolation) => {
                                                let sid = widget.session_id;
                                                widget.kill_and_cleanup(&mut ctl_std);
                                                active = None;
                                                let _ = send_board_control(&mut board_wr, &BoardControlEvent::NotPresented { session_id: sid, reason: DropReason::Crashed }).await;
                                                break;
                                            }
                                        }
                                    }
                                }
                            }
                            Ok(_) => break,
                            Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                            Err(_) => {
                                ctl_std = None;
                                break;
                            }
                        }
                    }
                }

                if let Some(widget) = active.as_mut() {
                    let now = Instant::now();
                    let mut drop_reason = None;
                    if let Ok(Some(_status)) = widget.child.try_wait() {
                        drop_reason = Some(DropReason::Crashed);
                    } else if !widget.presented_sent && now.duration_since(widget.started_at) >= WIDGET_START_TIMEOUT {
                        drop_reason = Some(DropReason::NeverPresented);
                    } else if widget.presented_sent && now.duration_since(widget.last_lease_activity) >= WIDGET_LEASE_TIMEOUT {
                        drop_reason = Some(DropReason::LeaseExpired);
                    } else if let Some(reason) = widget.gpu_watchdog.poll_pid(widget.child.id(), now) {
                        cache.quarantine(widget.bundle_sha256);
                        drop_reason = Some(reason);
                    }

                    if let Some(reason) = drop_reason {
                        let sid = widget.session_id;
                        widget.kill_and_cleanup(&mut ctl_std);
                        active = None;
                        let _ = send_board_control(&mut board_wr, &BoardControlEvent::NotPresented { session_id: sid, reason }).await;
                    }
                }
            }
            guest_readable = async {
                match active.as_ref() {
                    Some(widget) => widget.chan_fd.readable().await,
                    None => std::future::pending().await,
                }
            } => {
                enum GuestRecv {
                    Packet(DataPacket),
                    Closed,
                    WouldBlock,
                    Ignore,
                }
                let outcome = match guest_readable {
                    Ok(mut guard) => {
                        let raw = guard.get_inner().as_raw_fd();
                        let mut buf = vec![0u8; DataPacketHeader::SIZE + MAX_DATA_PACKET_BYTES];
                        let rc = unsafe {
                            libc::recv(raw, buf.as_mut_ptr() as *mut _, buf.len(), libc::MSG_DONTWAIT)
                        };
                        if rc > 0 {
                            match DataPacket::decode(&buf[..rc as usize]) {
                                Ok(pkt) => GuestRecv::Packet(pkt),
                                Err(_) => GuestRecv::Ignore,
                            }
                        } else if rc == 0 {
                            GuestRecv::Closed
                        } else if io::Error::last_os_error().kind() == io::ErrorKind::WouldBlock {
                            guard.clear_ready();
                            GuestRecv::WouldBlock
                        } else {
                            GuestRecv::Closed
                        }
                    }
                    Err(_) => GuestRecv::Closed,
                };
                match outcome {
                    GuestRecv::Packet(pkt) => {
                        if let Some(widget) = active.as_mut() {
                            if pkt.channel == DataChannel::Control {
                                if let Ok(msg) = serde_json::from_slice::<WidgetControlMsg>(&pkt.payload) {
                                    if matches!(msg, WidgetControlMsg::Ready) {
                                        widget.guest_ready = true;
                                        if widget.compositor_pid.is_some() && !widget.presented_sent {
                                            widget.presented_sent = true;
                                            let _ = send_board_control(&mut board_wr, &BoardControlEvent::Presented { session_id: widget.session_id }).await;
                                        }
                                    }
                                }
                            }
                            if let Ok(tunnel_payload) = encode_tunnel_data(widget.session_id, &pkt) {
                                if let Ok(frame) = encode_board_frame(BoardFrameKind::TunnelData, &tunnel_payload) {
                                    let _ = board_wr.write_all(&frame).await;
                                }
                            }
                        }
                    }
                    GuestRecv::Closed => {
                        if let Some(mut widget) = active.take() {
                            let sid = widget.session_id;
                            widget.kill_and_cleanup(&mut ctl_std);
                            let _ = send_board_control(&mut board_wr, &BoardControlEvent::NotPresented { session_id: sid, reason: DropReason::Crashed }).await;
                        }
                    }
                    GuestRecv::WouldBlock | GuestRecv::Ignore => {}
                }
            }
            frame = read_board_frame(&mut board_rd) => {
                let Some((kind, payload)) = frame? else {
                    if let Some(mut widget) = active.take() {
                        widget.kill_and_cleanup(&mut ctl_std);
                    }
                    return Ok(());
                };
                match kind {
                    BoardFrameKind::Control => {
                        let req: BoardControlRequest = decode_control(&payload)?;
                        match req {
                            BoardControlRequest::OpenWidget {
                                session_id,
                                widget_id: _,
                                bundle_sha256,
                                bundle_size,
                                arch: _,
                            } => {
                                if active.is_some() || staged.is_some() {
                                    send_board_control(&mut board_wr, &BoardControlEvent::Denied { session_id, reason: DenyReason::AlreadyActive }).await?;
                                    continue;
                                }
                                if bundle_size == 0 || bundle_size > MAX_BUNDLE_BYTES {
                                    send_board_control(&mut board_wr, &BoardControlEvent::Denied { session_id, reason: DenyReason::InvalidBundle }).await?;
                                    continue;
                                }
                                if cache.is_quarantined(&bundle_sha256) {
                                    send_board_control(&mut board_wr, &BoardControlEvent::Denied { session_id, reason: DenyReason::QuarantineBlocked }).await?;
                                    continue;
                                }
                                if let Some(memfd) = cache.get(&bundle_sha256) {
                                    send_board_control(&mut board_wr, &BoardControlEvent::Approved { session_id, upload_needed: false }).await?;
                                    if ctl_std.is_none() {
                                        ctl_std = connect_widget_ctl(ctl_path).await;
                                    }
                                    match launch_widget_session(session_id, bundle_sha256, memfd, &mut ctl_std, isolate, headless) {
                                        Ok(w) => active = Some(w),
                                        Err(_) => {
                                            send_board_control(&mut board_wr, &BoardControlEvent::NotPresented { session_id, reason: DropReason::SystemClosed }).await?;
                                        }
                                    }
                                } else {
                                    match StagedUpload::new(session_id, bundle_sha256, bundle_size) {
                                        Ok(up) => {
                                            staged = Some(up);
                                            send_board_control(&mut board_wr, &BoardControlEvent::Approved { session_id, upload_needed: true }).await?;
                                        }
                                        Err(err) => {
                                            send_board_control(&mut board_wr, &BoardControlEvent::UploadFailed { session_id, reason: err.to_string() }).await?;
                                        }
                                    }
                                }
                            }
                            BoardControlRequest::CloseWidget { session_id } => {
                                if staged.as_ref().is_some_and(|s| s.session_id == session_id) {
                                    staged = None;
                                }
                                if let Some(mut widget) = active.take() {
                                    if widget.session_id == session_id {
                                        widget.kill_and_cleanup(&mut ctl_std);
                                        send_board_control(&mut board_wr, &BoardControlEvent::NotPresented { session_id, reason: DropReason::SystemClosed }).await?;
                                    } else {
                                        active = Some(widget);
                                    }
                                }
                            }
                        }
                    }
                    BoardFrameKind::BinaryChunk => {
                        let (session_id, offset, eof, data) = decode_binary_chunk(&payload)?;
                        if let Some(mut up) = staged.take() {
                            if up.session_id != session_id {
                                staged = Some(up);
                                continue;
                            }
                            if let Err(reason) = up.write_chunk(offset, data) {
                                send_board_control(&mut board_wr, &BoardControlEvent::UploadFailed { session_id, reason }).await?;
                                continue;
                            }
                            if eof {
                                match up.finalize() {
                                    Ok(bundle) => {
                                        let sha = bundle.sha256;
                                        cache.insert(bundle);
                                        send_board_control(&mut board_wr, &BoardControlEvent::UploadComplete { session_id }).await?;
                                        if ctl_std.is_none() {
                                            ctl_std = connect_widget_ctl(ctl_path).await;
                                        }
                                        if let Some(memfd) = cache.get(&sha) {
                                            match launch_widget_session(session_id, sha, memfd, &mut ctl_std, isolate, headless) {
                                                Ok(w) => active = Some(w),
                                                Err(_) => {
                                                    send_board_control(&mut board_wr, &BoardControlEvent::NotPresented { session_id, reason: DropReason::SystemClosed }).await?;
                                                }
                                            }
                                        }
                                    }
                                    Err(reason) => {
                                        send_board_control(&mut board_wr, &BoardControlEvent::UploadFailed { session_id, reason }).await?;
                                    }
                                }
                            } else {
                                staged = Some(up);
                            }
                        }
                    }
                    BoardFrameKind::TunnelData => {
                        let (session_id, pkt) = decode_tunnel_data(&payload)?;
                        if let Some(widget) = active.as_mut() {
                            if widget.session_id == session_id {
                                if matches!(pkt.channel, DataChannel::NavData | DataChannel::Control) {
                                    widget.last_lease_activity = Instant::now();
                                }
                                widget.outbound_queue.push(pkt);
                            }
                        }
                    }
                }
            }
        }
    }
}

fn launch_widget_session(
    session_id: u64,
    bundle_sha256: Sha256Digest,
    memfd: &OwnedFd,
    ctl_std: &mut Option<std::os::unix::net::UnixStream>,
    isolate: bool,
    headless: bool,
) -> Result<ActiveClusterWidget> {
    let Some(ctl) = ctl_std.as_ref() else {
        anyhow::bail!("compositor widget-ctl socket unavailable");
    };
    let (comp_wl_fd, guest_wl_fd) = socketpair_stream()?;
    let (broker_chan_fd, guest_chan_fd) = socketpair_seqpacket()?;
    set_nonblocking(broker_chan_fd.as_raw_fd())?;

    send_with_fds(
        ctl.as_raw_fd(),
        &[CompositorCtlCmd::AttachWidget as u8],
        &[comp_wl_fd.as_raw_fd()],
    )?;
    drop(comp_wl_fd);

    let child = spawn_sandboxed_widget(memfd, guest_wl_fd, guest_chan_fd, isolate, headless)?;
    let now = Instant::now();
    Ok(ActiveClusterWidget {
        session_id,
        bundle_sha256,
        child,
        started_at: now,
        last_lease_activity: now,
        guest_ready: false,
        compositor_pid: None,
        presented_sent: false,
        chan_fd: AsyncFd::with_interest(broker_chan_fd, Interest::READABLE | Interest::WRITABLE)?,
        outbound_queue: WidgetDataQueue::default(),
        gpu_watchdog: GpuWatchdog::default(),
    })
}

/// Infotainment-side Userland Widget Host (`widget-host.sock` <-> `widget-board.sock`).
pub async fn run_infotainment_widget_host(
    host_socket_path: PathBuf,
    board_socket_path: Option<PathBuf>,
    isolate: bool,
) -> Result<()> {
    match fs::remove_file(&host_socket_path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        res => res.context("remove stale widget-host socket")?,
    }
    let listener = UnixListener::bind(&host_socket_path).context("bind widget-host socket")?;
    if isolate {
        identity::restrict_socket(&host_socket_path, Some(identity::INFOTAINMENT_UI))?;
    } else {
        fs::set_permissions(&host_socket_path, fs::Permissions::from_mode(0o600))?;
    }

    let mut next_session_id = 1u64;
    loop {
        let (app_stream, _) = listener.accept().await?;
        let sid = next_session_id;
        next_session_id += 1;
        let board_path = board_socket_path.clone();
        tokio::spawn(async move {
            if let Err(err) = handle_infotainment_app(app_stream, board_path, sid).await {
                eprintln!("Infotainment widget session {sid} ended: {err:#}");
            }
        });
    }
}

async fn write_host_event(stream: &UnixStream, event: &HostEvent, fds: &[RawFd]) -> io::Result<()> {
    let encoded = encode_control(event)?;
    loop {
        stream.writable().await?;
        match stream.try_io(Interest::WRITABLE, || {
            send_with_fds(stream.as_raw_fd(), &encoded, fds)
        }) {
            Ok(_) => return Ok(()),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
            Err(err) => return Err(err),
        }
    }
}

async fn read_host_request(stream: &UnixStream) -> io::Result<Option<HostRequest>> {
    let mut len_buf = [0u8; 4];
    let mut read_pos = 0usize;
    while read_pos < 4 {
        stream.readable().await?;
        match stream.try_read(&mut len_buf[read_pos..]) {
            Ok(0) if read_pos == 0 => return Ok(None),
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated host request header",
                ))
            }
            Ok(n) => read_pos += n,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
            Err(err) => return Err(err),
        }
    }
    let len = checked_control_length(u32::from_be_bytes(len_buf))?;
    let mut payload = vec![0u8; len];
    let mut pos = 0usize;
    while pos < len {
        stream.readable().await?;
        match stream.try_read(&mut payload[pos..]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated host request body",
                ))
            }
            Ok(n) => pos += n,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
            Err(err) => return Err(err),
        }
    }
    decode_control(&payload).map(Some)
}

async fn handle_infotainment_app(
    app_stream: UnixStream,
    board_path: Option<PathBuf>,
    session_id: u64,
) -> Result<()> {
    let Some(req) = read_host_request(&app_stream).await? else {
        return Ok(());
    };
    let HostRequest::OpenSession {
        widget_id,
        bundle_sha256,
        bundle_size,
        arch,
    } = req
    else {
        write_host_event(
            &app_stream,
            &HostEvent::Denied {
                reason: DenyReason::InvalidBundle,
            },
            &[],
        )
        .await?;
        return Ok(());
    };

    let Some(board_path) = board_path else {
        write_host_event(
            &app_stream,
            &HostEvent::Denied {
                reason: DenyReason::ClusterUnavailable,
            },
            &[],
        )
        .await?;
        return Ok(());
    };

    let Ok(board_stream) = UnixStream::connect(&board_path).await else {
        write_host_event(
            &app_stream,
            &HostEvent::Denied {
                reason: DenyReason::ClusterUnavailable,
            },
            &[],
        )
        .await?;
        return Ok(());
    };
    let (mut board_rd, mut board_wr) = board_stream.into_split();

    send_board_control(
        &mut board_wr,
        &BoardControlRequest::OpenWidget {
            session_id,
            widget_id,
            bundle_sha256,
            bundle_size,
            arch,
        },
    )
    .await?;

    let Some((kind, payload)) = read_board_frame(&mut board_rd).await? else {
        write_host_event(
            &app_stream,
            &HostEvent::Denied {
                reason: DenyReason::ClusterUnavailable,
            },
            &[],
        )
        .await?;
        return Ok(());
    };
    if kind != BoardFrameKind::Control {
        anyhow::bail!("expected control reply to OpenWidget");
    }
    let reply: BoardControlEvent = decode_control(&payload)?;
    let upload_needed = match reply {
        BoardControlEvent::Approved { upload_needed, .. } => upload_needed,
        BoardControlEvent::Denied { reason, .. } => {
            write_host_event(&app_stream, &HostEvent::Denied { reason }, &[]).await?;
            return Ok(());
        }
        BoardControlEvent::UploadFailed { reason, .. } => {
            write_host_event(
                &app_stream,
                &HostEvent::UploadFailed { session_id, reason },
                &[],
            )
            .await?;
            return Ok(());
        }
        _ => {
            write_host_event(
                &app_stream,
                &HostEvent::Denied {
                    reason: DenyReason::ClusterUnavailable,
                },
                &[],
            )
            .await?;
            return Ok(());
        }
    };

    let (host_data_fd, app_data_fd) = socketpair_seqpacket()?;
    set_nonblocking(host_data_fd.as_raw_fd())?;
    let mut host_data_async = Some(AsyncFd::with_interest(
        host_data_fd,
        Interest::READABLE | Interest::WRITABLE,
    )?);

    let mut host_upload_async = if upload_needed {
        let (host_up_fd, app_up_fd) = socketpair_stream()?;
        set_nonblocking(host_up_fd.as_raw_fd())?;
        write_host_event(
            &app_stream,
            &HostEvent::Approved {
                session_id,
                upload_needed: true,
            },
            &[app_data_fd.as_raw_fd(), app_up_fd.as_raw_fd()],
        )
        .await?;
        drop(app_data_fd);
        drop(app_up_fd);
        Some(AsyncFd::with_interest(host_up_fd, Interest::READABLE)?)
    } else {
        write_host_event(
            &app_stream,
            &HostEvent::Approved {
                session_id,
                upload_needed: false,
            },
            &[app_data_fd.as_raw_fd()],
        )
        .await?;
        drop(app_data_fd);
        None
    };

    let mut outbound_queue = WidgetDataQueue::default();
    let mut upload_offset = 0u64;

    loop {
        while !outbound_queue.is_empty() {
            if let Some(pkt) = outbound_queue.pop_next() {
                if let Ok(tunnel_payload) = encode_tunnel_data(session_id, &pkt) {
                    if let Ok(frame) =
                        encode_board_frame(BoardFrameKind::TunnelData, &tunnel_payload)
                    {
                        board_wr.write_all(&frame).await?;
                    }
                }
            }
        }

        tokio::select! {
            up_res = async {
                match host_upload_async.as_ref() {
                    Some(fd) => fd.readable().await,
                    None => std::future::pending().await,
                }
            } => {
                if let Ok(mut guard) = up_res {
                    let raw = guard.get_inner().as_raw_fd();
                    let mut buf = vec![0u8; UPLOAD_CHUNK_BYTES];
                    let n = unsafe { libc::read(raw, buf.as_mut_ptr() as *mut _, buf.len()) };
                    if n > 0 {
                        let len = n as usize;
                        let chunk = encode_binary_chunk(session_id, upload_offset, false, &buf[..len]);
                        upload_offset += len as u64;
                        let frame = encode_board_frame(BoardFrameKind::BinaryChunk, &chunk)?;
                        board_wr.write_all(&frame).await?;
                    } else if n == 0 {
                        let chunk = encode_binary_chunk(session_id, upload_offset, true, &[]);
                        let frame = encode_board_frame(BoardFrameKind::BinaryChunk, &chunk)?;
                        board_wr.write_all(&frame).await?;
                        host_upload_async = None;
                    } else {
                        let err = io::Error::last_os_error();
                        if err.kind() == io::ErrorKind::WouldBlock {
                            guard.clear_ready();
                        } else {
                            host_upload_async = None;
                        }
                    }
                }
            }
            data_res = async {
                match host_data_async.as_ref() {
                    Some(fd) => fd.readable().await,
                    None => std::future::pending().await,
                }
            } => {
                if let Ok(mut guard) = data_res {
                    let raw = guard.get_inner().as_raw_fd();
                    let mut buf = vec![0u8; DataPacketHeader::SIZE + MAX_DATA_PACKET_BYTES];
                    let n = unsafe { libc::recv(raw, buf.as_mut_ptr() as *mut _, buf.len(), libc::MSG_DONTWAIT) };
                    if n > 0 {
                        if let Ok(pkt) = DataPacket::decode(&buf[..n as usize]) {
                            outbound_queue.push(pkt);
                        }
                    } else if n == 0 {
                        let _ = send_board_control(&mut board_wr, &BoardControlRequest::CloseWidget { session_id }).await;
                        return Ok(());
                    } else {
                        let err = io::Error::last_os_error();
                        if err.kind() == io::ErrorKind::WouldBlock {
                            guard.clear_ready();
                        }
                    }
                }
            }
            req_res = read_host_request(&app_stream) => {
                match req_res? {
                    None | Some(HostRequest::CloseSession { .. }) => {
                        let _ = send_board_control(&mut board_wr, &BoardControlRequest::CloseWidget { session_id }).await;
                        return Ok(());
                    }
                    Some(HostRequest::OpenSession { .. }) => {}
                }
            }
            board_res = read_board_frame(&mut board_rd) => {
                let Some((kind, payload)) = board_res? else {
                    drop(host_data_async.take());
                    let _ = write_host_event(&app_stream, &HostEvent::NotPresented { session_id, reason: DropReason::SystemClosed }, &[]).await;
                    return Ok(());
                };
                match kind {
                    BoardFrameKind::Control => {
                        let ev: BoardControlEvent = decode_control(&payload)?;
                        match ev {
                            BoardControlEvent::UploadComplete { session_id } => {
                                write_host_event(&app_stream, &HostEvent::UploadComplete { session_id }, &[]).await?;
                            }
                            BoardControlEvent::UploadFailed { session_id, reason } => {
                                drop(host_data_async.take());
                                write_host_event(&app_stream, &HostEvent::UploadFailed { session_id, reason }, &[]).await?;
                                return Ok(());
                            }
                            BoardControlEvent::Presented { session_id } => {
                                write_host_event(&app_stream, &HostEvent::Presented { session_id }, &[]).await?;
                            }
                            BoardControlEvent::NotPresented { session_id, reason } => {
                                // Close our end of data_fd immediately so the app sees socket closure.
                                drop(host_data_async.take());
                                write_host_event(&app_stream, &HostEvent::NotPresented { session_id, reason }, &[]).await?;
                                return Ok(());
                            }
                            _ => {}
                        }
                    }
                    BoardFrameKind::TunnelData => {
                        let (_sid, pkt) = decode_tunnel_data(&payload)?;
                        if let Some(fd) = host_data_async.as_ref() {
                            if let Ok(encoded) = pkt.encode() {
                                let _ = unsafe {
                                    libc::send(
                                        fd.as_raw_fd(),
                                        encoded.as_ptr() as *const _,
                                        encoded.len(),
                                        libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
                                    )
                                };
                            }
                        }
                    }
                    BoardFrameKind::BinaryChunk => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn parses_panthor_and_msm_drm_fdinfo() {
        let panthor = "\
pos:\t0
flags:\t02000002
drm-driver:\tpanthor
drm-client-id:\t17
drm-engine-panthor:\t450000000 ns
drm-resident-memory:\t24576 KiB
";
        let stats = parse_drm_fdinfo(panthor).unwrap();
        assert_eq!(stats.client_id, Some(17));
        assert_eq!(stats.gpu_ns, 450_000_000);
        assert_eq!(stats.resident_bytes, 24576 * 1024);

        let non_drm = "pos:\t0\nflags:\t02000000\n";
        assert!(parse_drm_fdinfo(non_drm).is_none());
    }

    #[test]
    fn gpu_watchdog_triggers_after_three_seconds_of_high_utilization() {
        let mut watchdog = GpuWatchdog::default();
        let t0 = Instant::now();
        assert_eq!(watchdog.evaluate_sample(0, 1024, t0), None);

        // 80% utilization for 2.5s should not trigger yet
        for step in 1..=10 {
            let t = t0 + Duration::from_millis(step * 250);
            let gpu_ns = step as u64 * 200_000_000;
            assert_eq!(watchdog.evaluate_sample(gpu_ns, 1024, t), None);
        }

        // Continuing at 80% past 3.0s should trigger GpuBudgetExceeded
        let t_3_25 = t0 + Duration::from_millis(3250);
        assert_eq!(
            watchdog.evaluate_sample(13 * 200_000_000, 1024, t_3_25),
            Some(DropReason::GpuBudgetExceeded)
        );
    }

    #[test]
    fn bundle_cache_quarantines_and_evicts_bad_hashes() {
        let mut cache = BundleCache::default();
        let sha = Sha256Digest([0x11; 32]);
        let upload = StagedUpload::new(1, sha, 4).unwrap();
        let mut up = upload;
        up.write_chunk(0, b"test").unwrap();
        // Mismatched hash must fail
        assert!(up.finalize().is_err());

        let data = b"valid_elf_bytes";
        let real_sha = Sha256Digest(Sha256::digest(data).into());
        let mut up2 = StagedUpload::new(2, real_sha, data.len() as u64).unwrap();
        up2.write_chunk(0, data).unwrap();
        let bundle = up2.finalize().unwrap();
        cache.insert(bundle);
        assert!(cache.get(&real_sha).is_some());

        cache.quarantine(real_sha);
        assert!(cache.is_quarantined(&real_sha));
        assert!(cache.get(&real_sha).is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn end_to_end_widget_session_uploads_runs_and_caches() {
        use starship_common::widget_ctl::recv_with_fds;
        use starship_protocol::widget_ipc::{
            DATA_FLAG_LATEST_WINS, WIDGET_BOARD_SOCKET,
        };

        let tmp = tempfile::tempdir().unwrap();
        let src_path = tmp.path().join("mock_widget.c");
        let bin_path = tmp.path().join("mock_widget");
        fs::write(
            &src_path,
            r#"#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/socket.h>
#include <arpa/inet.h>

static void send_pkt(int fd, unsigned char ch, const char *s) {
    unsigned char buf[512];
    uint32_t n = (uint32_t)strlen(s);
    uint32_t be = htonl(n);
    buf[0] = ch; buf[1] = 0; buf[2] = 0; buf[3] = 0;
    memcpy(buf + 4, &be, 4);
    memcpy(buf + 8, s, n);
    send(fd, buf, 8 + n, 0);
}

int main(void) {
    if (!getenv("WAYLAND_SOCKET") || strcmp(getenv("WAYLAND_SOCKET"), "3") != 0) return 2;
    if (!getenv("STARSHIP_WIDGET_CHAN_FD") || strcmp(getenv("STARSHIP_WIDGET_CHAN_FD"), "4") != 0) return 3;
    if (getenv("STARSHIP_PROTOSTAR_DEVICE") != NULL) return 4;

    send_pkt(4, 1, "{\"kind\":\"loaded\",\"abi_version\":1}");
    unsigned char buf[1024];
    int got_asset = 0, got_nav = 0;
    while (!got_asset || !got_nav) {
        ssize_t n = recv(4, buf, sizeof(buf), 0);
        if (n <= 8) return 5;
        if (buf[0] == 2) got_asset = 1;
        if (buf[0] == 3) got_nav = 1;
    }
    send_pkt(4, 1, "{\"kind\":\"ready\"}");
    while (recv(4, buf, sizeof(buf), 0) > 0) {}
    return 0;
}
"#,
        )
        .unwrap();

        let cc = Command::new("cc")
            .args([src_path.to_str().unwrap(), "-O2", "-o", bin_path.to_str().unwrap()])
            .status()
            .unwrap();
        assert!(cc.success(), "cc must compile mock_widget");

        let elf_bytes = fs::read(&bin_path).unwrap();
        let elf_sha = Sha256Digest(Sha256::digest(&elf_bytes).into());

        let display_dir = tmp.path().join("display");
        fs::create_dir(&display_dir).unwrap();
        let ctl_sock_path = display_dir.join(WIDGET_CTL_SOCKET);
        let ctl_listener = std::os::unix::net::UnixListener::bind(&ctl_sock_path).unwrap();
        ctl_listener.set_nonblocking(true).unwrap();

        // Mock compositor thread that accepts widget-ctl.sock, reads AttachWidget, and sends Presented
        let (comp_stop_tx, mut comp_stop_rx) = tokio::sync::oneshot::channel::<()>();
        let comp_task = tokio::spawn(async move {
            let mut stream: Option<std::os::unix::net::UnixStream> = None;
            let mut held_wl_fd = None;
            loop {
                if comp_stop_rx.try_recv().is_ok() {
                    break;
                }
                if stream.is_none() {
                    if let Ok((s, _)) = ctl_listener.accept() {
                        s.set_nonblocking(true).unwrap();
                        stream = Some(s);
                    }
                }
                if let Some(s) = stream.as_mut() {
                    let mut buf = [0u8; 8];
                    match recv_with_fds(s.as_raw_fd(), &mut buf) {
                        Ok((0, _)) => { stream = None; }
                        Ok((n, mut fds)) => {
                            for &op in &buf[..n] {
                                if op == CompositorCtlCmd::AttachWidget as u8 {
                                    held_wl_fd = fds.pop();
                                    let ev = CompositorCtlEvent::Presented(9999).encode();
                                    let _ = s.write_all(&ev);
                                } else if op == CompositorCtlCmd::DetachWidget as u8 {
                                    held_wl_fd = None;
                                }
                            }
                        }
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
                        Err(_) => { stream = None; }
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            drop(held_wl_fd);
        });

        let board_sock = tmp.path().join(WIDGET_BOARD_SOCKET);
        let host_sock = tmp.path().join("widget-host.sock");

        let sup_task = tokio::spawn(run_cluster_widget_supervisor(
            display_dir,
            board_sock.clone(),
            false,
            false,
        ));
        let host_task = tokio::spawn(run_infotainment_widget_host(
            host_sock.clone(),
            Some(board_sock),
            false,
        ));

        for _ in 0..50 {
            if host_sock.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // Session 1: cache miss -> upload -> Loaded -> Asset + NavData -> Ready -> Presented
        {
            let app = std::os::unix::net::UnixStream::connect(&host_sock).unwrap();
            let req = encode_control(&HostRequest::OpenSession {
                widget_id: "com.maps.test".into(),
                bundle_sha256: elf_sha,
                bundle_size: elf_bytes.len() as u64,
                arch: "x86_64".into(),
            })
            .unwrap();
            (&app).write_all(&req).unwrap();

            fn recv_host_ev(mut s: &std::os::unix::net::UnixStream) -> (HostEvent, Vec<OwnedFd>) {
                let mut hdr = [0u8; 4];
                let (n, fds) = recv_with_fds(s.as_raw_fd(), &mut hdr).unwrap();
                assert_eq!(n, 4);
                let len = u32::from_be_bytes(hdr) as usize;
                let mut body = vec![0u8; len];
                (s).read_exact(&mut body).unwrap();
                (decode_control(&body).unwrap(), fds)
            }

            let (ev1, mut fds1) = recv_host_ev(&app);
            assert_eq!(
                ev1,
                HostEvent::Approved {
                    session_id: 1,
                    upload_needed: true
                }
            );
            assert_eq!(fds1.len(), 2);
            let upload_fd = fds1.pop().unwrap();
            let data_fd = fds1.pop().unwrap();

            let mut up_file = fs::File::from(upload_fd);
            up_file.write_all(&elf_bytes).unwrap();
            drop(up_file);

            let (ev2, _) = recv_host_ev(&app);
            assert_eq!(ev2, HostEvent::UploadComplete { session_id: 1 });

            // Wait for Loaded from guest on data_fd
            let mut pkt_buf = [0u8; 4096];
            let n = unsafe { libc::recv(data_fd.as_raw_fd(), pkt_buf.as_mut_ptr() as *mut _, pkt_buf.len(), 0) };
            assert!(n > 8);
            let loaded_pkt = DataPacket::decode(&pkt_buf[..n as usize]).unwrap();
            assert_eq!(loaded_pkt.channel, DataChannel::Control);
            let ctrl: WidgetControlMsg = serde_json::from_slice(&loaded_pkt.payload).unwrap();
            assert_eq!(ctrl, WidgetControlMsg::Loaded { abi_version: 1 });

            // Send Asset and NavData packets
            let asset_wire = DataPacket {
                channel: DataChannel::Asset,
                flags: 0,
                payload: b"city_mesh".to_vec(),
            }
            .encode()
            .unwrap();
            let nav_wire = DataPacket {
                channel: DataChannel::NavData,
                flags: DATA_FLAG_LATEST_WINS,
                payload: b"turn_left".to_vec(),
            }
            .encode()
            .unwrap();
            unsafe {
                libc::send(data_fd.as_raw_fd(), asset_wire.as_ptr() as *const _, asset_wire.len(), 0);
                libc::send(data_fd.as_raw_fd(), nav_wire.as_ptr() as *const _, nav_wire.len(), 0);
            }

            // Receive Ready relayed from guest, and Presented from system
            let n = unsafe { libc::recv(data_fd.as_raw_fd(), pkt_buf.as_mut_ptr() as *mut _, pkt_buf.len(), 0) };
            assert!(n > 8);
            let ready_pkt = DataPacket::decode(&pkt_buf[..n as usize]).unwrap();
            assert_eq!(
                serde_json::from_slice::<WidgetControlMsg>(&ready_pkt.payload).unwrap(),
                WidgetControlMsg::Ready
            );

            let (ev3, _) = recv_host_ev(&app);
            assert_eq!(ev3, HostEvent::Presented { session_id: 1 });

            let close_req = encode_control(&HostRequest::CloseSession { session_id: 1 }).unwrap();
            (&app).write_all(&close_req).unwrap();
        }

        tokio::time::sleep(Duration::from_millis(50)).await;

        // Session 2: same sha256 -> cache hit (upload_needed: false)!
        {
            let app = std::os::unix::net::UnixStream::connect(&host_sock).unwrap();
            let req = encode_control(&HostRequest::OpenSession {
                widget_id: "com.maps.test".into(),
                bundle_sha256: elf_sha,
                bundle_size: elf_bytes.len() as u64,
                arch: "x86_64".into(),
            })
            .unwrap();
            (&app).write_all(&req).unwrap();

            let mut hdr = [0u8; 4];
            let (n, fds) = recv_with_fds(app.as_raw_fd(), &mut hdr).unwrap();
            assert_eq!(n, 4);
            let len = u32::from_be_bytes(hdr) as usize;
            let mut body = vec![0u8; len];
            (&app).read_exact(&mut body).unwrap();
            let ev: HostEvent = decode_control(&body).unwrap();
            assert_eq!(
                ev,
                HostEvent::Approved {
                    session_id: 2,
                    upload_needed: false
                }
            );
            assert_eq!(fds.len(), 1);
        }

        let _ = comp_stop_tx.send(());
        let _ = comp_task.await;
        sup_task.abort();
        host_task.abort();
    }
}
