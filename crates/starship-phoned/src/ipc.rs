//! Local Unix socket listeners serving `phone_ipc` and `location_ipc`.

use crate::state::{BluezCommand, CompanionCommand, LocationHandles, PhoneHandles};
use anyhow::{bail, Context, Result};
use starship_protocol::{location_ipc, phone_ipc};
use std::{
    fs, io,
    os::unix::fs::{FileTypeExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    sync::{broadcast, oneshot, Semaphore},
    time::{interval_at, timeout, Instant, MissedTickBehavior},
};

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(1);
const IO_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_CLIENTS: usize = 32;

pub struct SocketListener {
    path: PathBuf,
    listener: UnixListener,
    permits: Arc<Semaphore>,
}

impl SocketListener {
    pub fn bind(path: &Path, mode: u32) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("create parent dir {}", parent.display()))?;
            }
        }
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_socket() => {
                fs::remove_file(path)
                    .with_context(|| format!("remove stale socket {}", path.display()))?;
            }
            Ok(_) => bail!("refusing to replace non-socket {}", path.display()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        let listener =
            UnixListener::bind(path).with_context(|| format!("bind {}", path.display()))?;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .with_context(|| format!("chmod {}", path.display()))?;
        Ok(Self {
            path: path.to_owned(),
            listener,
            permits: Arc::new(Semaphore::new(MAX_CLIENTS)),
        })
    }

    pub async fn serve_phone(self, handles: PhoneHandles) -> Result<()> {
        loop {
            let (stream, _) = self.listener.accept().await?;
            let Ok(permit) = Arc::clone(&self.permits).try_acquire_owned() else {
                continue;
            };
            let h = handles.clone();
            tokio::spawn(async move {
                let _permit = permit;
                let _ = handle_phone_client(stream, h).await;
            });
        }
    }

    pub async fn serve_location(self, handles: LocationHandles) -> Result<()> {
        loop {
            let (stream, _) = self.listener.accept().await?;
            let Ok(permit) = Arc::clone(&self.permits).try_acquire_owned() else {
                continue;
            };
            let h = handles.clone();
            tokio::spawn(async move {
                let _permit = permit;
                let _ = handle_location_client(stream, h).await;
            });
        }
    }
}

impl Drop for SocketListener {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

async fn read_phone_request(stream: &mut UnixStream) -> io::Result<Option<phone_ipc::Request>> {
    let mut header = [0u8; 4];
    match stream.read_exact(&mut header).await {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err),
    }
    let len = phone_ipc::checked_length(u32::from_be_bytes(header))?;
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).await?;
    Ok(Some(phone_ipc::decode(&body)?))
}

async fn write_phone_response(
    stream: &mut UnixStream,
    resp: &phone_ipc::Response,
) -> io::Result<()> {
    let frame = phone_ipc::encode(resp)?;
    timeout(IO_TIMEOUT, stream.write_all(&frame))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "phone ipc write timeout"))??;
    Ok(())
}

