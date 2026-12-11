//! Simulated `usbmuxd` v1 binary/plist daemon + Starship iOS Companion App tunnel.

use crate::{control::AuthPolicy, wire_log::WireLog};
use anyhow::{Context, Result};
use starship_protocol::{
    companion_proto::{
        checked_length, decode_frame, encode_frame, plist_get_i64, plist_get_string,
        usbmux_attached_plist, usbmux_decode_header, usbmux_detached_plist, usbmux_encode_plist,
        usbmux_result_plist, CarToPhone, PhoneToCar, COMPANION_TCP_PORT, USBMUX_HEADER_LEN,
    },
    phone_ipc::AuthHandoffStatus,
};
use std::{
    fs, io,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    sync::broadcast,
};

const SIM_DEVICE_ID: u32 = 1;
const SIM_PRODUCT_ID: u16 = 0x12a8; // Apple iPhone USB PID
const SIM_SERIAL: &str = "00008140-001C34STARSHIP";

#[derive(Clone, Debug)]
pub struct UsbmuxSimState {
    pub device_name: String,
    pub plugged_in: bool,
    pub tunnel_connected: bool,
    pub battery_percent: u8,
    pub battery_charging: bool,
    pub auth_policy: AuthPolicy,
}

impl Default for UsbmuxSimState {
    fn default() -> Self {
        Self {
            device_name: "iPhone 16 Pro".to_owned(),
            plugged_in: true,
            tunnel_connected: false,
            battery_percent: 84,
            battery_charging: true,
            auth_policy: AuthPolicy::Approve,
        }
    }
}

#[derive(Clone, Debug)]
pub enum UsbSimEvent {
    PluggedIn,
    Unplugged,
    SendMap {
        lat: f64,
        lon: f64,
        label: String,
        raw_url: Option<String>,
    },
    BatteryChanged {
        percent: u8,
        charging: bool,
    },
}

async fn read_usbmux_packet(stream: &mut UnixStream) -> io::Result<(u32, String)> {
    let mut hdr = [0u8; USBMUX_HEADER_LEN];
    stream.read_exact(&mut hdr).await?;
    let (payload_len, _, _, tag) = usbmux_decode_header(hdr)?;
    let mut body = vec![0u8; payload_len];
    stream.read_exact(&mut body).await?;
    let xml = String::from_utf8(body).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok((tag, xml))
}

