use crate::{
    outbound,
    policy::{Board, Grant, Policy, ReadGrant},
};
use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use starship_protocol::vehicle_ipc::{
    checked_length, decode, encode, Action, CommandStatus, Request, Response, State,
};
use std::{
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    sync::{watch, Semaphore},
    time::{interval_at, sleep, timeout, Instant, MissedTickBehavior},
};

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(1);
const FEED_TIMEOUT: Duration = Duration::from_secs(3);
const IO_TIMEOUT: Duration = Duration::from_secs(1);
const RETRY_INTERVAL: Duration = Duration::from_millis(250);
const MAX_CLIENTS: usize = 32;

#[derive(Clone)]
pub enum Audience {
    Local(outbound::Queue),
    Relay(Option<PathBuf>),
    Board(outbound::Queue),
}

pub struct Listener {
    path: PathBuf,
    socket: UnixListener,
}

impl Listener {
    pub fn bind(path: &Path, mode: u32) -> Result<Self> {
        let socket = UnixListener::bind(path)
            .with_context(|| format!("bind vehicle socket {}", path.display()))?;
        let listener = Self {
            path: path.to_owned(),
            socket,
        };
        // Directory access and the peer UID policy control who can use the socket.
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .with_context(|| format!("set vehicle socket permissions for {}", path.display()))?;
        Ok(listener)
    }

    pub async fn serve(
        &self,
        state: watch::Receiver<State>,
        policy: &Arc<Policy>,
        audience: Audience,
    ) -> Result<()> {
        let slots = Arc::new(Semaphore::new(MAX_CLIENTS));
        loop {
            let (stream, _) = self.socket.accept().await?;
            let Ok(uid) = stream.peer_cred().map(|cred| cred.uid()) else {
                continue;
            };
            if grant(policy, &audience, uid).is_none() {
                continue;
            }
            let Ok(slot) = slots.clone().try_acquire_owned() else {
                continue;
            };
            let (policy, state, audience) = (policy.clone(), state.clone(), audience.clone());
            tokio::spawn(async move {
                let _slot = slot;
                if let Some(grant) = grant(&policy, &audience, uid) {
                    let _ = serve_request(stream, state, grant, &policy, audience).await;
                }
            });
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn grant<'a>(policy: &'a Policy, audience: &Audience, uid: u32) -> Option<&'a Grant> {
    match audience {
        Audience::Local(_) | Audience::Relay(_) => policy.local.get(&uid),
        Audience::Board(_) => policy
            .board
            .as_ref()
            .filter(|board| board.uid == uid)
            .map(|board| &board.grant),
    }
}

async fn serve_request(
    mut stream: UnixStream,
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
                    Audience::Relay(Some(path)) => match policy.board.as_ref() {
                        Some(board) if board.grant.permits(&action) => {
                            forward_command(&path, board.uid, id, action).await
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
    mut stream: UnixStream,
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

pub async fn receive_feed(path: &Path, board: &Board, state: &watch::Sender<State>) -> Result<()> {
    let Some(grant) = &board.grant.read else {
        return std::future::pending().await;
    };
    loop {
        let _ = receive_subscription(path, board.uid, grant, state).await;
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
    path: &Path,
    uid: u32,
    grant: &ReadGrant,
    state: &watch::Sender<State>,
) -> io::Result<()> {
    let mut stream = timeout(IO_TIMEOUT, connect(path, uid, &Request::Subscribe)).await??;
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

async fn forward_command(path: &Path, uid: u32, id: u64, action: Action) -> CommandStatus {
    let exchange = async {
        let mut stream = connect(path, uid, &Request::Command { id, action }).await?;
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

async fn connect(path: &Path, uid: u32, request: &Request) -> io::Result<UnixStream> {
    let mut stream = UnixStream::connect(path).await?;
    if stream.peer_cred()?.uid() != uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unexpected vehicle peer UID",
        ));
    }
    stream.write_all(&encode(request)?).await?;
    Ok(stream)
}

async fn read_frame<T: DeserializeOwned>(stream: &mut UnixStream) -> io::Result<T> {
    let mut payload = vec![0; checked_length(stream.read_u32().await?)?];
    stream.read_exact(&mut payload).await?;
    decode(&payload)
}

async fn write_response(stream: &mut UnixStream, response: &Response) -> io::Result<()> {
    timeout(IO_TIMEOUT, stream.write_all(&encode(response)?)).await?
}
