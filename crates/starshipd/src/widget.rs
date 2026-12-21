//! Zero-untrusted-code Cluster Widget receiver (`widget-board`) and Infotainment host (`widget-host`).
//!
//! Cluster NEVER receives, caches, or executes untrusted ELF binaries (`memfd` / child spawning
//! are completely absent). Instead:
//! - Infotainment apps send validated Mode A (`CardPayload`) or Mode B (`FramePayload`) updates
//!   to `widget-host` (directly or via `AppBroker`).
//! - `widget-host` validates and tunnels them over `board0` (`WIDGET_BOARD_SOCKET`) to Cluster.
//! - Cluster re-validates every payload, enforces FPS/rate limits and lease timeouts, and
//!   publishes trusted `ClusterPresentation` updates to `starship-shell` over
//!   `STARSHIP_CLUSTER_WIDGET_STATE_SOCKET` (automatically fading to `Idle` on close, stall,
//!   abuse, or disconnect).

use anyhow::{Context, Result};
use starship_protocol::widget_ipc::{
    checked_board_frame_length, checked_control_length, decode_card_frame, decode_control,
    decode_pixel_frame, decode_shell_report_body, encode_board_frame, encode_card_frame,
    encode_control, encode_pixel_frame, encode_presentation, validate_widget_id,
    BoardControlEvent, BoardControlRequest, BoardFrameKind, ClusterPresentation, DenyReason,
    DropReason, FramePayload, HostEvent, HostRequest, ShellReport, SlotGeometry,
    WidgetPayloadMode, DEFAULT_CREDIT_WINDOW,
};
use std::{
    collections::VecDeque,
    ffi::OsStr,
    fs, io,
    net::SocketAddr,
    os::{fd::AsRawFd, unix::fs::PermissionsExt},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    task::{Context as TaskContext, Poll},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::{TcpListener, TcpStream, UnixListener, UnixStream},
    sync::{broadcast, watch, Mutex, OwnedMutexGuard},
};

use crate::identity;

const WIDGET_START_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_WIDGET_LEASE_TIMEOUT: Duration = Duration::from_secs(5);
const IDLE_CLIENT_TIMEOUT: Duration = Duration::from_secs(10);
const BIND_RETRY_WINDOW: Duration = Duration::from_secs(10);
const SLOT_ACQUIRE_TIMEOUT: Duration = Duration::from_millis(300);
const WATCHDOG_TICK_INTERVAL: Duration = Duration::from_millis(50);
const FRAME_ACK_FALLBACK_TIMEOUT: Duration = Duration::from_millis(200);
const RESIZE_GRACE_WINDOW: Duration = Duration::from_millis(500);
const CARD_MAX_UPDATES_PER_SEC: usize = 20;
const CARD_FLOOD_LIMIT_PER_SEC: usize = 60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoardEndpoint {
    Unix(PathBuf),
    Tcp(SocketAddr),
}

impl BoardEndpoint {
    pub fn parse(raw: &OsStr) -> Result<Self> {
        if let Some(s) = raw.to_str() {
            if let Some(addr) = s.strip_prefix("tcp://") {
                let parsed: SocketAddr = addr
                    .parse()
                    .with_context(|| format!("invalid tcp widget board endpoint {s}"))?;
                return Ok(Self::Tcp(parsed));
            }
        }
        Ok(Self::Unix(PathBuf::from(raw)))
    }
}

fn configure_tcp(stream: &TcpStream) {
    let _ = stream.set_nodelay(true);
    #[cfg(target_os = "linux")]
    {
        let fd = stream.as_raw_fd();
        let one: libc::c_int = 1;
        let idle: libc::c_int = 5;
        let intvl: libc::c_int = 2;
        let cnt: libc::c_int = 3;
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_KEEPALIVE,
                &one as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
            libc::setsockopt(
                fd,
                libc::IPPROTO_TCP,
                libc::TCP_KEEPIDLE,
                &idle as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
            libc::setsockopt(
                fd,
                libc::IPPROTO_TCP,
                libc::TCP_KEEPINTVL,
                &intvl as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
            libc::setsockopt(
                fd,
                libc::IPPROTO_TCP,
                libc::TCP_KEEPCNT,
                &cnt as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
    }
}

enum BoardListener {
    Unix(UnixListener),
    Tcp(TcpListener),
}

enum BoardStream {
    Unix(UnixStream),
    Tcp(TcpStream),
}

enum BoardReadHalf {
    Unix(tokio::net::unix::OwnedReadHalf),
    Tcp(tokio::net::tcp::OwnedReadHalf),
}

enum BoardWriteHalf {
    Unix(tokio::net::unix::OwnedWriteHalf),
    Tcp(tokio::net::tcp::OwnedWriteHalf),
}

impl AsyncRead for BoardReadHalf {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Unix(inner) => Pin::new(inner).poll_read(cx, buf),
            Self::Tcp(inner) => Pin::new(inner).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for BoardWriteHalf {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Unix(inner) => Pin::new(inner).poll_write(cx, buf),
            Self::Tcp(inner) => Pin::new(inner).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Unix(inner) => Pin::new(inner).poll_flush(cx),
            Self::Tcp(inner) => Pin::new(inner).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Unix(inner) => Pin::new(inner).poll_shutdown(cx),
            Self::Tcp(inner) => Pin::new(inner).poll_shutdown(cx),
        }
    }
}

impl BoardStream {
    fn into_split(self) -> (BoardReadHalf, BoardWriteHalf) {
        match self {
            Self::Unix(stream) => {
                let (rd, wr) = stream.into_split();
                (BoardReadHalf::Unix(rd), BoardWriteHalf::Unix(wr))
            }
            Self::Tcp(stream) => {
                let (rd, wr) = stream.into_split();
                (BoardReadHalf::Tcp(rd), BoardWriteHalf::Tcp(wr))
            }
        }
    }
}

impl BoardListener {
    async fn bind(endpoint: &BoardEndpoint, isolate: bool) -> Result<Self> {
        match endpoint {
            BoardEndpoint::Unix(path) => {
                match fs::remove_file(path) {
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                    res => res.context("remove stale widget board socket")?,
                }
                let listener = UnixListener::bind(path).context("bind widget board socket")?;
                if isolate {
                    fs::set_permissions(path, fs::Permissions::from_mode(0o660))?;
                } else {
                    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
                }
                Ok(Self::Unix(listener))
            }
            BoardEndpoint::Tcp(addr) => {
                let deadline = Instant::now() + BIND_RETRY_WINDOW;
                loop {
                    match TcpListener::bind(*addr).await {
                        Ok(listener) => return Ok(Self::Tcp(listener)),
                        Err(err)
                            if err.kind() == io::ErrorKind::AddrNotAvailable
                                && Instant::now() < deadline =>
                        {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                        Err(err) => {
                            return Err(err)
                                .with_context(|| format!("bind tcp widget board endpoint {addr}"));
                        }
                    }
                }
            }
        }
    }

    async fn accept(&self) -> io::Result<BoardStream> {
        match self {
            Self::Unix(listener) => {
                let (stream, _) = listener.accept().await?;
                Ok(BoardStream::Unix(stream))
            }
            Self::Tcp(listener) => {
                let (stream, _) = listener.accept().await?;
                configure_tcp(&stream);
                Ok(BoardStream::Tcp(stream))
            }
        }
    }
}

async fn connect_board_stream(endpoint: &BoardEndpoint) -> io::Result<BoardStream> {
    match endpoint {
        BoardEndpoint::Unix(path) => Ok(BoardStream::Unix(UnixStream::connect(path).await?)),
        BoardEndpoint::Tcp(addr) => {
            let stream = TcpStream::connect(addr).await?;
            configure_tcp(&stream);
            Ok(BoardStream::Tcp(stream))
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RateDecision {
    Accept,
    Throttle,
    Flood,
}

/// Token-bucket rate limiter & sliding-window flood detector enforced independently on Cluster.
#[derive(Debug)]
struct PayloadRateLimiter {
    capacity: f64,
    refill_per_sec: f64,
    tokens: f64,
    last_refill: Option<Instant>,
    flood_limit_per_sec: usize,
    recent_arrivals: VecDeque<Instant>,
}

impl PayloadRateLimiter {
    fn for_mode(mode: WidgetPayloadMode) -> Self {
        match mode {
            WidgetPayloadMode::StructuredCard => Self {
                capacity: 4.0,
                refill_per_sec: CARD_MAX_UPDATES_PER_SEC as f64,
                tokens: 4.0,
                last_refill: None,
                flood_limit_per_sec: CARD_FLOOD_LIMIT_PER_SEC,
                recent_arrivals: VecDeque::new(),
            },
            WidgetPayloadMode::FrameStream { max_fps, .. } => {
                let fps = f64::from(max_fps.max(1));
                let flood_limit = (usize::from(max_fps) * 3).max(60);
                Self {
                    capacity: 3.0,
                    refill_per_sec: fps,
                    tokens: 3.0,
                    last_refill: None,
                    flood_limit_per_sec: flood_limit,
                    recent_arrivals: VecDeque::new(),
                }
            }
        }
    }

    fn check(&mut self, now: Instant) -> RateDecision {
        let cutoff = now.checked_sub(Duration::from_secs(1));
        if let Some(cutoff) = cutoff {
            while self.recent_arrivals.front().is_some_and(|&ts| ts < cutoff) {
                self.recent_arrivals.pop_front();
            }
        }
        self.recent_arrivals.push_back(now);
        if self.recent_arrivals.len() > self.flood_limit_per_sec {
            return RateDecision::Flood;
        }
        if let Some(prev) = self.last_refill {
            let elapsed = now.saturating_duration_since(prev).as_secs_f64();
            self.tokens = (self.tokens + elapsed * self.refill_per_sec).min(self.capacity);
        }
        self.last_refill = Some(now);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            RateDecision::Accept
        } else {
            RateDecision::Throttle
        }
    }
}

#[derive(Default)]
struct BoardFrameReader {
    len_buf: [u8; 4],
    len_pos: usize,
    payload: Vec<u8>,
    payload_pos: usize,
}

impl BoardFrameReader {
    /// Cancel-safe frame reader for use inside `tokio::select!`.
    async fn read_frame<R: AsyncReadExt + Unpin>(
        &mut self,
        reader: &mut R,
    ) -> io::Result<Option<(BoardFrameKind, Vec<u8>)>> {
        while self.len_pos < 4 {
            let n = reader.read(&mut self.len_buf[self.len_pos..]).await?;
            if n == 0 {
                return if self.len_pos == 0 {
                    Ok(None)
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "truncated widget frame header",
                    ))
                };
            }
            self.len_pos += n;
            if self.len_pos == 4 {
                let total_len = checked_board_frame_length(u32::from_be_bytes(self.len_buf))?;
                self.payload = vec![0u8; total_len];
                self.payload_pos = 0;
            }
        }

        while self.payload_pos < self.payload.len() {
            let n = reader.read(&mut self.payload[self.payload_pos..]).await?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated widget frame payload",
                ));
            }
            self.payload_pos += n;
        }

        let payload = std::mem::take(&mut self.payload);
        self.reset();
        let kind = BoardFrameKind::from_u8(payload[0]).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "unknown widget frame kind")
        })?;
        Ok(Some((kind, payload[1..].to_vec())))
    }

    fn reset(&mut self) {
        self.len_pos = 0;
        self.payload_pos = 0;
        self.payload.clear();
    }
}

