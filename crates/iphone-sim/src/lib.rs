//! External host-side iPhone + GNSS hardware protocol simulator for Starship.
//!
//! Speaks 100% real wire protocols so `starship-phoned` contains zero mock code:
//! - Real NMEA 0183 (`$GNGGA` + `$GNRMC`) over a Linux PTY (`<dir>/gnss.tty`)
//! - Real `usbmuxd` v1 binary/plist + Starship iOS Companion protocol (`<dir>/usbmuxd.sock`)
//! - Real BlueZ D-Bus (`org.bluez`) over a private `dbus-daemon` (`<dir>/bluez.bus`)
//!   implementing Apple ANCS (with 20-byte BLE ATT MTU chunking), BLE BAS (`0x2A19`),
//!   BLE CTS (`0x2A2B`), and AVRCP `MediaPlayer1`.
//! - Real Internet / USB Tether gating via local unprivileged netns (`pasta`/`slirp4netns`)
//!   and QEMU HMP monitor (`set_link iphone_wan on|off`).

pub mod bluez_sim;
pub mod control;
pub mod gnss_pty;
pub mod gui;
pub mod net_sim;
pub mod usbmux_sim;
pub mod wire_log;

use anyhow::{Context, Result};
use bluez_sim::{BluezSimEvent, BluezSimState, PLAYLIST};
use control::{AuthPolicy, SimCommand, SimReply, SimStatus};
use gnss_pty::GnssSimState;
use net_sim::{default_qemu_mon_sock, NetSimState};
use serde::Serialize;
use starship_protocol::ancs::friendly_app_name;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::{broadcast, mpsc, oneshot, Notify},
};
use usbmux_sim::{UsbSimEvent, UsbmuxSimState};
use wire_log::{WireEvent, WireLog};

#[derive(Clone, Debug)]
pub struct SimPaths {
    pub dir: PathBuf,
    pub gnss_tty: PathBuf,
    pub usbmuxd_sock: PathBuf,
    pub bluez_bus: PathBuf,
    pub control_sock: PathBuf,
}

impl SimPaths {
    pub fn from_dir(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
            gnss_tty: dir.join("gnss.tty"),
            usbmuxd_sock: dir.join("usbmuxd.sock"),
            bluez_bus: dir.join("bluez.bus"),
            control_sock: dir.join("control.sock"),
        }
    }

    pub fn bluez_bus_address(&self) -> String {
        format!("unix:path={}", self.bluez_bus.display())
    }
}

#[derive(Clone, Serialize)]
pub struct GuiNotificationItem {
    pub uid: u32,
    pub app_id: String,
    pub app_name: String,
    pub title: String,
    pub message: String,
    pub category: String,
}

#[derive(Clone, Serialize)]
pub struct GuiSnapshot {
    pub device_name: String,
    pub plugged_in: bool,
    pub usb_tunnel_connected: bool,
    pub ble_connected: bool,
    pub internet_enabled: bool,
    pub internet_active: bool,
    pub internet_backend: String,
    pub internet_detail: String,
    pub battery_percent: u8,
    pub battery_charging: bool,
    pub auth_policy: AuthPolicy,
    pub media_status: String,
    pub media_title: String,
    pub media_artist: String,
    pub media_album: String,
    pub media_position_ms: u32,
    pub media_duration_ms: u32,
    pub gps_paused: bool,
    pub gps_stale: bool,
    pub gps_detached: bool,
    pub gps_lat: f64,
    pub gps_lon: f64,
    pub gps_speed_mps: f64,
    pub gps_heading_deg: f64,
    pub notifications: Vec<GuiNotificationItem>,
    pub gnss_tty: String,
    pub usbmuxd_sock: String,
    pub bluez_bus: String,
    pub control_sock: String,
    pub qemu_mon_sock: String,
    pub wire_revision: u64,
    pub wire_events: Vec<WireEvent>,
}

