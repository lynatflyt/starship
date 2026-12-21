use crate::{
    outbound,
    policy::{Board, Grant, Policy, ReadGrant},
};
use anyhow::{bail, ensure, Context, Result};
use serde::de::DeserializeOwned;
use starship_protocol::vehicle_ipc::{
    checked_length, decode, encode, Action, CommandStatus, Request, Response, State,
};
use std::{
    ffi::OsStr,
    fs, io,
    net::SocketAddr,
    os::unix::{
        fs::{FileTypeExt, PermissionsExt},
        io::AsRawFd,
    },
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    task::{Context as TaskContext, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::{TcpListener, TcpStream, UnixListener, UnixStream},
    sync::{watch, Semaphore},
    time::{interval_at, sleep, timeout, Instant, MissedTickBehavior},
};

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(1);
const FEED_TIMEOUT: Duration = Duration::from_secs(3);
const IO_TIMEOUT: Duration = Duration::from_secs(2);
const RETRY_INTERVAL: Duration = Duration::from_millis(250);
const BIND_RETRY_WINDOW: Duration = Duration::from_secs(10);
const MAX_CLIENTS: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Endpoint {
    Unix(PathBuf),
    Tcp(SocketAddr),
}

impl Endpoint {
    pub fn parse(raw: &OsStr) -> Result<Self> {
        if let Some(s) = raw.to_str() {
            if let Some(addr) = s.strip_prefix("tcp://") {
                let parsed: SocketAddr = addr
                    .parse()
                    .with_context(|| format!("invalid tcp vehicle endpoint {s}"))?;
                return Ok(Self::Tcp(parsed));
            }
        }
        Ok(Self::Unix(PathBuf::from(raw)))
    }
}

#[derive(Clone)]
pub enum Audience {
    Local(outbound::Queue),
    Relay(Option<Endpoint>),
    Board(outbound::Queue),
}

#[derive(Clone, Copy)]
enum Peer {
    Uid(u32),
    TcpBoard,
}

enum Stream {
    Unix(UnixStream),
    Tcp(TcpStream),
}

impl AsyncRead for Stream {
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

impl AsyncWrite for Stream {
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

enum InnerListener {
    Unix { path: PathBuf, socket: UnixListener },
    Tcp(TcpListener),
}

pub struct Listener {
    inner: InnerListener,
}

impl Listener {
    pub fn bind(path: &Path, mode: u32) -> Result<Self> {
        let socket = match UnixListener::bind(path) {
            Ok(socket) => socket,
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
                remove_stale_socket(path)?;
                UnixListener::bind(path)
                    .with_context(|| format!("bind vehicle socket {}", path.display()))?
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("bind vehicle socket {}", path.display()));
            }
        };
        let listener = Self {
            inner: InnerListener::Unix {
                path: path.to_owned(),
                socket,
            },
        };
        // Directory access and the peer UID policy control who can use the socket.
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .with_context(|| format!("set vehicle socket permissions for {}", path.display()))?;
        Ok(listener)
    }

    pub async fn bind_endpoint(endpoint: &Endpoint, mode: u32) -> Result<Self> {
        match endpoint {
            Endpoint::Unix(path) => Self::bind(path, mode),
            Endpoint::Tcp(addr) => {
                let deadline = Instant::now() + BIND_RETRY_WINDOW;
                loop {
                    match TcpListener::bind(*addr).await {
                        Ok(listener) => {
                            return Ok(Self {
                                inner: InnerListener::Tcp(listener),
                            });
                        }
                        Err(err)
                            if err.kind() == io::ErrorKind::AddrNotAvailable
                                && Instant::now() < deadline =>
                        {
                            sleep(Duration::from_millis(100)).await;
                        }
                        Err(err) => {
                            return Err(err)
                                .with_context(|| format!("bind tcp vehicle endpoint {addr}"));
                        }
                    }
                }
            }
        }
    }

    #[cfg(test)]
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        match &self.inner {
            InnerListener::Tcp(listener) => listener.local_addr(),
            InnerListener::Unix { .. } => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unix listener has no socket address",
            )),
        }
    }

    pub async fn serve(
        &self,
        state: watch::Receiver<State>,
        policy: &Arc<Policy>,
        audience: Audience,
    ) -> Result<()> {
        let slots = Arc::new(Semaphore::new(MAX_CLIENTS));
        loop {
            let (stream, peer) = match &self.inner {
                InnerListener::Unix { socket, .. } => {
                    let (stream, _) = socket.accept().await?;
                    let Ok(uid) = stream.peer_cred().map(|cred| cred.uid()) else {
                        continue;
                    };
                    (Stream::Unix(stream), Peer::Uid(uid))
                }
                InnerListener::Tcp(listener) => {
                    let (stream, _) = listener.accept().await?;
                    configure_tcp(&stream);
                    (Stream::Tcp(stream), Peer::TcpBoard)
                }
            };
            if grant(policy, &audience, peer).is_none() {
                continue;
            }
            let Ok(slot) = slots.clone().try_acquire_owned() else {
                continue;
            };
            let (policy, state, audience) = (policy.clone(), state.clone(), audience.clone());
            tokio::spawn(async move {
                let _slot = slot;
                if let Some(grant) = grant(&policy, &audience, peer) {
                    let _ = serve_request(stream, state, grant, &policy, audience).await;
                }
            });
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        if let InnerListener::Unix { path, .. } = &self.inner {
            let _ = fs::remove_file(path);
        }
    }
}