async fn send_framed_control<W: AsyncWriteExt + Unpin, T: serde::Serialize>(
    writer: &mut W,
    msg: &T,
) -> io::Result<()> {
    let encoded = encode_control(msg)?;
    let frame = encode_board_frame(BoardFrameKind::Control, &encoded[4..])?;
    tokio::time::timeout(Duration::from_secs(5), writer.write_all(&frame))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "widget control write timed out"))?
}

async fn send_raw_frame<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    kind: BoardFrameKind,
    body: &[u8],
) -> io::Result<()> {
    let frame = encode_board_frame(kind, body)?;
    tokio::time::timeout(Duration::from_secs(5), writer.write_all(&frame))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "widget frame write timed out"))?
}

fn publish_presentation(
    tx: &watch::Sender<Arc<ClusterPresentation>>,
    next: ClusterPresentation,
) {
    tx.send_if_modified(|current| {
        if **current == next {
            false
        } else {
            *current = Arc::new(next);
            true
        }
    });
}

fn validate_frame_with_grace(
    frame: &FramePayload,
    current_mode: WidgetPayloadMode,
    grace: Option<(WidgetPayloadMode, Instant)>,
    now: Instant,
) -> io::Result<()> {
    match frame.validate_against_mode(current_mode) {
        Ok(()) => Ok(()),
        Err(err) => {
            if let Some((prev_mode, expires_at)) = grace {
                if now <= expires_at && frame.validate_against_mode(prev_mode).is_ok() {
                    return Ok(());
                }
            }
            Err(err)
        }
    }
}

struct ActiveClusterSession {
    session_id: u64,
    widget_id: String,
    requested_mode: WidgetPayloadMode,
    mode: WidgetPayloadMode,
    previous_mode_grace: Option<(WidgetPayloadMode, Instant)>,
    started_at: Instant,
    last_lease_activity: Instant,
    presented_sent: bool,
    rate_limiter: PayloadRateLimiter,
    pending_frame_acks: VecDeque<(u64, Instant)>,
    presentation_tx: watch::Sender<Arc<ClusterPresentation>>,
}

impl ActiveClusterSession {
    fn clear_presentation(&self) {
        publish_presentation(&self.presentation_tx, ClusterPresentation::Idle);
    }
}

impl Drop for ActiveClusterSession {
    fn drop(&mut self) {
        self.clear_presentation();
    }
}

fn release_slot(slot: &mut Option<OwnedMutexGuard<()>>) {
    drop(slot.take());
}

pub fn bind_cluster_widget_state_socket(path: &Path, isolate: bool) -> Result<UnixListener> {
    match fs::remove_file(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        res => res.context("remove stale cluster widget state socket")?,
    }
    let listener = UnixListener::bind(path).context("bind cluster widget state socket")?;
    if isolate {
        identity::restrict_socket(path, Some(identity::CLUSTER_UI))?;
    } else {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(listener)
}

struct ShellConnectionGuard {
    connected_count: Arc<AtomicUsize>,
    ack_capable: Arc<AtomicBool>,
}

impl Drop for ShellConnectionGuard {
    fn drop(&mut self) {
        if self.connected_count.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.ack_capable.store(false, Ordering::Release);
        }
    }
}

async fn serve_cluster_widget_state(
    listener: UnixListener,
    rx: watch::Receiver<Arc<ClusterPresentation>>,
    geometry_tx: watch::Sender<SlotGeometry>,
    presented_tx: broadcast::Sender<u64>,
    shell_connected_count: Arc<AtomicUsize>,
    shell_ack_capable: Arc<AtomicBool>,
) {
    while let Ok((stream, _)) = listener.accept().await {
        let mut sub_rx = rx.clone();
        let geom_tx = geometry_tx.clone();
        let presented_tx = presented_tx.clone();
        shell_connected_count.fetch_add(1, Ordering::AcqRel);
        let conn_guard = ShellConnectionGuard {
            connected_count: Arc::clone(&shell_connected_count),
            ack_capable: Arc::clone(&shell_ack_capable),
        };
        let ack_capable = Arc::clone(&shell_ack_capable);
        let (mut rd, mut wr) = stream.into_split();

        let read_task = tokio::spawn(async move {
            let _conn_guard = conn_guard;
            let mut hdr = [0u8; 4];
            loop {
                if rd.read_exact(&mut hdr).await.is_err() {
                    break;
                }
                let Ok(len) = checked_control_length(u32::from_be_bytes(hdr)) else {
                    break;
                };
                let mut body = vec![0u8; len];
                if rd.read_exact(&mut body).await.is_err() {
                    break;
                }
                let Ok(report) = decode_shell_report_body(&body) else {
                    continue;
                };
                match report {
                    ShellReport::SlotGeometry { geometry } => {
                        geom_tx.send_if_modified(|current| {
                            if *current == geometry {
                                false
                            } else {
                                *current = geometry;
                                true
                            }
                        });
                    }
                    ShellReport::FramePresented { seq } => {
                        ack_capable.store(true, Ordering::Release);
                        let _ = presented_tx.send(seq);
                    }
                }
            }
        });

        tokio::spawn(async move {
            let initial = Arc::clone(&*sub_rx.borrow_and_update());
            let Ok(wire) = encode_presentation(&initial) else {
                read_task.abort();
                return;
            };
            if wr.write_all(&wire).await.is_err() {
                read_task.abort();
                return;
            }
            while sub_rx.changed().await.is_ok() {
                let next = Arc::clone(&*sub_rx.borrow_and_update());
                let Ok(wire) = encode_presentation(&next) else {
                    continue;
                };
                if wr.write_all(&wire).await.is_err() {
                    break;
                }
            }
            read_task.abort();
        });
    }
}