/// Sends a single control command to a running `iphone-sim` instance.
pub async fn send_command(dir: &Path, cmd: &SimCommand) -> Result<SimReply> {
    let sock = SimPaths::from_dir(dir).control_sock;
    let mut stream = UnixStream::connect(&sock).await.with_context(|| {
        format!(
            "connect to iphone-sim control socket {} (is `iphone-sim` running?)",
            sock.display()
        )
    })?;
    let mut line = serde_json::to_string(cmd)?;
    line.push('\n');
    stream.write_all(line.as_bytes()).await?;
    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader.read_line(&mut resp_line).await?;
    let reply: SimReply = serde_json::from_str(&resp_line)?;
    Ok(reply)
}

#[derive(Clone)]
struct SimHandles {
    paths: SimPaths,
    gnss_state: Arc<Mutex<GnssSimState>>,
    usb_state: Arc<Mutex<UsbmuxSimState>>,
    bluez_state: Arc<Mutex<BluezSimState>>,
    net_state: Arc<Mutex<NetSimState>>,
    net_notify: Arc<Notify>,
    usb_tx: broadcast::Sender<UsbSimEvent>,
    bluez_tx: mpsc::Sender<BluezSimEvent>,
    wire_log: WireLog,
}

impl SimHandles {
    fn gui_snapshot(&self) -> GuiSnapshot {
        let g = self.gnss_state.lock().unwrap().clone();
        let u = self.usb_state.lock().unwrap().clone();
        let b = self.bluez_state.lock().unwrap().clone();
        let n = self.net_state.lock().unwrap().clone();
        let (internet_active, internet_backend, internet_detail) = n.status_summary(u.plugged_in);
        let track = &PLAYLIST[b.track_index % PLAYLIST.len()];
        let (wire_revision, wire_events) = self.wire_log.snapshot();

        let notifications = b
            .notifications
            .iter()
            .map(|item| GuiNotificationItem {
                uid: item.uid,
                app_name: friendly_app_name(&item.app_id),
                app_id: item.app_id.clone(),
                title: item.title.clone(),
                message: item.message.clone(),
                category: format!("{:?}", item.category),
            })
            .collect();

        GuiSnapshot {
            device_name: u.device_name,
            plugged_in: u.plugged_in,
            usb_tunnel_connected: u.tunnel_connected,
            ble_connected: b.connected,
            internet_enabled: n.internet_enabled,
            internet_active,
            internet_backend,
            internet_detail,
            battery_percent: b.battery_percent,
            battery_charging: u.battery_charging,
            auth_policy: u.auth_policy,
            media_status: b.media_status,
            media_title: track.title.to_owned(),
            media_artist: track.artist.to_owned(),
            media_album: track.album.to_owned(),
            media_position_ms: b.position_ms,
            media_duration_ms: track.duration_ms,
            gps_paused: g.paused,
            gps_stale: g.stale,
            gps_detached: g.detached,
            gps_lat: g.lat,
            gps_lon: g.lon,
            gps_speed_mps: g.speed_mps,
            gps_heading_deg: g.heading_deg,
            notifications,
            gnss_tty: self.paths.gnss_tty.display().to_string(),
            usbmuxd_sock: self.paths.usbmuxd_sock.display().to_string(),
            bluez_bus: self.paths.bluez_bus_address(),
            control_sock: self.paths.control_sock.display().to_string(),
            qemu_mon_sock: n.qemu_mon_sock.display().to_string(),
            wire_revision,
            wire_events,
        }
    }

