//! Real `usbmuxd` v1 binary/plist client and Starship iOS Companion App tunnel.

use crate::state::{now_unix_ms, CompanionCommand, SharedPhoneState};
use starship_protocol::{
    companion_proto::{
        checked_length, decode_frame, encode_frame, plist_get_i64, plist_get_string,
        usbmux_connect_plist, usbmux_decode_header, usbmux_encode_plist, usbmux_listen_plist,
        CarToPhone, PhoneToCar, COMPANION_PROTOCOL_VERSION, COMPANION_TCP_PORT, USBMUX_HEADER_LEN,
    },
    phone_ipc::{AuthHandoffResult, AuthHandoffStatus, NavigationHandoff, PhoneBattery},
};
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    sync::{broadcast, mpsc, oneshot},
    time::{interval, MissedTickBehavior},
};

const RECONNECT_DELAY: Duration = Duration::from_millis(500);
const AUTH_TIMEOUT: Duration = Duration::from_secs(30);

static NEXT_HANDOFF_ID: AtomicU64 = AtomicU64::new(1);

pub fn default_socket_path() -> PathBuf {
    Path::new("/var/run/usbmuxd").to_path_buf()
}

pub fn parse_socket_address(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("UNIX:")
        .or_else(|| trimmed.strip_prefix("unix:"))
        .unwrap_or(trimmed);
    PathBuf::from(stripped)
}

enum DeviceEvent {
    Attached(u32),
    Detached(u32),
    WatcherLost,
}

struct PendingAuth {
    app_id: String,
    provider: String,
    created_at: Instant,
    reply: oneshot::Sender<AuthHandoffResult>,
}

async fn read_usbmux_plist(stream: &mut UnixStream) -> io::Result<String> {
    let mut hdr = [0u8; USBMUX_HEADER_LEN];
    stream.read_exact(&mut hdr).await?;
    let (payload_len, _, _, _) = usbmux_decode_header(hdr)?;
    let mut body = vec![0u8; payload_len];
    stream.read_exact(&mut body).await?;
    String::from_utf8(body).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

async fn read_companion_frame(stream: &mut UnixStream) -> io::Result<Option<PhoneToCar>> {
    let mut hdr = [0u8; 4];
    match stream.read_exact(&mut hdr).await {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err),
    }
    let len = checked_length(u32::from_be_bytes(hdr))?;
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).await?;
    Ok(Some(decode_frame(&body)?))
}

async fn write_companion_frame(stream: &mut UnixStream, msg: &CarToPhone) -> io::Result<()> {
    let frame = encode_frame(msg)?;
    stream.write_all(&frame).await
}

async fn watcher_loop(socket_path: PathBuf, tx: mpsc::Sender<DeviceEvent>) {
    loop {
        let Ok(mut stream) = UnixStream::connect(&socket_path).await else {
            tokio::time::sleep(RECONNECT_DELAY).await;
            continue;
        };

        let listen_pkt = usbmux_encode_plist(1, &usbmux_listen_plist());
        if stream.write_all(&listen_pkt).await.is_err() {
            tokio::time::sleep(RECONNECT_DELAY).await;
            continue;
        }
        let Ok(ack_xml) = read_usbmux_plist(&mut stream).await else {
            tokio::time::sleep(RECONNECT_DELAY).await;
            continue;
        };
        if plist_get_string(&ack_xml, "MessageType").as_deref() != Some("Result")
            || plist_get_i64(&ack_xml, "Number") != Some(0)
        {
            tokio::time::sleep(RECONNECT_DELAY).await;
            continue;
        }

        loop {
            match read_usbmux_plist(&mut stream).await {
                Ok(xml) => match plist_get_string(&xml, "MessageType").as_deref() {
                    Some("Attached") => {
                        if let Some(id) = plist_get_i64(&xml, "DeviceID") {
                            if tx.send(DeviceEvent::Attached(id as u32)).await.is_err() {
                                return;
                            }
                        }
                    }
                    Some("Detached") => {
                        if let Some(id) = plist_get_i64(&xml, "DeviceID") {
                            if tx.send(DeviceEvent::Detached(id as u32)).await.is_err() {
                                return;
                            }
                        }
                    }
                    _ => {}
                },
                Err(_) => {
                    let _ = tx.send(DeviceEvent::WatcherLost).await;
                    break;
                }
            }
        }
        tokio::time::sleep(RECONNECT_DELAY).await;
    }
}