/// Cluster-side zero-untrusted-code widget receiver (`widget-board` <-> `starship-shell`).
pub async fn run_cluster_widget_supervisor(
    board_endpoint: BoardEndpoint,
    state_listener: Option<UnixListener>,
    isolate: bool,
) -> Result<()> {
    run_cluster_widget_supervisor_with_lease(
        board_endpoint,
        state_listener,
        isolate,
        DEFAULT_WIDGET_LEASE_TIMEOUT,
    )
    .await
}

async fn run_cluster_widget_supervisor_with_lease(
    board_endpoint: BoardEndpoint,
    state_listener: Option<UnixListener>,
    isolate: bool,
    lease_timeout: Duration,
) -> Result<()> {
    let listener = BoardListener::bind(&board_endpoint, isolate).await?;
    let active_slot = Arc::new(Mutex::new(()));
    let (presentation_tx, presentation_rx) = watch::channel(Arc::new(ClusterPresentation::Idle));
    let (geometry_tx, geometry_rx) = watch::channel(SlotGeometry::default_cluster_slot());
    let (presented_tx, _) = broadcast::channel::<u64>(64);
    let shell_connected_count = Arc::new(AtomicUsize::new(0));
    let shell_ack_capable = Arc::new(AtomicBool::new(false));

    struct StateTaskGuard(Option<tokio::task::JoinHandle<()>>);
    impl Drop for StateTaskGuard {
        fn drop(&mut self) {
            if let Some(handle) = self.0.take() {
                handle.abort();
            }
        }
    }
    let _state_task = StateTaskGuard(state_listener.map(|state_listener| {
        tokio::spawn(serve_cluster_widget_state(
            state_listener,
            presentation_rx,
            geometry_tx,
            presented_tx.clone(),
            Arc::clone(&shell_connected_count),
            Arc::clone(&shell_ack_capable),
        ))
    }));

    loop {
        let board_stream = listener.accept().await?;
        let active_slot = Arc::clone(&active_slot);
        let presentation_tx = presentation_tx.clone();
        let geometry_rx = geometry_rx.clone();
        let presented_rx = presented_tx.subscribe();
        let shell_connected_count = Arc::clone(&shell_connected_count);
        let shell_ack_capable = Arc::clone(&shell_ack_capable);
        tokio::spawn(async move {
            if let Err(err) = handle_cluster_board_client(
                board_stream,
                &active_slot,
                &presentation_tx,
                geometry_rx,
                presented_rx,
                shell_connected_count,
                shell_ack_capable,
                lease_timeout,
            )
            .await
            {
                eprintln!("Cluster widget board session ended: {err:#}");
            }
        });
    }
}