async fn read_car_frame(stream: &mut UnixStream) -> io::Result<Option<CarToPhone>> {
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

async fn write_phone_frame(stream: &mut UnixStream, msg: &PhoneToCar) -> io::Result<usize> {
    let frame = encode_frame(msg)?;
    stream.write_all(&frame).await?;
    Ok(frame.len())
}

async fn handle_client(
    mut stream: UnixStream,
    state: Arc<Mutex<UsbmuxSimState>>,
    events_tx: broadcast::Sender<UsbSimEvent>,
    wire_log: WireLog,
) -> io::Result<()> {
    let (tag, xml) = read_usbmux_packet(&mut stream).await?;
    match plist_get_string(&xml, "MessageType").as_deref() {
        Some("Listen") => {
            wire_log.push(
                "usbmuxd",
                "CAR -> SIM",
                format!("Listen (tag={tag})"),
                xml.clone(),
                xml.len() + USBMUX_HEADER_LEN,
            );
            let ok_pkt = usbmux_encode_plist(tag, &usbmux_result_plist(0));
            stream.write_all(&ok_pkt).await?;

            let mut rx = events_tx.subscribe();
            let initially_plugged = state.lock().unwrap().plugged_in;
            if initially_plugged {
                let att_xml = usbmux_attached_plist(SIM_DEVICE_ID, SIM_SERIAL, SIM_PRODUCT_ID);
                let att = usbmux_encode_plist(0, &att_xml);
                stream.write_all(&att).await?;
                wire_log.push(
                    "usbmuxd",
                    "SIM -> CAR",
                    format!("Attached (DeviceID={SIM_DEVICE_ID}, PID=0x{SIM_PRODUCT_ID:04x})"),
                    att_xml,
                    att.len(),
                );
            }

            loop {
                match rx.recv().await {
                    Ok(UsbSimEvent::PluggedIn) => {
                        let att_xml =
                            usbmux_attached_plist(SIM_DEVICE_ID, SIM_SERIAL, SIM_PRODUCT_ID);
                        let att = usbmux_encode_plist(0, &att_xml);
                        stream.write_all(&att).await?;
                        wire_log.push(
                            "usbmuxd",
                            "SIM -> CAR",
                            format!("Attached (DeviceID={SIM_DEVICE_ID})"),
                            att_xml,
                            att.len(),
                        );
                    }
                    Ok(UsbSimEvent::Unplugged) => {
                        let det_xml = usbmux_detached_plist(SIM_DEVICE_ID);
                        let det = usbmux_encode_plist(0, &det_xml);
                        stream.write_all(&det).await?;
                        wire_log.push(
                            "usbmuxd",
                            "SIM -> CAR",
                            format!("Detached (DeviceID={SIM_DEVICE_ID})"),
                            det_xml,
                            det.len(),
                        );
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
        Some("Connect") => {
            let dev_id = plist_get_i64(&xml, "DeviceID").unwrap_or(-1) as u32;
            let port_nbo = plist_get_i64(&xml, "PortNumber").unwrap_or(0) as u16;
            let port = u16::from_be(port_nbo);
            wire_log.push(
                "usbmuxd",
                "CAR -> SIM",
                format!("Connect (DeviceID={dev_id}, Port={port})"),
                xml.clone(),
                xml.len() + USBMUX_HEADER_LEN,
            );
            let snapshot = state.lock().unwrap().clone();
            if !snapshot.plugged_in || dev_id != SIM_DEVICE_ID || port != COMPANION_TCP_PORT {
                let err_pkt = usbmux_encode_plist(tag, &usbmux_result_plist(3));
                let _ = stream.write_all(&err_pkt).await;
                return Ok(());
            }

            let ok_pkt = usbmux_encode_plist(tag, &usbmux_result_plist(0));
            stream.write_all(&ok_pkt).await?;

            state.lock().unwrap().tunnel_connected = true;
            struct TunnelDrop(Arc<Mutex<UsbmuxSimState>>);
            impl Drop for TunnelDrop {
                fn drop(&mut self) {
                    self.0.lock().unwrap().tunnel_connected = false;
                }
            }
            let _tunnel_drop = TunnelDrop(Arc::clone(&state));

            // Now stream is tunneled directly to the simulated Swift Companion app.
            let hello = PhoneToCar::Hello {
                device_name: snapshot.device_name,
                ios_version: "18.4".to_owned(),
                app_version: "0.1.0-sim".to_owned(),
                battery_percent: Some(snapshot.battery_percent),
                charging: Some(snapshot.battery_charging),
            };
            let n = write_phone_frame(&mut stream, &hello).await?;
            wire_log.push(
                "usbmuxd",
                "SIM -> CAR",
                "Companion Hello (iOS 18.4)",
                serde_json::to_string_pretty(&hello).unwrap_or_default(),
                n,
            );

            let mut rx = events_tx.subscribe();
            loop {
                tokio::select! {
                    frame = read_car_frame(&mut stream) => {
                        match frame {
                            Ok(Some(msg @ CarToPhone::Welcome { .. })) => {
                                wire_log.push(
                                    "usbmuxd",
                                    "CAR -> SIM",
                                    "Companion Welcome",
                                    serde_json::to_string_pretty(&msg).unwrap_or_default(),
                                    0,
                                );
                            }
                            Ok(Some(CarToPhone::Heartbeat)) => {
                                let _ = write_phone_frame(&mut stream, &PhoneToCar::Heartbeat).await?;
                            }
                            Ok(Some(ref req @ CarToPhone::AuthHandoffRequest {
                                request_id,
                                ref app_id,
                                ref provider,
                                ..
                            })) => {
                                wire_log.push(
                                    "usbmuxd",
                                    "CAR -> SIM",
                                    format!("AuthHandoffRequest #{request_id} ({provider} for {app_id})"),
                                    serde_json::to_string_pretty(req).unwrap_or_default(),
                                    0,
                                );
                                let policy = state.lock().unwrap().auth_policy;
                                let resp = match policy {
                                    AuthPolicy::Approve => PhoneToCar::AuthHandoffResponse {
                                        request_id,
                                        status: AuthHandoffStatus::Approved,
                                        access_token: Some(format!(
                                            "starship_ios_tok_{provider}_{request_id}"
                                        )),
                                        expires_in_secs: Some(3600),
                                        detail: format!(
                                            "Approved with Face ID on iPhone for {provider} ({app_id})"
                                        ),
                                    },
                                    AuthPolicy::Deny => PhoneToCar::AuthHandoffResponse {
                                        request_id,
                                        status: AuthHandoffStatus::Denied,
                                        access_token: None,
                                        expires_in_secs: None,
                                        detail: "Declined on iPhone companion app".to_owned(),
                                    },
                                };
                                let n = write_phone_frame(&mut stream, &resp).await?;
                                wire_log.push(
                                    "usbmuxd",
                                    "SIM -> CAR",
                                    format!("AuthHandoffResponse #{request_id} ({policy:?})"),
                                    serde_json::to_string_pretty(&resp).unwrap_or_default(),
                                    n,
                                );
                            }
                            Ok(None) | Err(_) => break,
                        }
                    }
                    ev = rx.recv() => {
                        match ev {
                            Ok(UsbSimEvent::Unplugged) => break,
                            Ok(UsbSimEvent::SendMap { lat, lon, label, raw_url }) => {
                                let msg = PhoneToCar::NavigationHandoff {
                                    lat,
                                    lon,
                                    label: label.clone(),
                                    raw_url,
                                };
                                let n = write_phone_frame(&mut stream, &msg).await?;
                                wire_log.push(
                                    "usbmuxd",
                                    "SIM -> CAR",
                                    format!("NavigationHandoff '{label}' ({lat:.4}, {lon:.4})"),
                                    serde_json::to_string_pretty(&msg).unwrap_or_default(),
                                    n,
                                );
                            }
                            Ok(UsbSimEvent::BatteryChanged { percent, charging }) => {
                                let msg = PhoneToCar::BatteryUpdate { percent, charging };
                                let n = write_phone_frame(&mut stream, &msg).await?;
                                wire_log.push(
                                    "usbmuxd",
                                    "SIM -> CAR",
                                    format!("Companion BatteryUpdate {percent}% (charging={charging})"),
                                    serde_json::to_string_pretty(&msg).unwrap_or_default(),
                                    n,
                                );
                            }
                            Ok(UsbSimEvent::PluggedIn) => {}
                            Err(broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                }
            }
        }
        _ => {
            let err_pkt = usbmux_encode_plist(tag, &usbmux_result_plist(1));
            let _ = stream.write_all(&err_pkt).await;
        }
    }
    Ok(())
}

/// Runs the simulated `usbmuxd` + Swift Companion App Unix socket server.
pub async fn run(
    socket_path: PathBuf,
    state: Arc<Mutex<UsbmuxSimState>>,
    events_tx: broadcast::Sender<UsbSimEvent>,
    wire_log: WireLog,
) -> Result<()> {
    let _ = fs::remove_file(&socket_path);
    let listener = UnixListener::bind(&socket_path)
        .with_context(|| format!("bind simulated usbmuxd at {}", socket_path.display()))?;

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    let _cleanup = Cleanup(socket_path);

    loop {
        let (stream, _) = listener.accept().await?;
        let st = Arc::clone(&state);
        let tx = events_tx.clone();
        let log = wire_log.clone();
        tokio::spawn(async move {
            let _ = handle_client(stream, st, tx, log).await;
        });
    }
}