    async fn apply_command(&self, cmd: SimCommand) -> SimReply {
        match cmd {
            SimCommand::Status => {
                let g = self.gnss_state.lock().unwrap().clone();
                let u = self.usb_state.lock().unwrap().clone();
                let b = self.bluez_state.lock().unwrap().clone();
                let n = self.net_state.lock().unwrap().clone();
                let (internet_active, internet_backend, _) = n.status_summary(u.plugged_in);
                let track = &PLAYLIST[b.track_index % PLAYLIST.len()];
                let status = SimStatus {
                    device_name: u.device_name,
                    plugged_in: u.plugged_in,
                    ble_connected: b.connected,
                    internet_enabled: n.internet_enabled,
                    internet_active,
                    internet_backend,
                    battery_percent: b.battery_percent,
                    battery_charging: u.battery_charging,
                    auth_policy: u.auth_policy,
                    active_notifications: b.notifications.len(),
                    media_status: b.media_status,
                    media_track: format!("{} — {}", track.title, track.artist),
                    gps_paused: g.paused,
                    gps_stale: g.stale,
                    gps_detached: g.detached,
                    gps_lat: g.lat,
                    gps_lon: g.lon,
                    gnss_tty: self.paths.gnss_tty.display().to_string(),
                    usbmuxd_sock: self.paths.usbmuxd_sock.display().to_string(),
                    bluez_bus: self.paths.bluez_bus_address(),
                };
                SimReply::Status { status }
            }
            SimCommand::Plug => {
                {
                    let mut u = self.usb_state.lock().unwrap();
                    u.plugged_in = true;
                    u.battery_charging = true;
                }
                let _ = self.usb_tx.send(UsbSimEvent::PluggedIn);
                let _ = self.bluez_tx.send(BluezSimEvent::SetConnected(true)).await;
                self.net_notify.notify_one();
                SimReply::Ok {
                    detail: "iPhone plugged in (USB + BLE + tether restored)".to_owned(),
                }
            }
            SimCommand::Unplug => {
                {
                    let mut u = self.usb_state.lock().unwrap();
                    u.plugged_in = false;
                    u.battery_charging = false;
                }
                let _ = self.usb_tx.send(UsbSimEvent::Unplugged);
                let _ = self.bluez_tx.send(BluezSimEvent::SetConnected(false)).await;
                self.net_notify.notify_one();
                SimReply::Ok {
                    detail: "iPhone unplugged (USB + BLE + tether disconnected)".to_owned(),
                }
            }
            SimCommand::SetInternet { enabled } => {
                {
                    let mut n = self.net_state.lock().unwrap();
                    n.internet_enabled = enabled;
                    n.last_error = None;
                }
                self.net_notify.notify_one();
                SimReply::Ok {
                    detail: if enabled {
                        "USB tether / internet enabled".to_owned()
                    } else {
                        "USB tether / internet disabled".to_owned()
                    },
                }
            }
            SimCommand::SetBattery { percent, charging } => {
                let pct = percent.min(100);
                let chg = {
                    let mut u = self.usb_state.lock().unwrap();
                    u.battery_percent = pct;
                    if let Some(c) = charging {
                        u.battery_charging = c;
                    }
                    u.battery_charging
                };
                let _ = self.usb_tx.send(UsbSimEvent::BatteryChanged {
                    percent: pct,
                    charging: chg,
                });
                let _ = self.bluez_tx.send(BluezSimEvent::SetBattery(pct)).await;
                SimReply::Ok {
                    detail: format!("Battery set to {pct}% (charging={chg})"),
                }
            }
            SimCommand::Notify {
                app_id,
                title,
                message,
                category,
                positive_label,
                negative_label,
            } => {
                let _ = self
                    .bluez_tx
                    .send(BluezSimEvent::PushNotification {
                        app_id,
                        title: title.clone(),
                        message,
                        category,
                        positive_label,
                        negative_label,
                    })
                    .await;
                SimReply::Ok {
                    detail: format!("Sent ANCS notification '{title}'"),
                }
            }
            SimCommand::SendMap {
                lat,
                lon,
                label,
                raw_url,
            } => {
                let _ = self.usb_tx.send(UsbSimEvent::SendMap {
                    lat,
                    lon,
                    label: label.clone(),
                    raw_url,
                });
                SimReply::Ok {
                    detail: format!("Sent map handoff '{label}' ({lat:.4}, {lon:.4})"),
                }
            }
            SimCommand::SetAuthPolicy { policy } => {
                self.usb_state.lock().unwrap().auth_policy = policy;
                SimReply::Ok {
                    detail: format!("Companion auth policy set to {policy:?}"),
                }
            }
            SimCommand::Media { action } => {
                let _ = self
                    .bluez_tx
                    .send(BluezSimEvent::MediaAction(action.clone()))
                    .await;
                SimReply::Ok {
                    detail: format!("AVRCP media action '{action}' dispatched"),
                }
            }
            SimCommand::GpsPause { paused } => {
                let mut g = self.gnss_state.lock().unwrap();
                g.paused = paused;
                if !paused {
                    g.manual_override = false;
                }
                g.log_immediate = true;
                SimReply::Ok {
                    detail: format!("GNSS paused={paused}"),
                }
            }
            SimCommand::GpsStale { stale } => {
                let mut g = self.gnss_state.lock().unwrap();
                g.stale = stale;
                g.log_immediate = true;
                SimReply::Ok {
                    detail: format!("GNSS stale={stale}"),
                }
            }
            SimCommand::GpsDetach { detached } => {
                let mut g = self.gnss_state.lock().unwrap();
                g.detached = detached;
                SimReply::Ok {
                    detail: format!("GNSS detached={detached}"),
                }
            }
            SimCommand::GpsJump { lat, lon } => {
                let mut g = self.gnss_state.lock().unwrap();
                g.lat = lat;
                g.lon = lon;
                g.manual_override = true;
                g.stale = false;
                g.log_immediate = true;
                SimReply::Ok {
                    detail: format!("GNSS jumped to ({lat:.5}, {lon:.5})"),
                }
            }
        }
    }
}