async fn handle_cluster_board_client(
    board_stream: BoardStream,
    active_slot: &Arc<Mutex<()>>,
    presentation_tx: &watch::Sender<Arc<ClusterPresentation>>,
    mut geometry_rx: watch::Receiver<SlotGeometry>,
    mut presented_rx: broadcast::Receiver<u64>,
    shell_connected_count: Arc<AtomicUsize>,
    shell_ack_capable: Arc<AtomicBool>,
    lease_timeout: Duration,
) -> Result<()> {
    let (mut board_rd, mut board_wr) = board_stream.into_split();
    let mut board_reader = BoardFrameReader::default();

    let mut active: Option<ActiveClusterSession> = None;
    let mut slot_guard: Option<OwnedMutexGuard<()>> = None;
    let mut idle_since = Instant::now();
    let mut tick = tokio::time::interval(WATCHDOG_TICK_INTERVAL);
    let mut presented_open = true;

    loop {
        tokio::select! {
            changed = geometry_rx.changed() => {
                if changed.is_ok() {
                    let new_geom = geometry_rx.borrow_and_update().clone();
                    if let Some(session) = active.as_mut() {
                        if matches!(session.mode, WidgetPayloadMode::FrameStream { .. }) {
                            let next_mode = new_geom.negotiate_mode(session.requested_mode);
                            let now = Instant::now();
                            session.previous_mode_grace = Some((session.mode, now + RESIZE_GRACE_WINDOW));
                            session.mode = next_mode;
                            session.rate_limiter = PayloadRateLimiter::for_mode(next_mode);
                            let _ = send_framed_control(
                                &mut board_wr,
                                &BoardControlEvent::Reconfigure {
                                    session_id: session.session_id,
                                    mode: next_mode,
                                    geometry: new_geom,
                                },
                            ).await;
                        }
                    }
                }
            }
            presented = presented_rx.recv(), if presented_open => {
                match presented {
                    Ok(presented_seq) => {
                        if let Some(session) = active.as_mut() {
                            let sid = session.session_id;
                            while session
                                .pending_frame_acks
                                .front()
                                .is_some_and(|&(seq, _)| seq <= presented_seq)
                            {
                                if let Some((seq, _)) = session.pending_frame_acks.pop_front() {
                                    let _ = send_framed_control(
                                        &mut board_wr,
                                        &BoardControlEvent::FrameAck {
                                            session_id: sid,
                                            seq,
                                            credits: 1,
                                        },
                                    ).await;
                                }
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => {
                        presented_open = false;
                    }
                }
            }
            _ = tick.tick() => {
                if let Some(session) = active.as_mut() {
                    let now = Instant::now();
                    let drop_reason = if !session.presented_sent
                        && now.duration_since(session.started_at) >= WIDGET_START_TIMEOUT
                    {
                        Some(DropReason::NeverPresented)
                    } else if now.duration_since(session.last_lease_activity) >= lease_timeout {
                        Some(DropReason::LeaseExpired)
                    } else {
                        None
                    };
                    if let Some(reason) = drop_reason {
                        let sid = session.session_id;
                        active = None; // Drop publishes ClusterPresentation::Idle
                        release_slot(&mut slot_guard);
                        idle_since = Instant::now();
                        let _ = send_framed_control(
                            &mut board_wr,
                            &BoardControlEvent::NotPresented { session_id: sid, reason },
                        ).await;
                    } else {
                        let sid = session.session_id;
                        while session
                            .pending_frame_acks
                            .front()
                            .is_some_and(|&(_, deadline)| now >= deadline)
                        {
                            if let Some((seq, _)) = session.pending_frame_acks.pop_front() {
                                let _ = send_framed_control(
                                    &mut board_wr,
                                    &BoardControlEvent::FrameAck {
                                        session_id: sid,
                                        seq,
                                        credits: 1,
                                    },
                                ).await;
                            }
                        }
                    }
                } else {
                    release_slot(&mut slot_guard);
                    if idle_since.elapsed() >= IDLE_CLIENT_TIMEOUT {
                        return Ok(());
                    }
                }
            }
            frame = board_reader.read_frame(&mut board_rd) => {
                let Some((kind, payload)) = frame? else {
                    drop(active.take());
                    release_slot(&mut slot_guard);
                    return Ok(());
                };
                idle_since = Instant::now();
                match kind {
                    BoardFrameKind::Control => {
                        let req: BoardControlRequest = decode_control(&payload)?;
                        match req {
                            BoardControlRequest::OpenWidget {
                                session_id,
                                widget_id,
                                mode,
                            } => {
                                if validate_widget_id(&widget_id).is_err() || mode.validate().is_err() {
                                    send_framed_control(
                                        &mut board_wr,
                                        &BoardControlEvent::Denied {
                                            session_id,
                                            reason: DenyReason::InvalidRequest,
                                        },
                                    ).await?;
                                    continue;
                                }
                                if active.is_some() {
                                    send_framed_control(
                                        &mut board_wr,
                                        &BoardControlEvent::Denied {
                                            session_id,
                                            reason: DenyReason::AlreadyActive,
                                        },
                                    ).await?;
                                    continue;
                                }
                                let Ok(guard) = tokio::time::timeout(
                                    SLOT_ACQUIRE_TIMEOUT,
                                    Arc::clone(active_slot).lock_owned(),
                                ).await else {
                                    send_framed_control(
                                        &mut board_wr,
                                        &BoardControlEvent::Denied {
                                            session_id,
                                            reason: DenyReason::AlreadyActive,
                                        },
                                    ).await?;
                                    continue;
                                };
                                slot_guard = Some(guard);

                                let geom = geometry_rx.borrow_and_update().clone();
                                let approved_mode = geom.negotiate_mode(mode);
                                let now = Instant::now();
                                active = Some(ActiveClusterSession {
                                    session_id,
                                    widget_id,
                                    requested_mode: mode,
                                    mode: approved_mode,
                                    previous_mode_grace: None,
                                    started_at: now,
                                    last_lease_activity: now,
                                    presented_sent: false,
                                    rate_limiter: PayloadRateLimiter::for_mode(approved_mode),
                                    pending_frame_acks: VecDeque::new(),
                                    presentation_tx: presentation_tx.clone(),
                                });
                                send_framed_control(
                                    &mut board_wr,
                                    &BoardControlEvent::Approved {
                                        session_id,
                                        mode: approved_mode,
                                        geometry: Some(geom),
                                        credit_window: DEFAULT_CREDIT_WINDOW,
                                    },
                                ).await?;
                            }
                            BoardControlRequest::Heartbeat { session_id, seq } => {
                                if let Some(session) = active.as_mut() {
                                    if session.session_id == session_id {
                                        session.last_lease_activity = Instant::now();
                                        let _ = send_framed_control(
                                            &mut board_wr,
                                            &BoardControlEvent::HeartbeatAck { session_id, seq },
                                        ).await;
                                    }
                                }
                            }
                            BoardControlRequest::CloseWidget { session_id } => {
                                if let Some(session) = active.take() {
                                    if session.session_id == session_id {
                                        drop(session); // Publishes Idle
                                        release_slot(&mut slot_guard);
                                        let _ = send_framed_control(
                                            &mut board_wr,
                                            &BoardControlEvent::NotPresented {
                                                session_id,
                                                reason: DropReason::SystemClosed,
                                            },
                                        ).await;
                                    } else {
                                        active = Some(session);
                                    }
                                } else {
                                    release_slot(&mut slot_guard);
                                }
                            }
                        }
                    }
                    BoardFrameKind::CardPayload => {
                        let parsed = decode_card_frame(&payload);
                        let Some(session) = active.as_mut() else {
                            continue;
                        };
                        let Ok((session_id, card)) = parsed else {
                            let sid = session.session_id;
                            active = None;
                            release_slot(&mut slot_guard);
                            let _ = send_framed_control(
                                &mut board_wr,
                                &BoardControlEvent::NotPresented {
                                    session_id: sid,
                                    reason: DropReason::InvalidPayload,
                                },
                            ).await;
                            continue;
                        };
                        if session.session_id != session_id {
                            continue;
                        }
                        if session.mode != WidgetPayloadMode::StructuredCard {
                            let sid = session.session_id;
                            active = None;
                            release_slot(&mut slot_guard);
                            let _ = send_framed_control(
                                &mut board_wr,
                                &BoardControlEvent::NotPresented {
                                    session_id: sid,
                                    reason: DropReason::InvalidPayload,
                                },
                            ).await;
                            continue;
                        }
                        let now = Instant::now();
                        session.last_lease_activity = now;
                        match session.rate_limiter.check(now) {
                            RateDecision::Accept => {
                                publish_presentation(
                                    &session.presentation_tx,
                                    ClusterPresentation::Card {
                                        widget_id: session.widget_id.clone(),
                                        card,
                                    },
                                );
                                if !session.presented_sent {
                                    session.presented_sent = true;
                                    let _ = send_framed_control(
                                        &mut board_wr,
                                        &BoardControlEvent::Presented { session_id },
                                    ).await;
                                }
                            }
                            RateDecision::Throttle => {}
                            RateDecision::Flood => {
                                let sid = session.session_id;
                                active = None;
                                release_slot(&mut slot_guard);
                                let _ = send_framed_control(
                                    &mut board_wr,
                                    &BoardControlEvent::NotPresented {
                                        session_id: sid,
                                        reason: DropReason::RateLimitExceeded,
                                    },
                                ).await;
                            }
                        }
                    }
                    BoardFrameKind::FramePayload => {
                        let parsed = decode_pixel_frame(&payload);
                        let Some(session) = active.as_mut() else {
                            continue;
                        };
                        let now = Instant::now();
                        let valid = match parsed {
                            Ok((sid, frame)) if sid == session.session_id => {
                                validate_frame_with_grace(
                                    &frame,
                                    session.mode,
                                    session.previous_mode_grace,
                                    now,
                                )
                                .map(|()| (sid, frame))
                            }
                            Ok(_) => continue,
                            Err(err) => Err(err),
                        };
                        let Ok((session_id, frame)) = valid else {
                            let sid = session.session_id;
                            active = None;
                            release_slot(&mut slot_guard);
                            let _ = send_framed_control(
                                &mut board_wr,
                                &BoardControlEvent::NotPresented {
                                    session_id: sid,
                                    reason: DropReason::InvalidPayload,
                                },
                            ).await;
                            continue;
                        };
                        let frame_seq = frame.seq;
                        session.last_lease_activity = now;
                        match session.rate_limiter.check(now) {
                            RateDecision::Accept => {
                                publish_presentation(
                                    &session.presentation_tx,
                                    ClusterPresentation::Frame {
                                        widget_id: session.widget_id.clone(),
                                        frame,
                                    },
                                );
                                if !session.presented_sent {
                                    session.presented_sent = true;
                                    let _ = send_framed_control(
                                        &mut board_wr,
                                        &BoardControlEvent::Presented { session_id },
                                    ).await;
                                }
                                if shell_ack_capable.load(Ordering::Acquire)
                                    && shell_connected_count.load(Ordering::Acquire) > 0
                                {
                                    session
                                        .pending_frame_acks
                                        .push_back((frame_seq, now + FRAME_ACK_FALLBACK_TIMEOUT));
                                } else {
                                    let _ = send_framed_control(
                                        &mut board_wr,
                                        &BoardControlEvent::FrameAck {
                                            session_id,
                                            seq: frame_seq,
                                            credits: 1,
                                        },
                                    ).await;
                                }
                            }
                            RateDecision::Throttle => {
                                let _ = send_framed_control(
                                    &mut board_wr,
                                    &BoardControlEvent::FrameAck {
                                        session_id,
                                        seq: frame_seq,
                                        credits: 1,
                                    },
                                ).await;
                            }
                            RateDecision::Flood => {
                                let sid = session.session_id;
                                active = None;
                                release_slot(&mut slot_guard);
                                let _ = send_framed_control(
                                    &mut board_wr,
                                    &BoardControlEvent::NotPresented {
                                        session_id: sid,
                                        reason: DropReason::RateLimitExceeded,
                                    },
                                ).await;
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Infotainment-side Userland Widget Host (`widget-host.sock` <-> cluster board endpoint).
pub async fn run_infotainment_widget_host(
    host_socket_path: PathBuf,
    board_endpoint: Option<BoardEndpoint>,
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
        let board_ep = board_endpoint.clone();
        tokio::spawn(async move {
            if let Err(err) = handle_infotainment_app(app_stream, board_ep, sid, None).await {
                eprintln!("Infotainment widget session {sid} ended: {err:#}");
            }
        });
    }
}

/// Handle a single Infotainment app widget session (called from `widget-host.sock` or `AppBroker`).
pub(crate) async fn handle_infotainment_app(
    app_stream: UnixStream,
    board_endpoint: Option<BoardEndpoint>,
    session_id: u64,
    scoped_app_id: Option<String>,
) -> Result<()> {
    let (mut app_rd, mut app_wr) = app_stream.into_split();
    let mut app_reader = BoardFrameReader::default();

    let Some((first_kind, first_payload)) = app_reader.read_frame(&mut app_rd).await? else {
        return Ok(());
    };
    if first_kind != BoardFrameKind::Control {
        let _ = send_framed_control(
            &mut app_wr,
            &HostEvent::Denied {
                reason: DenyReason::InvalidRequest,
            },
        )
        .await;
        return Ok(());
    }
    let req: HostRequest = match decode_control(&first_payload) {
        Ok(req) => req,
        Err(_) => {
            let _ = send_framed_control(
                &mut app_wr,
                &HostEvent::Denied {
                    reason: DenyReason::InvalidRequest,
                },
            )
            .await;
            return Ok(());
        }
    };
    let HostRequest::OpenSession { widget_id, mode } = req else {
        let _ = send_framed_control(
            &mut app_wr,
            &HostEvent::Denied {
                reason: DenyReason::InvalidRequest,
            },
        )
        .await;
        return Ok(());
    };

    if validate_widget_id(&widget_id).is_err() || mode.validate().is_err() {
        let _ = send_framed_control(
            &mut app_wr,
            &HostEvent::Denied {
                reason: DenyReason::InvalidRequest,
            },
        )
        .await;
        return Ok(());
    }

    // If invoked via AppBroker, enforce widget_id scoping to the verified manifest app_id.
    if let Some(app_id) = scoped_app_id.as_deref() {
        let scoped_ok = widget_id == app_id
            || widget_id
                .strip_prefix(app_id)
                .is_some_and(|rest| rest.starts_with('.'));
        if !scoped_ok {
            let _ = send_framed_control(
                &mut app_wr,
                &HostEvent::Denied {
                    reason: DenyReason::PolicyDenied,
                },
            )
            .await;
            return Ok(());
        }
    }

    let Some(board_ep) = board_endpoint else {
        let _ = send_framed_control(
            &mut app_wr,
            &HostEvent::Denied {
                reason: DenyReason::ClusterUnavailable,
            },
        )
        .await;
        return Ok(());
    };

    let Ok(Ok(board_stream)) =
        tokio::time::timeout(Duration::from_secs(5), connect_board_stream(&board_ep)).await
    else {
        let _ = send_framed_control(
            &mut app_wr,
            &HostEvent::Denied {
                reason: DenyReason::ClusterUnavailable,
            },
        )
        .await;
        return Ok(());
    };
    let (mut board_rd, mut board_wr) = board_stream.into_split();
    let mut board_reader = BoardFrameReader::default();

    let open_reply = tokio::time::timeout(Duration::from_secs(5), async {
        send_framed_control(
            &mut board_wr,
            &BoardControlRequest::OpenWidget {
                session_id,
                widget_id,
                mode,
            },
        )
        .await?;
        board_reader
            .read_frame(&mut board_rd)
            .await
            .map_err(anyhow::Error::from)
    })
    .await;

    let Ok(Ok(Some((kind, payload)))) = open_reply else {
        let _ = send_framed_control(
            &mut app_wr,
            &HostEvent::Denied {
                reason: DenyReason::ClusterUnavailable,
            },
        )
        .await;
        return Ok(());
    };
    if kind != BoardFrameKind::Control {
        anyhow::bail!("expected control reply to OpenWidget");
    }
    let reply: BoardControlEvent = decode_control(&payload)?;
    let (mut approved_mode, approved_geometry, credit_window) = match reply {
        BoardControlEvent::Approved {
            mode,
            geometry,
            credit_window,
            ..
        } => (mode, geometry, credit_window),
        BoardControlEvent::Denied { reason, .. } => {
            send_framed_control(&mut app_wr, &HostEvent::Denied { reason }).await?;
            return Ok(());
        }
        _ => {
            send_framed_control(
                &mut app_wr,
                &HostEvent::Denied {
                    reason: DenyReason::ClusterUnavailable,
                },
            )
            .await?;
            return Ok(());
        }
    };
    let mut prev_mode_grace: Option<(WidgetPayloadMode, Instant)> = None;

    send_framed_control(
        &mut app_wr,
        &HostEvent::Approved {
            session_id,
            mode: approved_mode,
            geometry: approved_geometry,
            credit_window,
        },
    )
    .await?;

    loop {
        tokio::select! {
            app_res = app_reader.read_frame(&mut app_rd) => {
                let Some((kind, payload)) = app_res? else {
                    let _ = send_framed_control(
                        &mut board_wr,
                        &BoardControlRequest::CloseWidget { session_id },
                    ).await;
                    return Ok(());
                };
                match kind {
                    BoardFrameKind::Control => {
                        let req: HostRequest = match decode_control(&payload) {
                            Ok(r) => r,
                            Err(_) => {
                                let _ = send_framed_control(
                                    &mut board_wr,
                                    &BoardControlRequest::CloseWidget { session_id },
                                ).await;
                                let _ = send_framed_control(
                                    &mut app_wr,
                                    &HostEvent::NotPresented {
                                        session_id,
                                        reason: DropReason::InvalidPayload,
                                    },
                                ).await;
                                return Ok(());
                            }
                        };
                        match req {
                            HostRequest::Heartbeat { seq, .. } => {
                                send_framed_control(
                                    &mut board_wr,
                                    &BoardControlRequest::Heartbeat { session_id, seq },
                                ).await?;
                            }
                            HostRequest::CloseSession { .. } => {
                                let _ = send_framed_control(
                                    &mut board_wr,
                                    &BoardControlRequest::CloseWidget { session_id },
                                ).await;
                                return Ok(());
                            }
                            HostRequest::OpenSession { .. } => {}
                        }
                    }
                    BoardFrameKind::CardPayload => {
                        let valid = if approved_mode == WidgetPayloadMode::StructuredCard {
                            decode_card_frame(&payload).map(|(_, card)| card)
                        } else {
                            Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "card payload rejected in FrameStream session",
                            ))
                        };
                        let Ok(card) = valid else {
                            let _ = send_framed_control(
                                &mut board_wr,
                                &BoardControlRequest::CloseWidget { session_id },
                            ).await;
                            let _ = send_framed_control(
                                &mut app_wr,
                                &HostEvent::NotPresented {
                                    session_id,
                                    reason: DropReason::InvalidPayload,
                                },
                            ).await;
                            return Ok(());
                        };
                        let body = encode_card_frame(session_id, &card)?;
                        send_raw_frame(&mut board_wr, BoardFrameKind::CardPayload, &body).await?;
                    }
                    BoardFrameKind::FramePayload => {
                        let now = Instant::now();
                        let valid = decode_pixel_frame(&payload).and_then(|(_, frame)| {
                            validate_frame_with_grace(&frame, approved_mode, prev_mode_grace, now)?;
                            Ok(frame)
                        });
                        let Ok(frame) = valid else {
                            let _ = send_framed_control(
                                &mut board_wr,
                                &BoardControlRequest::CloseWidget { session_id },
                            ).await;
                            let _ = send_framed_control(
                                &mut app_wr,
                                &HostEvent::NotPresented {
                                    session_id,
                                    reason: DropReason::InvalidPayload,
                                },
                            ).await;
                            return Ok(());
                        };
                        let body = encode_pixel_frame(session_id, &frame)?;
                        send_raw_frame(&mut board_wr, BoardFrameKind::FramePayload, &body).await?;
                    }
                }
            }
            board_res = board_reader.read_frame(&mut board_rd) => {
                let Some((kind, payload)) = board_res? else {
                    let _ = send_framed_control(
                        &mut app_wr,
                        &HostEvent::NotPresented {
                            session_id,
                            reason: DropReason::InfotainmentDisconnected,
                        },
                    ).await;
                    return Ok(());
                };
                if kind == BoardFrameKind::Control {
                    let ev: BoardControlEvent = decode_control(&payload)?;
                    match ev {
                        BoardControlEvent::Presented { session_id } => {
                            send_framed_control(&mut app_wr, &HostEvent::Presented { session_id }).await?;
                        }
                        BoardControlEvent::Reconfigure {
                            session_id,
                            mode,
                            geometry,
                        } => {
                            prev_mode_grace =
                                Some((approved_mode, Instant::now() + RESIZE_GRACE_WINDOW));
                            approved_mode = mode;
                            send_framed_control(
                                &mut app_wr,
                                &HostEvent::Reconfigure {
                                    session_id,
                                    mode,
                                    geometry,
                                },
                            )
                            .await?;
                        }
                        BoardControlEvent::FrameAck {
                            session_id,
                            seq,
                            credits,
                        } => {
                            send_framed_control(
                                &mut app_wr,
                                &HostEvent::FrameAck {
                                    session_id,
                                    seq,
                                    credits,
                                },
                            )
                            .await?;
                        }
                        BoardControlEvent::HeartbeatAck { session_id, seq } => {
                            send_framed_control(&mut app_wr, &HostEvent::HeartbeatAck { session_id, seq }).await?;
                        }
                        BoardControlEvent::NotPresented { session_id, reason } => {
                            send_framed_control(&mut app_wr, &HostEvent::NotPresented { session_id, reason }).await?;
                            return Ok(());
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use starship_protocol::widget_ipc::{
        checked_presentation_length, decode_presentation_body, CardPayload, FrameFormat,
        FramePayload, WIDGET_BOARD_SOCKET,
    };
    use std::ffi::OsString;
    use std::io::{Read, Write};

    #[test]
    fn parses_tcp_and_unix_board_endpoints() {
        assert_eq!(
            BoardEndpoint::parse(&OsString::from("tcp://10.42.0.1:9401")).unwrap(),
            BoardEndpoint::Tcp("10.42.0.1:9401".parse().unwrap())
        );
        assert_eq!(
            BoardEndpoint::parse(&OsString::from("/run/starship/widget-board.sock")).unwrap(),
            BoardEndpoint::Unix(PathBuf::from("/run/starship/widget-board.sock"))
        );
        assert!(BoardEndpoint::parse(&OsString::from("tcp://bad")).is_err());
    }

    #[test]
    fn rate_limiter_throttles_fps_and_detects_flood() {
        let mut limiter = PayloadRateLimiter::for_mode(WidgetPayloadMode::FrameStream {
            max_width: 320,
            max_height: 240,
            format: FrameFormat::Rgba8888,
            max_fps: 10,
        });
        let t0 = Instant::now();
        // Token bucket capacity=3.0 allows tight TCP-coalesced bursts of up to 3 frames.
        assert_eq!(limiter.check(t0), RateDecision::Accept);
        assert_eq!(
            limiter.check(t0 + Duration::from_millis(2)),
            RateDecision::Accept
        );
        assert_eq!(
            limiter.check(t0 + Duration::from_millis(4)),
            RateDecision::Accept
        );
        // 4th rapid frame before refill is throttled (not flooded yet).
        assert_eq!(
            limiter.check(t0 + Duration::from_millis(10)),
            RateDecision::Throttle
        );
        // After ~100ms refill (10 FPS -> 1 token), next frame is accepted.
        assert_eq!(
            limiter.check(t0 + Duration::from_millis(110)),
            RateDecision::Accept
        );
        // Sustained excess immediately after refill throttles again.
        assert_eq!(
            limiter.check(t0 + Duration::from_millis(115)),
            RateDecision::Throttle
        );
        // Sustained flood > 60 frames inside 1s triggers Flood.
        let mut saw_flood = false;
        for i in 0..80 {
            if limiter.check(t0 + Duration::from_millis(120 + i)) == RateDecision::Flood {
                saw_flood = true;
                break;
            }
        }
        assert!(saw_flood, "sustained flood must trigger RateDecision::Flood");
    }

    fn read_presentation(stream: &mut std::os::unix::net::UnixStream) -> ClusterPresentation {
        let mut hdr = [0u8; 4];
        stream.read_exact(&mut hdr).unwrap();
        let len = checked_presentation_length(u32::from_be_bytes(hdr)).unwrap();
        let mut body = vec![0u8; len];
        stream.read_exact(&mut body).unwrap();
        decode_presentation_body(&body).unwrap()
    }

    fn send_app_control(stream: &mut std::os::unix::net::UnixStream, req: &HostRequest) {
        let ctrl = encode_control(req).unwrap();
        let frame = encode_board_frame(BoardFrameKind::Control, &ctrl[4..]).unwrap();
        stream.write_all(&frame).unwrap();
    }

    fn recv_app_event(stream: &mut std::os::unix::net::UnixStream) -> HostEvent {
        let mut hdr = [0u8; 4];
        stream.read_exact(&mut hdr).unwrap();
        let total = checked_board_frame_length(u32::from_be_bytes(hdr)).unwrap();
        let mut body = vec![0u8; total];
        stream.read_exact(&mut body).unwrap();
        assert_eq!(BoardFrameKind::from_u8(body[0]), Some(BoardFrameKind::Control));
        decode_control(&body[1..]).unwrap()
    }

    async fn run_structured_card_and_frame_scenario(use_tcp: bool) {
        let tmp = tempfile::tempdir().unwrap();
        let board_ep = if use_tcp {
            let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            BoardEndpoint::Tcp(probe.local_addr().unwrap())
        } else {
            BoardEndpoint::Unix(tmp.path().join(WIDGET_BOARD_SOCKET))
        };
        let host_sock = tmp.path().join("widget-host.sock");
        let state_sock = tmp.path().join("cluster-widget-state.sock");
        let state_listener = bind_cluster_widget_state_socket(&state_sock, false).unwrap();

        let sup_task = tokio::spawn(run_cluster_widget_supervisor(
            board_ep.clone(),
            Some(state_listener),
            false,
        ));
        let host_task = tokio::spawn(run_infotainment_widget_host(
            host_sock.clone(),
            Some(board_ep.clone()),
            false,
        ));

        for _ in 0..50 {
            if host_sock.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if let BoardEndpoint::Tcp(addr) = board_ep {
            for _ in 0..50 {
                if std::net::TcpStream::connect(addr).is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }

        let mut state_sub = std::os::unix::net::UnixStream::connect(&state_sock).unwrap();
        state_sub
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        assert_eq!(read_presentation(&mut state_sub), ClusterPresentation::Idle);

        // Session 1: Mode A — StructuredCard (TurnByTurn -> NowPlaying -> Heartbeat -> Close)
        {
            let mut app = std::os::unix::net::UnixStream::connect(&host_sock).unwrap();
            app.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            send_app_control(
                &mut app,
                &HostRequest::OpenSession {
                    widget_id: "org.starship.maps.tbt".into(),
                    mode: WidgetPayloadMode::StructuredCard,
                },
            );
            match recv_app_event(&mut app) {
                HostEvent::Approved {
                    session_id: 1,
                    mode: WidgetPayloadMode::StructuredCard,
                    geometry: Some(_),
                    credit_window: DEFAULT_CREDIT_WINDOW,
                } => {}
                other => panic!("unexpected Approved event: {other:?}"),
            }

            let card = CardPayload::TurnByTurn {
                instruction: "Turn right onto Market St".into(),
                distance_meters: 250,
                street_name: "Market St".into(),
                maneuver: "turn_right".into(),
            };
            let card_body = encode_card_frame(1, &card).unwrap();
            let card_wire = encode_board_frame(BoardFrameKind::CardPayload, &card_body).unwrap();
            app.write_all(&card_wire).unwrap();

            assert_eq!(
                recv_app_event(&mut app),
                HostEvent::Presented { session_id: 1 }
            );
            assert_eq!(
                read_presentation(&mut state_sub),
                ClusterPresentation::Card {
                    widget_id: "org.starship.maps.tbt".into(),
                    card,
                }
            );

            send_app_control(
                &mut app,
                &HostRequest::Heartbeat {
                    session_id: 1,
                    seq: 1,
                },
            );
            assert_eq!(
                recv_app_event(&mut app),
                HostEvent::HeartbeatAck {
                    session_id: 1,
                    seq: 1,
                }
            );

            send_app_control(&mut app, &HostRequest::CloseSession { session_id: 1 });
            assert_eq!(read_presentation(&mut state_sub), ClusterPresentation::Idle);
        }

        tokio::time::sleep(Duration::from_millis(50)).await;

        // Session 2: Mode B — Bounded FrameStream (RGBA8888 presented, then oversized rejected)
        {
            let mode = WidgetPayloadMode::FrameStream {
                max_width: 32,
                max_height: 16,
                format: FrameFormat::Rgba8888,
                max_fps: 15,
            };
            let mut app = std::os::unix::net::UnixStream::connect(&host_sock).unwrap();
            app.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            send_app_control(
                &mut app,
                &HostRequest::OpenSession {
                    widget_id: "org.starship.maps.radar".into(),
                    mode,
                },
            );
            match recv_app_event(&mut app) {
                HostEvent::Approved {
                    session_id: 2,
                    mode: approved_mode,
                    geometry: Some(_),
                    credit_window: DEFAULT_CREDIT_WINDOW,
                } => assert_eq!(approved_mode, mode),
                other => panic!("unexpected Approved event: {other:?}"),
            }

            let frame = FramePayload {
                width: 16,
                height: 8,
                format: FrameFormat::Rgba8888,
                seq: 1,
                data: vec![0x7f; 16 * 8 * 4],
            };
            let px_body = encode_pixel_frame(2, &frame).unwrap();
            let px_wire = encode_board_frame(BoardFrameKind::FramePayload, &px_body).unwrap();
            app.write_all(&px_wire).unwrap();

            assert_eq!(
                recv_app_event(&mut app),
                HostEvent::Presented { session_id: 2 }
            );
            assert_eq!(
                recv_app_event(&mut app),
                HostEvent::FrameAck {
                    session_id: 2,
                    seq: 1,
                    credits: 1,
                }
            );
            assert_eq!(
                read_presentation(&mut state_sub),
                ClusterPresentation::Frame {
                    widget_id: "org.starship.maps.radar".into(),
                    frame,
                }
            );

            // Send a frame exceeding negotiated 32x16 bounds -> rejected & fades back to Idle!
            let oversized = FramePayload {
                width: 64,
                height: 16,
                format: FrameFormat::Rgba8888,
                seq: 2,
                data: vec![0x11; 64 * 16 * 4],
            };
            let bad_body = encode_pixel_frame(2, &oversized).unwrap();
            let bad_wire = encode_board_frame(BoardFrameKind::FramePayload, &bad_body).unwrap();
            app.write_all(&bad_wire).unwrap();

            assert_eq!(
                recv_app_event(&mut app),
                HostEvent::NotPresented {
                    session_id: 2,
                    reason: DropReason::InvalidPayload,
                }
            );
            assert_eq!(read_presentation(&mut state_sub), ClusterPresentation::Idle);
        }

        sup_task.abort();
        host_task.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn end_to_end_zero_untrusted_code_widgets_over_unix() {
        run_structured_card_and_frame_scenario(false).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn end_to_end_zero_untrusted_code_widgets_over_tcp() {
        run_structured_card_and_frame_scenario(true).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn lease_expiry_and_abrupt_disconnect_fade_to_idle_and_recover() {
        let tmp = tempfile::tempdir().unwrap();
        let board_ep = BoardEndpoint::Unix(tmp.path().join(WIDGET_BOARD_SOCKET));
        let host_sock = tmp.path().join("widget-host.sock");
        let state_sock = tmp.path().join("cluster-widget-state.sock");
        let state_listener = bind_cluster_widget_state_socket(&state_sock, false).unwrap();

        let sup_task = tokio::spawn(run_cluster_widget_supervisor_with_lease(
            board_ep.clone(),
            Some(state_listener),
            false,
            Duration::from_millis(450),
        ));
        let host_task = tokio::spawn(run_infotainment_widget_host(
            host_sock.clone(),
            Some(board_ep.clone()),
            false,
        ));

        for _ in 0..50 {
            if host_sock.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let mut state_sub = std::os::unix::net::UnixStream::connect(&state_sock).unwrap();
        state_sub
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        assert_eq!(read_presentation(&mut state_sub), ClusterPresentation::Idle);

        // 1. Open session, send card, then stop heartbeating -> lease expiry -> Idle
        {
            let mut app = std::os::unix::net::UnixStream::connect(&host_sock).unwrap();
            app.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            send_app_control(
                &mut app,
                &HostRequest::OpenSession {
                    widget_id: "org.starship.music.card".into(),
                    mode: WidgetPayloadMode::StructuredCard,
                },
            );
            assert!(matches!(
                recv_app_event(&mut app),
                HostEvent::Approved { session_id: 1, .. }
            ));

            let card = CardPayload::NowPlaying {
                title: "Midnight City".into(),
                artist: "M83".into(),
                album: "Hurry Up, We're Dreaming".into(),
                progress_ms: 15_000,
                duration_ms: 243_000,
                playing: true,
            };
            let body = encode_card_frame(1, &card).unwrap();
            app.write_all(&encode_board_frame(BoardFrameKind::CardPayload, &body).unwrap())
                .unwrap();

            assert_eq!(
                recv_app_event(&mut app),
                HostEvent::Presented { session_id: 1 }
            );
            assert!(matches!(
                read_presentation(&mut state_sub),
                ClusterPresentation::Card { .. }
            ));

            assert_eq!(
                recv_app_event(&mut app),
                HostEvent::NotPresented {
                    session_id: 1,
                    reason: DropReason::LeaseExpired,
                }
            );
            assert_eq!(read_presentation(&mut state_sub), ClusterPresentation::Idle);
        }

        // 2. Reconnect cleanly after lease expiry, present StatusCard, then abruptly drop socket -> Idle
        {
            let mut app = std::os::unix::net::UnixStream::connect(&host_sock).unwrap();
            app.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            send_app_control(
                &mut app,
                &HostRequest::OpenSession {
                    widget_id: "org.starship.examples.status".into(),
                    mode: WidgetPayloadMode::StructuredCard,
                },
            );
            assert!(matches!(
                recv_app_event(&mut app),
                HostEvent::Approved { session_id: 2, .. }
            ));

            let card = CardPayload::StatusCard {
                title: "Battery".into(),
                subtitle: "Preconditioning".into(),
                badge: "ACTIVE".into(),
                items: vec![("SoC".into(), "78%".into())],
            };
            let body = encode_card_frame(2, &card).unwrap();
            app.write_all(&encode_board_frame(BoardFrameKind::CardPayload, &body).unwrap())
                .unwrap();

            assert_eq!(
                recv_app_event(&mut app),
                HostEvent::Presented { session_id: 2 }
            );
            assert!(matches!(
                read_presentation(&mut state_sub),
                ClusterPresentation::Card { .. }
            ));

            // Abruptly disconnect without CloseSession
            drop(app);
            assert_eq!(read_presentation(&mut state_sub), ClusterPresentation::Idle);
        }

        sup_task.abort();
        host_task.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn board_frame_reader_is_cancel_safe_under_select() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let sample = FramePayload {
            width: 128,
            height: 128,
            format: FrameFormat::Rgba8888,
            seq: 5,
            data: vec![0x5a; 128 * 128 * 4],
        };
        let expected = sample.clone();

        let writer = tokio::spawn(async move {
            let mut client = TcpStream::connect(addr).await.unwrap();
            let payload = encode_pixel_frame(7, &sample).unwrap();
            let frame = encode_board_frame(BoardFrameKind::FramePayload, &payload).unwrap();

            client.write_all(&frame[..2]).await.unwrap();
            tokio::time::sleep(Duration::from_millis(5)).await;
            client.write_all(&frame[2..4]).await.unwrap();
            tokio::time::sleep(Duration::from_millis(5)).await;
            for chunk in frame[4..].chunks(1024) {
                client.write_all(chunk).await.unwrap();
                tokio::time::sleep(Duration::from_micros(200)).await;
            }
            client.shutdown().await.unwrap();
        });

        let (mut server, _) = listener.accept().await.unwrap();
        let mut reader = BoardFrameReader::default();
        let mut tick = tokio::time::interval(Duration::from_millis(1));
        let mut cancellations = 0usize;

        let got = loop {
            tokio::select! {
                _ = tick.tick() => {
                    cancellations += 1;
                }
                res = reader.read_frame(&mut server) => {
                    break res.unwrap();
                }
            }
        };

        let (kind, payload) = got.expect("frame must arrive intact");
        assert_eq!(kind, BoardFrameKind::FramePayload);
        let (sid, decoded) = decode_pixel_frame(&payload).unwrap();
        assert_eq!(sid, 7);
        assert_eq!(decoded, expected);
        assert!(cancellations > 0);
        assert!(reader.read_frame(&mut server).await.unwrap().is_none());
        writer.await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn slot_geometry_negotiation_dynamic_reconfigure_and_frame_ack_flow() {
        use starship_protocol::widget_ipc::encode_shell_report;

        let tmp = tempfile::tempdir().unwrap();
        let board_ep = BoardEndpoint::Unix(tmp.path().join(WIDGET_BOARD_SOCKET));
        let host_sock = tmp.path().join("widget-host.sock");
        let state_sock = tmp.path().join("cluster-widget-state.sock");
        let state_listener = bind_cluster_widget_state_socket(&state_sock, false).unwrap();

        let sup_task = tokio::spawn(run_cluster_widget_supervisor(
            board_ep.clone(),
            Some(state_listener),
            false,
        ));
        let host_task = tokio::spawn(run_infotainment_widget_host(
            host_sock.clone(),
            Some(board_ep.clone()),
            false,
        ));

        for _ in 0..50 {
            if host_sock.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // Shell connects and reports a HiDPI 1280x960 (640x480 @ 2.0x DPR) widget slot.
        let mut state_sub = std::os::unix::net::UnixStream::connect(&state_sock).unwrap();
        state_sub
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        assert_eq!(read_presentation(&mut state_sub), ClusterPresentation::Idle);

        let initial_geom = SlotGeometry::from_logical_and_scale(640, 480, 200);
        let report_wire = encode_shell_report(&ShellReport::SlotGeometry {
            geometry: initial_geom.clone(),
        })
        .unwrap();
        state_sub.write_all(&report_wire).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;

        // App requests up to 2048x1536 JPEG @ 30fps -> Cluster locks to exact 1280x960 @ 2.0x DPR!
        let mut app = std::os::unix::net::UnixStream::connect(&host_sock).unwrap();
        app.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        send_app_control(
            &mut app,
            &HostRequest::OpenSession {
                widget_id: "org.starship.maps.hires".into(),
                mode: WidgetPayloadMode::FrameStream {
                    max_width: 2048,
                    max_height: 1536,
                    format: FrameFormat::Jpeg,
                    max_fps: 30,
                },
            },
        );
        match recv_app_event(&mut app) {
            HostEvent::Approved {
                session_id: 1,
                mode:
                    WidgetPayloadMode::FrameStream {
                        max_width: 1280,
                        max_height: 960,
                        format: FrameFormat::Jpeg,
                        max_fps: 30,
                    },
                geometry: Some(geom),
                credit_window: DEFAULT_CREDIT_WINDOW,
            } => assert_eq!(geom, initial_geom),
            other => panic!("unexpected Approved event: {other:?}"),
        }

        // Shell resizes slot to 1440x900 (960x600 @ 1.5x DPR) -> App receives Reconfigure!
        let resized_geom = SlotGeometry::from_logical_and_scale(960, 600, 150);
        let resize_wire = encode_shell_report(&ShellReport::SlotGeometry {
            geometry: resized_geom.clone(),
        })
        .unwrap();
        state_sub.write_all(&resize_wire).unwrap();

        match recv_app_event(&mut app) {
            HostEvent::Reconfigure {
                session_id: 1,
                mode:
                    WidgetPayloadMode::FrameStream {
                        max_width: 1440,
                        max_height: 900,
                        format: FrameFormat::Jpeg,
                        max_fps: 30,
                    },
                geometry,
            } => assert_eq!(geometry, resized_geom),
            other => panic!("unexpected Reconfigure event: {other:?}"),
        }

        // In-flight frame at the OLD 1280x960 dimensions during the 500ms resize grace window
        // must still be accepted cleanly without tearing down the session!
        let make_jpeg = |w: u16, h: u16, seq: u64| {
            let mut data = vec![0xff, 0xd8, 0xff, 0xc0, 0x00, 0x0b, 0x08];
            data.extend_from_slice(&h.to_be_bytes());
            data.extend_from_slice(&w.to_be_bytes());
            data.extend_from_slice(&[0x01, 0x01, 0x11, 0x00, 0xff, 0xd9]);
            FramePayload {
                width: u32::from(w),
                height: u32::from(h),
                format: FrameFormat::Jpeg,
                seq,
                data,
            }
        };

        let inflight_old = make_jpeg(1280, 960, 1);
        let body = encode_pixel_frame(1, &inflight_old).unwrap();
        app.write_all(&encode_board_frame(BoardFrameKind::FramePayload, &body).unwrap())
            .unwrap();
        assert_eq!(
            recv_app_event(&mut app),
            HostEvent::Presented { session_id: 1 }
        );
        assert_eq!(
            recv_app_event(&mut app),
            HostEvent::FrameAck {
                session_id: 1,
                seq: 1,
                credits: 1,
            }
        );

        // New frame at resized 1440x900 dimensions also succeeds and receives FrameAck!
        tokio::time::sleep(Duration::from_millis(40)).await;
        let resized_frame = make_jpeg(1440, 900, 2);
        let body2 = encode_pixel_frame(1, &resized_frame).unwrap();
        app.write_all(&encode_board_frame(BoardFrameKind::FramePayload, &body2).unwrap())
            .unwrap();
        assert_eq!(
            recv_app_event(&mut app),
            HostEvent::FrameAck {
                session_id: 1,
                seq: 2,
                credits: 1,
            }
        );

        sup_task.abort();
        host_task.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn frame_ack_waits_for_shell_frame_presented_when_capable_with_fallback() {
        use starship_protocol::widget_ipc::encode_shell_report;

        let tmp = tempfile::tempdir().unwrap();
        let board_ep = BoardEndpoint::Unix(tmp.path().join(WIDGET_BOARD_SOCKET));
        let host_sock = tmp.path().join("widget-host.sock");
        let state_sock = tmp.path().join("cluster-widget-state.sock");
        let state_listener = bind_cluster_widget_state_socket(&state_sock, false).unwrap();

        let sup_task = tokio::spawn(run_cluster_widget_supervisor(
            board_ep.clone(),
            Some(state_listener),
            false,
        ));
        let host_task = tokio::spawn(run_infotainment_widget_host(
            host_sock.clone(),
            Some(board_ep.clone()),
            false,
        ));

        for _ in 0..50 {
            if host_sock.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // Shell connects and signals FramePresented capability via seq == 0.
        let mut state_sub = std::os::unix::net::UnixStream::connect(&state_sock).unwrap();
        state_sub
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        assert_eq!(read_presentation(&mut state_sub), ClusterPresentation::Idle);
        let ready_wire = encode_shell_report(&ShellReport::FramePresented { seq: 0 }).unwrap();
        state_sub.write_all(&ready_wire).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;

        let mode = WidgetPayloadMode::FrameStream {
            max_width: 32,
            max_height: 16,
            format: FrameFormat::Rgba8888,
            max_fps: 15,
        };
        let mut app = std::os::unix::net::UnixStream::connect(&host_sock).unwrap();
        app.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        send_app_control(
            &mut app,
            &HostRequest::OpenSession {
                widget_id: "org.starship.maps.paced".into(),
                mode,
            },
        );
        assert!(matches!(
            recv_app_event(&mut app),
            HostEvent::Approved {
                session_id: 1,
                credit_window: DEFAULT_CREDIT_WINDOW,
                ..
            }
        ));

        // Send frame seq = 1. Presented arrives immediately, FrameAck must be held!
        let frame1 = FramePayload {
            width: 16,
            height: 8,
            format: FrameFormat::Rgba8888,
            seq: 1,
            data: vec![0x33; 16 * 8 * 4],
        };
        let body1 = encode_pixel_frame(1, &frame1).unwrap();
        app.write_all(&encode_board_frame(BoardFrameKind::FramePayload, &body1).unwrap())
            .unwrap();
        assert_eq!(
            recv_app_event(&mut app),
            HostEvent::Presented { session_id: 1 }
        );
        assert!(matches!(
            read_presentation(&mut state_sub),
            ClusterPresentation::Frame { frame, .. } if frame.seq == 1
        ));

        // Confirm FrameAck is NOT emitted before FramePresented { seq: 1 } (well under 200ms fallback).
        app.set_read_timeout(Some(Duration::from_millis(80)))
            .unwrap();
        let mut probe = [0u8; 4];
        let err = app.read_exact(&mut probe).unwrap_err();
        assert!(
            matches!(
                err.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ),
            "expected FrameAck to be held until FramePresented, got: {err:?}"
        );

        // Now shell reports FramePresented { seq: 1 } -> FrameAck arrives immediately!
        app.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let presented_wire = encode_shell_report(&ShellReport::FramePresented { seq: 1 }).unwrap();
        state_sub.write_all(&presented_wire).unwrap();
        assert_eq!(
            recv_app_event(&mut app),
            HostEvent::FrameAck {
                session_id: 1,
                seq: 1,
                credits: 1,
            }
        );

        // Send frame seq = 2 without FramePresented -> fallback timer emits FrameAck so credits never stall.
        let frame2 = FramePayload {
            width: 16,
            height: 8,
            format: FrameFormat::Rgba8888,
            seq: 2,
            data: vec![0x44; 16 * 8 * 4],
        };
        let body2 = encode_pixel_frame(1, &frame2).unwrap();
        app.write_all(&encode_board_frame(BoardFrameKind::FramePayload, &body2).unwrap())
            .unwrap();
        assert!(matches!(
            read_presentation(&mut state_sub),
            ClusterPresentation::Frame { frame, .. } if frame.seq == 2
        ));
        assert_eq!(
            recv_app_event(&mut app),
            HostEvent::FrameAck {
                session_id: 1,
                seq: 2,
                credits: 1,
            }
        );

        sup_task.abort();
        host_task.abort();
    }
}