fn remove_stale_socket(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("inspect existing vehicle socket {}", path.display()))?;
    ensure!(
        metadata.file_type().is_socket(),
        "refusing to replace non-socket path {}",
        path.display()
    );
    match std::os::unix::net::UnixStream::connect(path) {
        Ok(_) => bail!("vehicle socket already in use: {}", path.display()),
        Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
            fs::remove_file(path)
                .with_context(|| format!("remove stale vehicle socket {}", path.display()))?;
            Ok(())
        }
        Err(error) => {
            Err(error).with_context(|| format!("probe existing vehicle socket {}", path.display()))
        }
    }
}

fn grant<'a>(policy: &'a Policy, audience: &Audience, peer: Peer) -> Option<&'a Grant> {
    match (audience, peer) {
        (Audience::Local(_) | Audience::Relay(_), Peer::Uid(uid)) => policy.local.get(&uid),
        (Audience::Local(_) | Audience::Relay(_), Peer::TcpBoard) => None,
        (Audience::Board(_), Peer::Uid(uid)) => policy
            .board
            .as_ref()
            .filter(|board| board.uid == uid)
            .map(|board| &board.grant),
        (Audience::Board(_), Peer::TcpBoard) => policy.board.as_ref().map(|board| &board.grant),
    }
}

async fn serve_request(
    mut stream: Stream,
    mut state: watch::Receiver<State>,
    grant: &Grant,
    policy: &Policy,
    audience: Audience,
) -> io::Result<()> {
    let request = timeout(IO_TIMEOUT, read_frame(&mut stream)).await??;
    let response = match request {
        Request::GetState => match &grant.read {
            Some(read) => Response::State {
                state: read.project(&state.borrow()),
            },
            None => Response::Denied,
        },
        Request::Subscribe => match &grant.read {
            Some(read) => return subscribe(stream, &mut state, read).await,
            None => Response::Denied,
        },
        Request::Command { id, action } => {
            let status = if !grant.permits(&action) {
                CommandStatus::Denied
            } else {
                match audience {
                    Audience::Relay(Some(endpoint)) => match policy.board.as_ref() {
                        Some(board) if board.grant.permits(&action) => {
                            forward_command(&endpoint, board.uid, id, action).await
                        }
                        _ => CommandStatus::Denied,
                    },
                    Audience::Relay(None) => CommandStatus::Unavailable,
                    Audience::Local(queue) | Audience::Board(queue) => queue.submit(action).await,
                }
            };
            Response::CommandResult { id, status }
        }
    };
    write_response(&mut stream, &response).await
}

async fn subscribe(
    mut stream: Stream,
    state: &mut watch::Receiver<State>,
    grant: &ReadGrant,
) -> io::Result<()> {
    let mut last = grant.project(&state.borrow_and_update());
    write_response(
        &mut stream,
        &Response::State {
            state: last.clone(),
        },
    )
    .await?;
    let mut heartbeat = interval_at(Instant::now() + HEARTBEAT_INTERVAL, HEARTBEAT_INTERVAL);
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = stream.read_u8() => return Ok(()),
            update = state.changed() => {
                if update.is_err() {
                    return Ok(());
                }
                let next = grant.project(&state.borrow_and_update());
                if next != last {
                    last = next;
                    write_response(&mut stream, &Response::State { state: last.clone() }).await?;
                }
            }
            _ = heartbeat.tick() => write_response(&mut stream, &Response::Heartbeat).await?,
        }
    }
}

pub async fn receive_feed(
    endpoint: &Endpoint,
    board: &Board,
    state: &watch::Sender<State>,
) -> Result<()> {
    let Some(grant) = &board.grant.read else {
        return std::future::pending().await;
    };
    loop {
        let _ = receive_subscription(endpoint, board.uid, grant, state).await;
        state.send_if_modified(|view| {
            if view.cluster_connected {
                *view = State::default();
                true
            } else {
                false
            }
        });
        sleep(RETRY_INTERVAL).await;
    }
}

