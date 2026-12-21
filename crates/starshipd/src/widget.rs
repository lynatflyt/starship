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
    checked_board_frame_length, decode_card_frame, decode_control, decode_pixel_frame,
    encode_board_frame, encode_card_frame, encode_control, encode_pixel_frame, encode_presentation,
    validate_widget_id, BoardControlEvent, BoardControlRequest, BoardFrameKind,
    ClusterPresentation, DenyReason, DropReason, HostEvent, HostRequest, WidgetPayloadMode,
};
use std::{
    collections::VecDeque,
    ffi::OsStr,
    fs, io,
    net::SocketAddr,
    os::{fd::AsRawFd, unix::fs::PermissionsExt},
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    task::{Context as TaskContext, Poll},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::{TcpListener, TcpStream, UnixListener, UnixStream},
    sync::{watch, Mutex, OwnedMutexGuard},
};

use crate::identity;

const WIDGET_START_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_WIDGET_LEASE_TIMEOUT: Duration = Duration::from_secs(5);
const IDLE_CLIENT_TIMEOUT: Duration = Duration::from_secs(10);
const BIND_RETRY_WINDOW: Duration = Duration::from_secs(10);
const SLOT_ACQUIRE_TIMEOUT: Duration = Duration::from_millis(300);
const WATCHDOG_TICK_INTERVAL: Duration = Duration::from_millis(200);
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

/// Sliding-window rate limiter & FPS capper enforced independently on Cluster.
#[derive(Debug)]
struct PayloadRateLimiter {
    min_interval: Duration,
    flood_limit_per_sec: usize,
    last_accepted: Option<Instant>,
    recent_arrivals: VecDeque<Instant>,
}

impl PayloadRateLimiter {
    fn for_mode(mode: WidgetPayloadMode) -> Self {
        match mode {
            WidgetPayloadMode::StructuredCard => Self {
                min_interval: Duration::from_millis(1000 / CARD_MAX_UPDATES_PER_SEC as u64),
                flood_limit_per_sec: CARD_FLOOD_LIMIT_PER_SEC,
                last_accepted: None,
                recent_arrivals: VecDeque::new(),
            },
            WidgetPayloadMode::FrameStream { max_fps, .. } => {
                let fps = u64::from(max_fps.max(1));
                // Allow slight scheduling jitter (90% of nominal frame period).
                let min_ms = (900 / fps).max(1);
                let flood_limit = (usize::from(max_fps) * 3).max(60);
                Self {
                    min_interval: Duration::from_millis(min_ms),
                    flood_limit_per_sec: flood_limit,
                    last_accepted: None,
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
        if let Some(prev) = self.last_accepted {
            if now.saturating_duration_since(prev) < self.min_interval {
                return RateDecision::Throttle;
            }
        }
        self.last_accepted = Some(now);
        RateDecision::Accept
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

struct ActiveClusterSession {
    session_id: u64,
    widget_id: String,
    mode: WidgetPayloadMode,
    started_at: Instant,
    last_lease_activity: Instant,
    presented_sent: bool,
    rate_limiter: PayloadRateLimiter,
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

async fn serve_cluster_widget_state(
    listener: UnixListener,
    rx: watch::Receiver<Arc<ClusterPresentation>>,
) {
    while let Ok((mut stream, _)) = listener.accept().await {
        let mut sub_rx = rx.clone();
        tokio::spawn(async move {
            let initial = Arc::clone(&*sub_rx.borrow_and_update());
            let Ok(wire) = encode_presentation(&initial) else {
                return;
            };
            if stream.write_all(&wire).await.is_err() {
                return;
            }
            while sub_rx.changed().await.is_ok() {
                let next = Arc::clone(&*sub_rx.borrow_and_update());
                let Ok(wire) = encode_presentation(&next) else {
                    continue;
                };
                if stream.write_all(&wire).await.is_err() {
                    break;
                }
            }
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

    struct StateTaskGuard(Option<tokio::task::JoinHandle<()>>);
    impl Drop for StateTaskGuard {
        fn drop(&mut self) {
            if let Some(handle) = self.0.take() {
                handle.abort();
            }
        }
    }
    let _state_task = StateTaskGuard(state_listener.map(|state_listener| {
        tokio::spawn(serve_cluster_widget_state(state_listener, presentation_rx))
    }));

    loop {
        let board_stream = listener.accept().await?;
        let active_slot = Arc::clone(&active_slot);
        let presentation_tx = presentation_tx.clone();
        tokio::spawn(async move {
            if let Err(err) = handle_cluster_board_client(
                board_stream,
                &active_slot,
                &presentation_tx,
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
    lease_timeout: Duration,
) -> Result<()> {
    let (mut board_rd, mut board_wr) = board_stream.into_split();
    let mut board_reader = BoardFrameReader::default();

    let mut active: Option<ActiveClusterSession> = None;
    let mut slot_guard: Option<OwnedMutexGuard<()>> = None;
    let mut idle_since = Instant::now();
    let mut tick = tokio::time::interval(WATCHDOG_TICK_INTERVAL);

    loop {
        tokio::select! {
            _ = tick.tick() => {
                if let Some(session) = active.as_ref() {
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

                                let now = Instant::now();
                                active = Some(ActiveClusterSession {
                                    session_id,
                                    widget_id,
                                    mode,
                                    started_at: now,
                                    last_lease_activity: now,
                                    presented_sent: false,
                                    rate_limiter: PayloadRateLimiter::for_mode(mode),
                                    presentation_tx: presentation_tx.clone(),
                                });
                                send_framed_control(
                                    &mut board_wr,
                                    &BoardControlEvent::Approved { session_id, mode },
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
                        let valid = match parsed {
                            Ok((sid, frame)) if sid == session.session_id => {
                                frame.validate_against_mode(session.mode).map(|()| (sid, frame))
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
                        let now = Instant::now();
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
    let approved_mode = match reply {
        BoardControlEvent::Approved { mode, .. } => mode,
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

    send_framed_control(
        &mut app_wr,
        &HostEvent::Approved {
            session_id,
            mode: approved_mode,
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
                        let valid = decode_pixel_frame(&payload).and_then(|(_, frame)| {
                            frame.validate_against_mode(approved_mode)?;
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
        assert_eq!(limiter.check(t0), RateDecision::Accept);
        // Immediate second frame within 10ms should be throttled (not flooded yet).
        assert_eq!(
            limiter.check(t0 + Duration::from_millis(10)),
            RateDecision::Throttle
        );
        // Frame after 100ms (10 FPS) should be accepted.
        assert_eq!(
            limiter.check(t0 + Duration::from_millis(100)),
            RateDecision::Accept
        );
        // Sustained flood > 60 frames inside 1s triggers Flood.
        let mut saw_flood = false;
        for i in 0..80 {
            if limiter.check(t0 + Duration::from_millis(110 + i)) == RateDecision::Flood {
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
            assert_eq!(
                recv_app_event(&mut app),
                HostEvent::Approved {
                    session_id: 1,
                    mode: WidgetPayloadMode::StructuredCard,
                }
            );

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
            assert_eq!(
                recv_app_event(&mut app),
                HostEvent::Approved {
                    session_id: 2,
                    mode,
                }
            );

            let frame = FramePayload {
                width: 16,
                height: 8,
                format: FrameFormat::Rgba8888,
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
}