async fn connect_companion_tunnel(socket_path: &Path, device_id: u32) -> io::Result<UnixStream> {
    let mut stream = UnixStream::connect(socket_path).await?;
    let pkt = usbmux_encode_plist(2, &usbmux_connect_plist(device_id, COMPANION_TCP_PORT));
    stream.write_all(&pkt).await?;
    let ack = read_usbmux_plist(&mut stream).await?;
    if plist_get_string(&ack, "MessageType").as_deref() == Some("Result")
        && plist_get_i64(&ack, "Number") == Some(0)
    {
        Ok(stream)
    } else {
        Err(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            "usbmuxd Connect refused",
        ))
    }
}

fn reply_auth_unavailable(cmd: CompanionCommand, reason: &str) {
    let CompanionCommand::RequestAuthHandoff {
        request_id,
        app_id,
        provider,
        auth_url,
        reply,
        ..
    } = cmd;
    let (status, detail) = if !auth_url.starts_with("https://") {
        (
            AuthHandoffStatus::Denied,
            "auth_url must use https://".to_owned(),
        )
    } else {
        (AuthHandoffStatus::Unavailable, reason.to_owned())
    };
    let _ = reply.send(AuthHandoffResult {
        request_id,
        app_id,
        provider,
        status,
        access_token: None,
        expires_in_secs: None,
        detail,
    });
}

/// Runs the real `usbmuxd` device watcher + Starship iOS companion tunnel manager.
pub async fn run(
    socket_path: PathBuf,
    maps_app_id: String,
    shared: SharedPhoneState,
    nav_handoff_tx: broadcast::Sender<NavigationHandoff>,
    mut cmd_rx: mpsc::Receiver<CompanionCommand>,
) {
    let (ev_tx, mut ev_rx) = mpsc::channel::<DeviceEvent>(16);
    let watcher = tokio::spawn(watcher_loop(socket_path.clone(), ev_tx));

    let mut attached_device: Option<u32> = None;
    let mut retry_tick = interval(RECONNECT_DELAY);
    retry_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);

    loop {
        if let Some(device_id) = attached_device {
            if let Ok(mut tunnel) = connect_companion_tunnel(&socket_path, device_id).await {
                let welcome = CarToPhone::Welcome {
                    car_name: "Starship Infotainment".to_owned(),
                    maps_app_id: maps_app_id.clone(),
                    protocol_version: COMPANION_PROTOCOL_VERSION,
                };
                if write_companion_frame(&mut tunnel, &welcome).await.is_ok() {
                    run_active_session(
                        device_id,
                        &mut tunnel,
                        &maps_app_id,
                        &shared,
                        &nav_handoff_tx,
                        &mut ev_rx,
                        &mut cmd_rx,
                        &mut attached_device,
                    )
                    .await;
                }
                shared.update(|state| {
                    state.transports.usb_companion = false;
                    state.paired = state.transports.ble_connected;
                    if !state.paired {
                        state.device_name = None;
                    }
                });
            }
        }

        tokio::select! {
            maybe_ev = ev_rx.recv() => {
                match maybe_ev {
                    Some(DeviceEvent::Attached(id)) => {
                        attached_device = Some(id);
                    }
                    Some(DeviceEvent::Detached(id)) => {
                        if attached_device == Some(id) {
                            attached_device = None;
                        }
                    }
                    Some(DeviceEvent::WatcherLost) => {
                        attached_device = None;
                    }
                    None => break,
                }
            }
            maybe_cmd = cmd_rx.recv() => {
                match maybe_cmd {
                    Some(cmd) => reply_auth_unavailable(
                        cmd,
                        "iPhone companion app is not connected over USB",
                    ),
                    None => break,
                }
            }
            _ = retry_tick.tick() => {}
        }
    }

    watcher.abort();
}