async fn receive_subscription(
    endpoint: &Endpoint,
    uid: u32,
    grant: &ReadGrant,
    state: &watch::Sender<State>,
) -> io::Result<()> {
    let mut stream = timeout(IO_TIMEOUT, connect(endpoint, uid, &Request::Subscribe)).await??;
    let mut has_snapshot = false;
    loop {
        match timeout(FEED_TIMEOUT, read_frame(&mut stream)).await?? {
            Response::State { state: incoming } => {
                let incoming = grant.import(incoming)?;
                state.send_if_modified(|view| {
                    if *view == incoming {
                        return false;
                    }
                    *view = incoming;
                    true
                });
                has_snapshot = true;
            }
            Response::Heartbeat if has_snapshot => {}
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unexpected vehicle feed message",
                ))
            }
        }
    }
}

async fn forward_command(endpoint: &Endpoint, uid: u32, id: u64, action: Action) -> CommandStatus {
    let exchange = async {
        let mut stream = connect(endpoint, uid, &Request::Command { id, action }).await?;
        read_frame(&mut stream).await
    };
    match timeout(IO_TIMEOUT, exchange).await {
        Ok(Ok(Response::CommandResult {
            id: response,
            status,
        })) if response == id => status,
        _ => CommandStatus::Unavailable,
    }
}

async fn connect(endpoint: &Endpoint, uid: u32, request: &Request) -> io::Result<Stream> {
    let mut stream = match endpoint {
        Endpoint::Unix(path) => {
            let s = UnixStream::connect(path).await?;
            if s.peer_cred()?.uid() != uid {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "unexpected vehicle peer UID",
                ));
            }
            Stream::Unix(s)
        }
        Endpoint::Tcp(addr) => {
            let s = TcpStream::connect(addr).await?;
            configure_tcp(&s);
            Stream::Tcp(s)
        }
    };
    stream.write_all(&encode(request)?).await?;
    Ok(stream)
}

async fn read_frame<T: DeserializeOwned>(stream: &mut Stream) -> io::Result<T> {
    let mut payload = vec![0; checked_length(stream.read_u32().await?)?];
    stream.read_exact(&mut payload).await?;
    decode(&payload)
}