/// Manages the simulator on a dedicated background Tokio runtime for the Qt 6 Bench GUI.
pub struct BenchEngine {
    handles: SimHandles,
    cmd_tx: mpsc::UnboundedSender<(SimCommand, std::sync::mpsc::Sender<SimReply>)>,
    stop_tx: Option<oneshot::Sender<()>>,
    worker: Option<JoinHandle<()>>,
}

impl BenchEngine {
    pub fn start(dir: PathBuf) -> Result<Self> {
        Self::start_with_qemu_mon(dir, None)
    }

    pub fn start_with_qemu_mon(dir: PathBuf, qemu_mon_sock: Option<PathBuf>) -> Result<Self> {
        fs::create_dir_all(&dir).with_context(|| format!("create sim dir {}", dir.display()))?;
        let paths = SimPaths::from_dir(&dir);

        let gnss_state = Arc::new(Mutex::new(GnssSimState::default()));
        let usb_state = Arc::new(Mutex::new(UsbmuxSimState::default()));
        let bluez_state = Arc::new(Mutex::new(BluezSimState::default()));
        let net_state = Arc::new(Mutex::new(NetSimState::new(
            qemu_mon_sock.unwrap_or_else(default_qemu_mon_sock),
        )));
        let net_notify = Arc::new(Notify::new());
        let wire_log = WireLog::new();

        let (usb_tx, _) = broadcast::channel::<UsbSimEvent>(32);
        let (bluez_tx, bluez_rx) = mpsc::channel::<BluezSimEvent>(32);

        let handles = SimHandles {
            paths,
            gnss_state,
            usb_state,
            bluez_state,
            net_state,
            net_notify,
            usb_tx,
            bluez_tx,
            wire_log,
        };

        let (cmd_tx, mut cmd_rx) =
            mpsc::unbounded_channel::<(SimCommand, std::sync::mpsc::Sender<SimReply>)>();
        let (stop_tx, stop_rx) = oneshot::channel::<()>();

        let bg_handles = handles.clone();
        let worker = thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("build tokio runtime for iphone-sim bench");
            rt.block_on(async move {
                let cmd_handles = bg_handles.clone();
                let cmd_task = async move {
                    while let Some((cmd, reply_tx)) = cmd_rx.recv().await {
                        let reply = cmd_handles.apply_command(cmd).await;
                        let _ = reply_tx.send(reply);
                    }
                    Ok::<(), anyhow::Error>(())
                };
                tokio::select! {
                    _ = run_with_handles(bg_handles, bluez_rx, async move {
                        let _ = stop_rx.await;
                    }) => {}
                    _ = cmd_task => {}
                }
            });
        });

        Ok(Self {
            handles,
            cmd_tx,
            stop_tx: Some(stop_tx),
            worker: Some(worker),
        })
    }

    pub fn snapshot_json(&self) -> String {
        serde_json::to_string(&self.handles.gui_snapshot()).unwrap_or_else(|_| "{}".to_owned())
    }

    pub fn send_command(&self, cmd: SimCommand) -> Result<SimReply, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.cmd_tx
            .send((cmd, tx))
            .map_err(|_| "simulator engine stopped".to_owned())?;
        rx.recv_timeout(std::time::Duration::from_secs(2))
            .map_err(|_| "simulator command timed out".to_owned())
    }
}