#[allow(clippy::too_many_arguments)]
async fn run_active_session(
    device_id: u32,
    tunnel: &mut UnixStream,
    maps_app_id: &str,
    shared: &SharedPhoneState,
    nav_handoff_tx: &broadcast::Sender<NavigationHandoff>,
    ev_rx: &mut mpsc::Receiver<DeviceEvent>,
    cmd_rx: &mut mpsc::Receiver<CompanionCommand>,
    attached_device: &mut Option<u32>,
) {
    shared.update(|state| {
        state.transports.usb_companion = true;
        state.paired = true;
    });

    let mut pending_auth: HashMap<u64, PendingAuth> = HashMap::new();
    let mut maintenance_tick = interval(Duration::from_secs(1));
    maintenance_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            frame = read_companion_frame(tunnel) => {
                match frame {
                    Ok(Some(PhoneToCar::Hello {
                        device_name,
                        battery_percent,
                        charging,
                        ..
                    })) => {
                        shared.update(|state| {
                            state.paired = true;
                            state.transports.usb_companion = true;
                            if !device_name.trim().is_empty() {
                                state.device_name = Some(device_name.clone());
                            }
                            if let Some(pct) = battery_percent {
                                state.battery = Some(PhoneBattery {
                                    percent: pct.min(100),
                                    charging: charging.unwrap_or(true),
                                });
                            }
                        });
                    }
                    Ok(Some(PhoneToCar::NavigationHandoff {
                        lat,
                        lon,
                        label,
                        raw_url,
                    })) => {
                        let handoff = NavigationHandoff {
                            handoff_id: NEXT_HANDOFF_ID.fetch_add(1, Ordering::Relaxed),
                            target_app_id: maps_app_id.to_owned(),
                            lat,
                            lon,
                            label,
                            raw_url,
                            timestamp_ms: now_unix_ms(),
                        };
                        shared.update(|state| {
                            state.last_navigation_handoff = Some(handoff.clone());
                        });
                        let _ = nav_handoff_tx.send(handoff);
                    }
                    Ok(Some(PhoneToCar::AuthHandoffResponse {
                        request_id,
                        status,
                        access_token,
                        expires_in_secs,
                        detail,
                    })) => {
                        if let Some(pending) = pending_auth.remove(&request_id) {
                            let _ = pending.reply.send(AuthHandoffResult {
                                request_id,
                                app_id: pending.app_id,
                                provider: pending.provider,
                                status,
                                access_token,
                                expires_in_secs,
                                detail,
                            });
                        }
                    }
                    Ok(Some(PhoneToCar::BatteryUpdate { percent, charging })) => {
                        shared.update(|state| {
                            state.battery = Some(PhoneBattery {
                                percent: percent.min(100),
                                charging,
                            });
                        });
                    }
                    Ok(Some(PhoneToCar::Heartbeat)) => {}
                    Ok(None) | Err(_) => break,
                }
            }
            maybe_cmd = cmd_rx.recv() => {
                let Some(CompanionCommand::RequestAuthHandoff {
                    request_id,
                    app_id,
                    provider,
                    scopes,
                    auth_url,
                    reply,
                }) = maybe_cmd else {
                    break;
                };
                if !auth_url.starts_with("https://") {
                    let _ = reply.send(AuthHandoffResult {
                        request_id,
                        app_id,
                        provider,
                        status: AuthHandoffStatus::Denied,
                        access_token: None,
                        expires_in_secs: None,
                        detail: "auth_url must use https://".to_owned(),
                    });
                    continue;
                }
                let msg = CarToPhone::AuthHandoffRequest {
                    request_id,
                    app_id: app_id.clone(),
                    provider: provider.clone(),
                    scopes,
                    auth_url,
                };
                if write_companion_frame(tunnel, &msg).await.is_err() {
                    let _ = reply.send(AuthHandoffResult {
                        request_id,
                        app_id,
                        provider,
                        status: AuthHandoffStatus::Unavailable,
                        access_token: None,
                        expires_in_secs: None,
                        detail: "USB companion tunnel write failed".to_owned(),
                    });
                    break;
                }
                pending_auth.insert(
                    request_id,
                    PendingAuth {
                        app_id,
                        provider,
                        created_at: Instant::now(),
                        reply,
                    },
                );
            }
            maybe_ev = ev_rx.recv() => {
                match maybe_ev {
                    Some(DeviceEvent::Detached(id)) if id == device_id => {
                        *attached_device = None;
                        break;
                    }
                    Some(DeviceEvent::WatcherLost) => {
                        *attached_device = None;
                        break;
                    }
                    Some(DeviceEvent::Attached(id)) => {
                        *attached_device = Some(id);
                    }
                    Some(DeviceEvent::Detached(_)) => {}
                    None => break,
                }
            }
            _ = maintenance_tick.tick() => {
                let expired_ids: Vec<u64> = pending_auth
                    .iter()
                    .filter(|(_, p)| p.created_at.elapsed() > AUTH_TIMEOUT)
                    .map(|(&id, _)| id)
                    .collect();
                for id in expired_ids {
                    if let Some(pending) = pending_auth.remove(&id) {
                        let _ = pending.reply.send(AuthHandoffResult {
                            request_id: id,
                            app_id: pending.app_id,
                            provider: pending.provider,
                            status: AuthHandoffStatus::Expired,
                            access_token: None,
                            expires_in_secs: None,
                            detail: "iPhone auth approval timed out".to_owned(),
                        });
                    }
                }
            }
        }
    }

    for (request_id, pending) in pending_auth {
        let _ = pending.reply.send(AuthHandoffResult {
            request_id,
            app_id: pending.app_id,
            provider: pending.provider,
            status: AuthHandoffStatus::Unavailable,
            access_token: None,
            expires_in_secs: None,
            detail: "iPhone USB companion disconnected".to_owned(),
        });
    }
}