async fn write_response(stream: &mut Stream, response: &Response) -> io::Result<()> {
    timeout(IO_TIMEOUT, stream.write_all(&encode(response)?)).await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use starship_protocol::{
        protostar::{Adapter, Reading, Snapshot, WriteMode},
        vehicle_signals::VehicleSignal,
    };
    use std::{
        collections::BTreeMap, ffi::OsString, os::unix::net::UnixListener as StdUnixListener,
    };

    #[tokio::test]
    async fn bind_replaces_stale_socket_but_rejects_active_or_non_socket() {
        let dir = std::env::temp_dir().join(format!("vehicled-ipc-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let stale = dir.join("stale.sock");
        let bound = StdUnixListener::bind(&stale).unwrap();
        drop(bound);
        let listener = Listener::bind(&stale, 0o660).unwrap();
        assert!(Listener::bind(&stale, 0o660).is_err());
        drop(listener);

        let file = dir.join("regular");
        fs::write(&file, b"keep").unwrap();
        assert!(Listener::bind(&file, 0o660).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"keep");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_tcp_and_unix_endpoints() {
        assert_eq!(
            Endpoint::parse(&OsString::from("tcp://10.42.0.1:9402")).unwrap(),
            Endpoint::Tcp("10.42.0.1:9402".parse().unwrap())
        );
        assert_eq!(
            Endpoint::parse(&OsString::from("/run/starship-vehicle/board.sock")).unwrap(),
            Endpoint::Unix(PathBuf::from("/run/starship-vehicle/board.sock"))
        );
        assert!(Endpoint::parse(&OsString::from("tcp://not-a-valid-addr")).is_err());
    }

    #[tokio::test]
    async fn tcp_board_endpoint_relays_state_commands_and_reconnects() {
        let my_uid = unsafe { libc::geteuid() };
        let signals: std::collections::BTreeSet<String> = VehicleSignal::ALL
            .iter()
            .map(|s| s.name().to_owned())
            .collect();
        let policy_json = json!({
            "local": {
                my_uid.to_string(): {
                    "read": { "signals": signals },
                    "commands": ["set_cabin_temperature"]
                }
            },
            "board": {
                "uid": 0,
                "grant": {
                    "read": { "signals": signals },
                    "commands": ["set_cabin_temperature"]
                }
            }
        });
        let cluster_policy: Arc<Policy> =
            Arc::new(serde_json::from_value(policy_json.clone()).unwrap());
        let radio_policy: Arc<Policy> = Arc::new(serde_json::from_value(policy_json).unwrap());

        let dir = std::env::temp_dir().join(format!("vehicled-tcp-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let local_sock = dir.join("vehicle.sock");

        let board_listener =
            Listener::bind_endpoint(&Endpoint::Tcp("127.0.0.1:0".parse().unwrap()), 0o660)
                .await
                .unwrap();
        let tcp_addr = board_listener.local_addr().unwrap();
        let board_ep = Endpoint::Tcp(tcp_addr);

        let mut initial_signals = BTreeMap::new();
        initial_signals.insert(
            "vehicle.speed".to_owned(),
            Some(Reading::Current(json!(55.0))),
        );
        let cluster_state = State {
            cluster_connected: true,
            adapter_connected: true,
            source_ready: true,
            adapter: Some(starship_protocol::vehicle_ipc::AdapterDetails {
                adapter: Adapter {
                    name: "Sim".into(),
                    profile: "sim.basic".into(),
                    firmware_version: "1.0".into(),
                },
                protocol_version: "1.0".into(),
                write_mode: WriteMode::ListenOnly,
            }),
            signals: initial_signals,
            properties: BTreeMap::new(),
        };
        let (cluster_tx, cluster_rx) = watch::channel(cluster_state);
        let (cluster_queue, mut cluster_cmds) = outbound::channel();
        cluster_cmds.open();

        let cluster_srv = tokio::spawn({
            let policy = cluster_policy.clone();
            let q = cluster_queue.clone();
            async move {
                board_listener
                    .serve(cluster_rx, &policy, Audience::Board(q))
                    .await
            }
        });
        let cmd_handler = tokio::spawn(async move {
            if let Some(cmd) = cluster_cmds.recv().await {
                cmd.dispatch(|_| CommandStatus::Unsupported);
            }
        });

        let (radio_tx, radio_rx) = watch::channel(State::default());
        let local_listener = Listener::bind(&local_sock, 0o660).unwrap();
        let feed_task = tokio::spawn({
            let ep = board_ep.clone();
            let p = radio_policy.clone();
            let tx = radio_tx.clone();
            async move { receive_feed(&ep, p.board.as_ref().unwrap(), &tx).await }
        });
        let local_task = tokio::spawn({
            let ep = board_ep.clone();
            let p = radio_policy.clone();
            let rx = radio_rx.clone();
            async move {
                local_listener
                    .serve(rx, &p, Audience::Relay(Some(ep)))
                    .await
            }
        });

        // Wait until infotainment receives snapshot over TCP
        for _ in 0..40 {
            if radio_rx.borrow().cluster_connected {
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
        assert!(radio_rx.borrow().cluster_connected);

        // Query local vehicle.sock for GetState and Command
        let mut s = Stream::Unix(UnixStream::connect(&local_sock).await.unwrap());
        s.write_all(&encode(&Request::GetState).unwrap())
            .await
            .unwrap();
        let resp: Response = read_frame(&mut s).await.unwrap();
        match resp {
            Response::State { state } => {
                assert!(state.cluster_connected);
                assert!(state.adapter.is_none());
                assert!(state.signals.contains_key("vehicle.speed"));
            }
            other => panic!("unexpected response: {other:?}"),
        }

        let mut s2 = Stream::Unix(UnixStream::connect(&local_sock).await.unwrap());
        s2.write_all(
            &encode(&Request::Command {
                id: 9,
                action: Action::SetCabinTemperature {
                    tenths_celsius: 215,
                },
            })
            .unwrap(),
        )
        .await
        .unwrap();
        let cmd_resp: Response = read_frame(&mut s2).await.unwrap();
        assert!(matches!(
            cmd_resp,
            Response::CommandResult {
                id: 9,
                status: CommandStatus::Unsupported
            }
        ));

        // Simulate cluster disconnect & verify clean reset + reconnect
        cluster_srv.abort();
        drop(cluster_tx);
        for _ in 0..80 {
            if !radio_rx.borrow().cluster_connected {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
        assert!(!radio_rx.borrow().cluster_connected);

        let board_listener2 = Listener::bind_endpoint(&board_ep, 0o660).await.unwrap();
        let (_tx2, rx2) = watch::channel(State::from(&Snapshot::default()));
        let cluster_srv2 = tokio::spawn(async move {
            board_listener2
                .serve(rx2, &cluster_policy, Audience::Board(cluster_queue))
                .await
        });
        for _ in 0..60 {
            if radio_rx.borrow().cluster_connected {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
        assert!(radio_rx.borrow().cluster_connected);

        cluster_srv2.abort();
        cmd_handler.abort();
        feed_task.abort();
        local_task.abort();
        let _ = fs::remove_dir_all(&dir);
    }
}