async fn handle_phone_client(mut stream: UnixStream, handles: PhoneHandles) -> io::Result<()> {
    let Some(first_req) = timeout(IO_TIMEOUT, read_phone_request(&mut stream))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "phone ipc read timeout"))??
    else {
        return Ok(());
    };

    match first_req {
        phone_ipc::Request::Subscribe => {
            let mut state_rx = handles.state_rx.clone();
            let mut nav_rx = handles.nav_handoff_tx.subscribe();
            let initial = state_rx.borrow_and_update().clone();
            write_phone_response(&mut stream, &phone_ipc::Response::State { state: initial })
                .await?;

            let mut hb = interval_at(Instant::now() + HEARTBEAT_INTERVAL, HEARTBEAT_INTERVAL);
            hb.set_missed_tick_behavior(MissedTickBehavior::Skip);

            loop {
                tokio::select! {
                    changed = state_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        let next = state_rx.borrow_and_update().clone();
                        write_phone_response(&mut stream, &phone_ipc::Response::State { state: next }).await?;
                    }
                    nav = nav_rx.recv() => {
                        match nav {
                            Ok(handoff) => {
                                write_phone_response(
                                    &mut stream,
                                    &phone_ipc::Response::NavigationHandoff { handoff },
                                ).await?;
                            }
                            Err(broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                    _ = hb.tick() => {
                        write_phone_response(&mut stream, &phone_ipc::Response::Heartbeat).await?;
                    }
                    maybe_req = read_phone_request(&mut stream) => {
                        let Some(req) = maybe_req? else {
                            break;
                        };
                        let resp = dispatch_phone_request(req, &handles).await;
                        write_phone_response(&mut stream, &resp).await?;
                    }
                }
            }
        }
        other => {
            let resp = dispatch_phone_request(other, &handles).await;
            write_phone_response(&mut stream, &resp).await?;
        }
    }
    Ok(())
}

async fn dispatch_phone_request(
    req: phone_ipc::Request,
    handles: &PhoneHandles,
) -> phone_ipc::Response {
    match req {
        phone_ipc::Request::GetState | phone_ipc::Request::Subscribe => {
            let state = handles.state_rx.borrow().clone();
            phone_ipc::Response::State { state }
        }
        phone_ipc::Request::MediaControl { command } => {
            let (tx, rx) = oneshot::channel();
            if handles
                .bluez_cmd_tx
                .send(BluezCommand::MediaControl { command, reply: tx })
                .await
                .is_err()
            {
                return phone_ipc::Response::Ack {
                    ok: false,
                    detail: "Bluetooth backend unavailable".to_owned(),
                };
            }
            match rx.await {
                Ok((ok, detail)) => phone_ipc::Response::Ack { ok, detail },
                Err(_) => phone_ipc::Response::Ack {
                    ok: false,
                    detail: "Bluetooth backend dropped reply".to_owned(),
                },
            }
        }
        phone_ipc::Request::ActOnNotification { uid, action } => {
            let (tx, rx) = oneshot::channel();
            if handles
                .bluez_cmd_tx
                .send(BluezCommand::ActOnNotification {
                    uid,
                    action,
                    reply: tx,
                })
                .await
                .is_err()
            {
                return phone_ipc::Response::Ack {
                    ok: false,
                    detail: "Bluetooth backend unavailable".to_owned(),
                };
            }
            match rx.await {
                Ok((ok, detail)) => phone_ipc::Response::Ack { ok, detail },
                Err(_) => phone_ipc::Response::Ack {
                    ok: false,
                    detail: "Bluetooth backend dropped reply".to_owned(),
                },
            }
        }
        phone_ipc::Request::RequestAuthHandoff {
            request_id,
            app_id,
            provider,
            scopes,
            auth_url,
        } => {
            let (tx, rx) = oneshot::channel();
            if handles
                .companion_cmd_tx
                .send(CompanionCommand::RequestAuthHandoff {
                    request_id,
                    app_id: app_id.clone(),
                    provider: provider.clone(),
                    scopes,
                    auth_url,
                    reply: tx,
                })
                .await
                .is_err()
            {
                return phone_ipc::Response::AuthHandoff {
                    result: phone_ipc::AuthHandoffResult {
                        request_id,
                        app_id,
                        provider,
                        status: phone_ipc::AuthHandoffStatus::Unavailable,
                        access_token: None,
                        expires_in_secs: None,
                        detail: "USB companion backend unavailable".to_owned(),
                    },
                };
            }
            match rx.await {
                Ok(result) => phone_ipc::Response::AuthHandoff { result },
                Err(_) => phone_ipc::Response::AuthHandoff {
                    result: phone_ipc::AuthHandoffResult {
                        request_id,
                        app_id,
                        provider,
                        status: phone_ipc::AuthHandoffStatus::Unavailable,
                        access_token: None,
                        expires_in_secs: None,
                        detail: "USB companion backend dropped auth reply".to_owned(),
                    },
                },
            }
        }
    }
}

async fn read_location_request(
    stream: &mut UnixStream,
) -> io::Result<Option<location_ipc::Request>> {
    let mut header = [0u8; 4];
    match stream.read_exact(&mut header).await {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err),
    }
    let len = location_ipc::checked_length(u32::from_be_bytes(header))?;
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).await?;
    Ok(Some(location_ipc::decode(&body)?))
}

async fn write_location_response(
    stream: &mut UnixStream,
    resp: &location_ipc::Response,
) -> io::Result<()> {
    let frame = location_ipc::encode(resp)?;
    timeout(IO_TIMEOUT, stream.write_all(&frame))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "location ipc write timeout"))??;
    Ok(())
}

async fn handle_location_client(
    mut stream: UnixStream,
    handles: LocationHandles,
) -> io::Result<()> {
    let Some(first_req) = timeout(IO_TIMEOUT, read_location_request(&mut stream))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "location ipc read timeout"))??
    else {
        return Ok(());
    };

    match first_req {
        location_ipc::Request::Subscribe => {
            let mut state_rx = handles.state_rx.clone();
            let initial = state_rx.borrow_and_update().clone();
            write_location_response(
                &mut stream,
                &location_ipc::Response::State { state: initial },
            )
            .await?;

            let mut hb = interval_at(Instant::now() + HEARTBEAT_INTERVAL, HEARTBEAT_INTERVAL);
            hb.set_missed_tick_behavior(MissedTickBehavior::Skip);

            loop {
                tokio::select! {
                    changed = state_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        let next = state_rx.borrow_and_update().clone();
                        write_location_response(
                            &mut stream,
                            &location_ipc::Response::State { state: next },
                        ).await?;
                    }
                    _ = hb.tick() => {
                        write_location_response(&mut stream, &location_ipc::Response::Heartbeat).await?;
                    }
                    maybe_req = read_location_request(&mut stream) => {
                        let Some(req) = maybe_req? else {
                            break;
                        };
                        let resp = dispatch_location_request(req, &handles);
                        write_location_response(&mut stream, &resp).await?;
                    }
                }
            }
        }
        other => {
            let resp = dispatch_location_request(other, &handles);
            write_location_response(&mut stream, &resp).await?;
        }
    }
    Ok(())
}

fn dispatch_location_request(
    req: location_ipc::Request,
    handles: &LocationHandles,
) -> location_ipc::Response {
    match req {
        location_ipc::Request::GetState | location_ipc::Request::Subscribe => {
            let state = handles.state_rx.borrow().clone();
            location_ipc::Response::State { state }
        }
    }
}