impl Drop for BenchEngine {
    fn drop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

async fn run_with_handles<F>(
    handles: SimHandles,
    bluez_rx: mpsc::Receiver<BluezSimEvent>,
    shutdown: F,
) -> Result<()>
where
    F: std::future::Future<Output = ()>,
{
    let _ = fs::remove_file(&handles.paths.control_sock);
    let control_listener = UnixListener::bind(&handles.paths.control_sock).with_context(|| {
        format!(
            "bind control socket {}",
            handles.paths.control_sock.display()
        )
    })?;

    struct ControlCleanup(PathBuf);
    impl Drop for ControlCleanup {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    let _ctrl_cleanup = ControlCleanup(handles.paths.control_sock.clone());

    let ctrl_handles = handles.clone();
    let control_loop = async move {
        loop {
            let (stream, _) = control_listener.accept().await?;
            let h = ctrl_handles.clone();
            tokio::spawn(async move {
                let (r, mut w) = stream.into_split();
                let mut reader = BufReader::new(r);
                let mut line = String::new();
                if reader.read_line(&mut line).await.is_ok() && !line.trim().is_empty() {
                    let reply = match serde_json::from_str::<SimCommand>(&line) {
                        Ok(cmd) => h.apply_command(cmd).await,
                        Err(err) => SimReply::Err {
                            message: format!("invalid command: {err}"),
                        },
                    };
                    if let Ok(mut out) = serde_json::to_string(&reply) {
                        out.push('\n');
                        let _ = w.write_all(out.as_bytes()).await;
                    }
                }
            });
        }
        #[allow(unreachable_code)]
        Ok::<(), anyhow::Error>(())
    };

    tokio::select! {
        res = gnss_pty::run(
            handles.paths.gnss_tty.clone(),
            Arc::clone(&handles.gnss_state),
            handles.wire_log.clone(),
        ) => res,
        res = usbmux_sim::run(
            handles.paths.usbmuxd_sock.clone(),
            Arc::clone(&handles.usb_state),
            handles.usb_tx.clone(),
            handles.wire_log.clone(),
        ) => res,
        res = bluez_sim::run(
            handles.paths.bluez_bus.clone(),
            Arc::clone(&handles.bluez_state),
            bluez_rx,
            handles.wire_log.clone(),
        ) => res,
        res = net_sim::run(
            handles.paths.dir.clone(),
            Arc::clone(&handles.usb_state),
            Arc::clone(&handles.net_state),
            Arc::clone(&handles.net_notify),
            handles.wire_log.clone(),
        ) => res,
        res = control_loop => res,
        _ = shutdown => Ok(()),
    }
}

/// Runs the complete external iPhone + GNSS simulator headlessly until `shutdown` resolves.
pub async fn run_simulator<F>(dir: PathBuf, shutdown: F) -> Result<()>
where
    F: std::future::Future<Output = ()>,
{
    run_simulator_with_qemu_mon(dir, None, shutdown).await
}

pub async fn run_simulator_with_qemu_mon<F>(
    dir: PathBuf,
    qemu_mon_sock: Option<PathBuf>,
    shutdown: F,
) -> Result<()>
where
    F: std::future::Future<Output = ()>,
{
    fs::create_dir_all(&dir).with_context(|| format!("create sim dir {}", dir.display()))?;
    let paths = SimPaths::from_dir(&dir);

    let (usb_tx, _) = broadcast::channel::<UsbSimEvent>(32);
    let (bluez_tx, bluez_rx) = mpsc::channel::<BluezSimEvent>(32);

    let handles = SimHandles {
        paths,
        gnss_state: Arc::new(Mutex::new(GnssSimState::default())),
        usb_state: Arc::new(Mutex::new(UsbmuxSimState::default())),
        bluez_state: Arc::new(Mutex::new(BluezSimState::default())),
        net_state: Arc::new(Mutex::new(NetSimState::new(
            qemu_mon_sock.unwrap_or_else(default_qemu_mon_sock),
        ))),
        net_notify: Arc::new(Notify::new()),
        usb_tx,
        bluez_tx,
        wire_log: WireLog::new(),
    };

    run_with_handles(handles, bluez_rx, shutdown).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::AuthPolicy;
    use starship_phoned::{run_daemon, DaemonConfig};
    use starship_protocol::{
        location_ipc::{
            checked_length as checked_loc_len, decode as decode_loc, encode as encode_loc,
            FixQuality, LocationSourceKind, Request as LocRequest, Response as LocResponse,
        },
        phone_ipc::{
            checked_length as checked_phone_len, decode as decode_phone, encode as encode_phone,
            AuthHandoffStatus, MediaCommand, NotificationAction, NotificationCategory,
            PlaybackStatus, Request as PhoneRequest, Response as PhoneResponse,
            DEFAULT_MAPS_APP_ID,
        },
    };
    use std::time::Duration;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        sync::oneshot,
    };

    async fn rpc_phone(path: &Path, req: &PhoneRequest) -> PhoneResponse {
        let mut s = UnixStream::connect(path).await.unwrap();
        s.write_all(&encode_phone(req).unwrap()).await.unwrap();
        let mut hdr = [0u8; 4];
        s.read_exact(&mut hdr).await.unwrap();
        let len = checked_phone_len(u32::from_be_bytes(hdr)).unwrap();
        let mut body = vec![0u8; len];
        s.read_exact(&mut body).await.unwrap();
        decode_phone(&body).unwrap()
    }

    async fn rpc_location(path: &Path, req: &LocRequest) -> LocResponse {
        let mut s = UnixStream::connect(path).await.unwrap();
        s.write_all(&encode_loc(req).unwrap()).await.unwrap();
        let mut hdr = [0u8; 4];
        s.read_exact(&mut hdr).await.unwrap();
        let len = checked_loc_len(u32::from_be_bytes(hdr)).unwrap();
        let mut body = vec![0u8; len];
        s.read_exact(&mut body).await.unwrap();
        decode_loc(&body).unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn end_to_end_real_protocols_phoned_and_iphone_sim() {
        let base = std::env::temp_dir().join(format!(
            "starship-iphone-sim-e2e-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let sim_dir = base.join("sim");
        let run_dir = base.join("run");
        fs::create_dir_all(&sim_dir).unwrap();
        fs::create_dir_all(&run_dir).unwrap();

        let sim_paths = SimPaths::from_dir(&sim_dir);
        let phone_sock = run_dir.join("phone.sock");
        let loc_sock = run_dir.join("location.sock");

        let (sim_stop_tx, sim_stop_rx) = oneshot::channel::<()>();
        let sim_dir_clone = sim_dir.clone();
        let sim_task = tokio::spawn(async move {
            let _ = run_simulator(sim_dir_clone, async move {
                let _ = sim_stop_rx.await;
            })
            .await;
        });

        for _ in 0..100 {
            if sim_paths.gnss_tty.exists()
                && sim_paths.usbmuxd_sock.exists()
                && sim_paths.bluez_bus.exists()
                && sim_paths.control_sock.exists()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let (daemon_stop_tx, daemon_stop_rx) = oneshot::channel::<()>();
        let cfg = DaemonConfig {
            phone_socket: phone_sock.clone(),
            location_socket: loc_sock.clone(),
            socket_mode: 0o600,
            maps_app_id: DEFAULT_MAPS_APP_ID.to_owned(),
            gnss_device: sim_paths.gnss_tty.clone(),
            usbmux_socket: sim_paths.usbmuxd_sock.clone(),
            bluez_bus: Some(sim_paths.bluez_bus_address()),
            tether_iface: None,
            tether_mac: None,
        };
        let daemon_task = tokio::spawn(async move {
            let _ = run_daemon(cfg, async move {
                let _ = daemon_stop_rx.await;
            })
            .await;
        });

        let mut converged = false;
        for _ in 0..80 {
            if phone_sock.exists() && loc_sock.exists() {
                if let PhoneResponse::State { state } =
                    rpc_phone(&phone_sock, &PhoneRequest::GetState).await
                {
                    let loc_ok = matches!(
                        rpc_location(&loc_sock, &LocRequest::GetState).await,
                        LocResponse::State { state: l } if l.source_ready && l.fix.is_some()
                    );
                    if state.transports.usb_companion
                        && state.transports.ble_connected
                        && state.transports.a2dp_connected
                        && state.battery.is_some()
                        && state.current_time_iso.is_some()
                        && state.notifications.len() >= 2
                        && state.media.is_some()
                        && loc_ok
                    {
                        converged = true;
                        break;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(
            converged,
            "starship-phoned failed to converge over real NMEA + usbmuxd + BlueZ protocols"
        );

        let LocResponse::State { state: loc } =
            rpc_location(&loc_sock, &LocRequest::GetState).await
        else {
            panic!("expected location state");
        };
        let fix = loc.fix.expect("expected NMEA fix");
        assert_eq!(fix.source, LocationSourceKind::HardwareGnss);
        assert_eq!(fix.quality, FixQuality::Fix3D);
        assert_eq!(fix.satellites, Some(11));

        let _ = send_command(
            &sim_dir,
            &SimCommand::GpsJump {
                lat: 37.8199,
                lon: -122.4783,
            },
        )
        .await
        .unwrap();
        let mut jumped = false;
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if let LocResponse::State { state: loc2 } =
                rpc_location(&loc_sock, &LocRequest::GetState).await
            {
                if let Some(f) = loc2.fix {
                    if (f.lat - 37.8199).abs() < 1e-3 {
                        jumped = true;
                        break;
                    }
                }
            }
        }
        assert!(jumped, "expected NMEA PTY jump to propagate to phoned");

        let PhoneResponse::Ack { ok, .. } = rpc_phone(
            &phone_sock,
            &PhoneRequest::MediaControl {
                command: MediaCommand::Pause,
            },
        )
        .await
        else {
            panic!("expected ack");
        };
        assert!(ok);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let PhoneResponse::State { state } =
            rpc_phone(&phone_sock, &PhoneRequest::GetState).await
        else {
            panic!("expected state");
        };
        assert_eq!(state.media.as_ref().unwrap().status, PlaybackStatus::Paused);

        let _ = send_command(
            &sim_dir,
            &SimCommand::Notify {
                app_id: "com.apple.MobileSMS".to_owned(),
                title: "Sam".to_owned(),
                message: "This message is longer than twenty bytes to exercise BLE MTU chunking!"
                    .to_owned(),
                category: NotificationCategory::Message,
                positive_label: Some("Reply".to_owned()),
                negative_label: Some("Clear".to_owned()),
            },
        )
        .await
        .unwrap();

        let mut new_uid = None;
        for _ in 0..30 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            if let PhoneResponse::State { state } =
                rpc_phone(&phone_sock, &PhoneRequest::GetState).await
            {
                if let Some(n) = state.notifications.iter().find(|n| n.title == "Sam") {
                    assert_eq!(
                        n.message,
                        "This message is longer than twenty bytes to exercise BLE MTU chunking!"
                    );
                    new_uid = Some(n.uid);
                    break;
                }
            }
        }
        let sam_uid = new_uid.expect("expected fragmented ANCS notification 'Sam'");

        let PhoneResponse::Ack { ok, .. } = rpc_phone(
            &phone_sock,
            &PhoneRequest::ActOnNotification {
                uid: sam_uid,
                action: NotificationAction::Dismiss,
            },
        )
        .await
        else {
            panic!("expected ack");
        };
        assert!(ok);
        let mut removed = false;
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            if let PhoneResponse::State { state } =
                rpc_phone(&phone_sock, &PhoneRequest::GetState).await
            {
                if !state.notifications.iter().any(|n| n.uid == sam_uid) {
                    removed = true;
                    break;
                }
            }
        }
        assert!(removed, "expected ANCS NotificationRemoved after dismiss");

        let _ = send_command(
            &sim_dir,
            &SimCommand::SendMap {
                lat: 37.8199,
                lon: -122.4783,
                label: "Golden Gate Bridge".to_owned(),
                raw_url: Some("https://maps.apple.com/?q=Golden+Gate".to_owned()),
            },
        )
        .await
        .unwrap();
        let mut got_map = false;
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            if let PhoneResponse::State { state } =
                rpc_phone(&phone_sock, &PhoneRequest::GetState).await
            {
                if let Some(h) = state.last_navigation_handoff {
                    if h.label == "Golden Gate Bridge" {
                        assert_eq!(h.target_app_id, DEFAULT_MAPS_APP_ID);
                        got_map = true;
                        break;
                    }
                }
            }
        }
        assert!(got_map, "expected usbmuxd companion NavigationHandoff");

        let PhoneResponse::AuthHandoff { result } = rpc_phone(
            &phone_sock,
            &PhoneRequest::RequestAuthHandoff {
                request_id: 55,
                app_id: "org.starship.music".to_owned(),
                provider: "apple_music".to_owned(),
                scopes: vec!["library.read".to_owned()],
                auth_url: "https://music.example.invalid/oauth".to_owned(),
            },
        )
        .await
        else {
            panic!("expected AuthHandoff");
        };
        assert_eq!(result.status, AuthHandoffStatus::Approved);
        assert!(result
            .access_token
            .unwrap()
            .starts_with("starship_ios_tok_apple_music_"));

        let _ = send_command(
            &sim_dir,
            &SimCommand::SetAuthPolicy {
                policy: AuthPolicy::Deny,
            },
        )
        .await
        .unwrap();
        let PhoneResponse::AuthHandoff { result: denied } = rpc_phone(
            &phone_sock,
            &PhoneRequest::RequestAuthHandoff {
                request_id: 56,
                app_id: "org.starship.music".to_owned(),
                provider: "apple_music".to_owned(),
                scopes: vec![],
                auth_url: "https://music.example.invalid/oauth".to_owned(),
            },
        )
        .await
        else {
            panic!("expected AuthHandoff");
        };
        assert_eq!(denied.status, AuthHandoffStatus::Denied);

        let _ = daemon_stop_tx.send(());
        let _ = sim_stop_tx.send(());
        let _ = daemon_task.await;
        let _ = sim_task.await;
        let _ = fs::remove_dir_all(&base);
    }
}
