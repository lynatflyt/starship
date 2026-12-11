use super::app_sandbox::AppSandboxModule;
use serde::{Deserialize, Serialize};
use starship_protocol::{
    location_ipc::{
        checked_length as checked_loc_len, decode as decode_loc, encode as encode_loc, FixQuality,
        LocationSourceKind, LocationState, Request as LocRequest, Response as LocResponse,
        LOCAL_SOCKET as LOCATION_SOCKET,
    },
    phone_ipc::{
        checked_length as checked_phone_len, decode as decode_phone, encode as encode_phone,
        AuthHandoffStatus, MediaCommand, NotificationAction, NotificationCategory, PhoneState,
        PlaybackStatus, Request as PhoneRequest, Response as PhoneResponse, DEFAULT_MAPS_APP_ID,
        LOCAL_SOCKET as PHONE_SOCKET,
    },
};
use std::{
    env,
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

#[derive(Clone, Serialize)]
pub struct NotificationRow {
    pub uid: u32,
    pub app_name: String,
    pub title: String,
    pub message: String,
    pub category: &'static str,
    pub positive_label: String,
    pub negative_label: String,
}

#[derive(Clone, Serialize)]
pub struct PhoneConnectivitySnapshot {
    pub status_label: String,
    pub status_tone: String,
    pub device_name: String,
    pub current_time_label: String,
    pub paired: bool,
    pub usb_tether: bool,
    pub usb_companion: bool,
    pub ble_connected: bool,
    pub a2dp_connected: bool,
    pub internet_online: bool,
    pub battery_label: String,
    pub battery_percent: u8,
    pub battery_charging: bool,
    pub media_status: String,
    pub media_title: String,
    pub media_artist: String,
    pub media_album: String,
    pub media_progress_label: String,
    pub notifications: Vec<NotificationRow>,
    pub last_nav_handoff: String,
    pub last_auth_result: String,
    pub last_auth_tone: String,
    pub last_action: String,
    pub location_status: String,
    pub location_tone: String,
    pub location_source: String,
    pub location_device: String,
    pub lat_label: String,
    pub lon_label: String,
    pub speed_label: String,
    pub heading_label: String,
    pub accuracy_label: String,
    pub satellites_label: String,
    pub location_stale: bool,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum PhoneConnectivityCommand {
    Refresh,
    MediaControl { command: String },
    NotificationAction { uid: u32, notif_action: String },
    RequestMusicAuth { provider: String },
}

struct StateInner {
    status_label: String,
    status_tone: String,
    device_name: String,
    current_time_label: String,
    paired: bool,
    usb_tether: bool,
    usb_companion: bool,
    ble_connected: bool,
    a2dp_connected: bool,
    internet_online: bool,
    battery_label: String,
    battery_percent: u8,
    battery_charging: bool,
    media_status: String,
    media_title: String,
    media_artist: String,
    media_album: String,
    media_progress_label: String,
    notifications: Vec<NotificationRow>,
    last_nav_handoff: String,
    last_auth_result: String,
    last_auth_tone: String,
    last_action: String,
    location_status: String,
    location_tone: String,
    location_source: String,
    location_device: String,
    lat_label: String,
    lon_label: String,
    speed_label: String,
    heading_label: String,
    accuracy_label: String,
    satellites_label: String,
    location_stale: bool,
    phone_daemon_seen: bool,
    location_daemon_seen: bool,
}

pub struct PhoneConnectivityModule {
    sandbox: Arc<AppSandboxModule>,
    next_auth_req_id: AtomicU64,
    inner: Mutex<StateInner>,
}

impl PhoneConnectivityModule {
    pub fn new(sandbox: Arc<AppSandboxModule>) -> Arc<Self> {
        Arc::new(Self {
            sandbox,
            next_auth_req_id: AtomicU64::new(1),
            inner: Mutex::new(StateInner {
                status_label: "Waiting for phoned".to_owned(),
                status_tone: "muted".to_owned(),
                device_name: "Not connected".to_owned(),
                current_time_label: "—".to_owned(),
                paired: false,
                usb_tether: false,
                usb_companion: false,
                ble_connected: false,
                a2dp_connected: false,
                internet_online: false,
                battery_label: "—".to_owned(),
                battery_percent: 0,
                battery_charging: false,
                media_status: "Stopped".to_owned(),
                media_title: "No active playback".to_owned(),
                media_artist: "—".to_owned(),
                media_album: "—".to_owned(),
                media_progress_label: "0:00 / 0:00".to_owned(),
                notifications: Vec::new(),
                last_nav_handoff: format!(
                    "No map handoff yet (first-party target: {DEFAULT_MAPS_APP_ID})"
                ),
                last_auth_result:
                    "Click 'Sign In via iPhone Auth' to request an app-scoped companion.auth token"
                        .to_owned(),
                last_auth_tone: "muted".to_owned(),
                last_action: "Ready".to_owned(),
                location_status: "Waiting for GNSS".to_owned(),
                location_tone: "muted".to_owned(),
                location_source: "Hardware GNSS (NMEA 0183)".to_owned(),
                location_device: "—".to_owned(),
                lat_label: "—".to_owned(),
                lon_label: "—".to_owned(),
                speed_label: "—".to_owned(),
                heading_label: "—".to_owned(),
                accuracy_label: "—".to_owned(),
                satellites_label: "—".to_owned(),
                location_stale: false,
                phone_daemon_seen: false,
                location_daemon_seen: false,
            }),
        })
    }

    pub fn snapshot(&self) -> PhoneConnectivitySnapshot {
        let g = self.inner.lock().expect("phone connectivity mutex");
        PhoneConnectivitySnapshot {
            status_label: g.status_label.clone(),
            status_tone: g.status_tone.clone(),
            device_name: g.device_name.clone(),
            current_time_label: g.current_time_label.clone(),
            paired: g.paired,
            usb_tether: g.usb_tether,
            usb_companion: g.usb_companion,
            ble_connected: g.ble_connected,
            a2dp_connected: g.a2dp_connected,
            internet_online: g.internet_online,
            battery_label: g.battery_label.clone(),
            battery_percent: g.battery_percent,
            battery_charging: g.battery_charging,
            media_status: g.media_status.clone(),
            media_title: g.media_title.clone(),
            media_artist: g.media_artist.clone(),
            media_album: g.media_album.clone(),
            media_progress_label: g.media_progress_label.clone(),
            notifications: g.notifications.clone(),
            last_nav_handoff: g.last_nav_handoff.clone(),
            last_auth_result: g.last_auth_result.clone(),
            last_auth_tone: g.last_auth_tone.clone(),
            last_action: g.last_action.clone(),
            location_status: g.location_status.clone(),
            location_tone: g.location_tone.clone(),
            location_source: g.location_source.clone(),
            location_device: g.location_device.clone(),
            lat_label: g.lat_label.clone(),
            lon_label: g.lon_label.clone(),
            speed_label: g.speed_label.clone(),
            heading_label: g.heading_label.clone(),
            accuracy_label: g.accuracy_label.clone(),
            satellites_label: g.satellites_label.clone(),
            location_stale: g.location_stale,
        }
    }

    pub fn refresh_passive(&self) {
        if let Ok(PhoneResponse::State { state }) =
            query_phone(&self.sandbox, false, &PhoneRequest::GetState)
        {
            let mut g = self.inner.lock().expect("phone connectivity mutex");
            g.phone_daemon_seen = true;
            apply_phone_state(&mut g, &state);
        } else {
            let mut g = self.inner.lock().expect("phone connectivity mutex");
            if !g.phone_daemon_seen {
                g.status_label = "Daemon Offline".to_owned();
                g.status_tone = "warn".to_owned();
            }
        }

        if let Ok(LocResponse::State { state }) =
            query_location(&self.sandbox, &LocRequest::GetState)
        {
            let mut g = self.inner.lock().expect("phone connectivity mutex");
            g.location_daemon_seen = true;
            apply_location_state(&mut g, &state);
        } else {
            let mut g = self.inner.lock().expect("phone connectivity mutex");
            if !g.location_daemon_seen {
                g.location_status = "Daemon Offline".to_owned();
                g.location_tone = "warn".to_owned();
            }
        }
    }

    pub fn handle_command(self: &Arc<Self>, cmd: PhoneConnectivityCommand) -> Result<(), String> {
        match cmd {
            PhoneConnectivityCommand::Refresh => {
                self.refresh_passive();
                Ok(())
            }
            PhoneConnectivityCommand::MediaControl { command } => {
                let parsed = match command.as_str() {
                    "play" => MediaCommand::Play,
                    "pause" => MediaCommand::Pause,
                    "toggle" => MediaCommand::TogglePlayPause,
                    "next" => MediaCommand::Next,
                    "previous" => MediaCommand::Previous,
                    other => return Err(format!("unknown media command '{other}'")),
                };
                self.run_phone_ack(&PhoneRequest::MediaControl { command: parsed })
            }
            PhoneConnectivityCommand::NotificationAction { uid, notif_action } => {
                let parsed = match notif_action.as_str() {
                    "dismiss" => NotificationAction::Dismiss,
                    "positive" => NotificationAction::Positive,
                    "negative" => NotificationAction::Negative,
                    other => return Err(format!("unknown notification action '{other}'")),
                };
                self.run_phone_ack(&PhoneRequest::ActOnNotification {
                    uid,
                    action: parsed,
                })
            }
            PhoneConnectivityCommand::RequestMusicAuth { provider } => {
                let req_id = self.next_auth_req_id.fetch_add(1, Ordering::Relaxed);
                let req = PhoneRequest::RequestAuthHandoff {
                    request_id: req_id,
                    app_id: "org.starship.examples".to_owned(),
                    provider: provider.clone(),
                    scopes: vec!["library.read".to_owned(), "playback.stream".to_owned()],
                    auth_url: format!("https://auth.starship.invalid/{provider}/authorize"),
                };
                match query_phone(&self.sandbox, true, &req) {
                    Ok(PhoneResponse::AuthHandoff { result }) => {
                        let mut g = self.inner.lock().expect("phone connectivity mutex");
                        match result.status {
                            AuthHandoffStatus::Approved => {
                                let tok = result.access_token.as_deref().unwrap_or("<redacted>");
                                g.last_auth_result = format!(
                                    "Approved ({}) -> token={tok} (app={})",
                                    result.provider, result.app_id
                                );
                                g.last_auth_tone = "ok".to_owned();
                            }
                            AuthHandoffStatus::Denied => {
                                g.last_auth_result = format!("Denied: {}", result.detail);
                                g.last_auth_tone = "err".to_owned();
                            }
                            other => {
                                g.last_auth_result = format!("{other:?}: {}", result.detail);
                                g.last_auth_tone = "warn".to_owned();
                            }
                        }
                        g.last_action = result.detail;
                        Ok(())
                    }
                    Ok(other) => {
                        let mut g = self.inner.lock().expect("phone connectivity mutex");
                        g.last_auth_result = format!("Unexpected auth reply: {other:?}");
                        g.last_auth_tone = "warn".to_owned();
                        Ok(())
                    }
                    Err(err) => {
                        let mut g = self.inner.lock().expect("phone connectivity mutex");
                        g.last_auth_result = format!("Auth handoff failed: {err}");
                        g.last_auth_tone = "err".to_owned();
                        Err(err.to_string())
                    }
                }
            }
        }
    }

    fn run_phone_ack(&self, req: &PhoneRequest) -> Result<(), String> {
        match query_phone(&self.sandbox, false, req) {
            Ok(PhoneResponse::Ack { ok, detail }) => {
                {
                    let mut g = self.inner.lock().expect("phone connectivity mutex");
                    g.last_action = if ok {
                        detail
                    } else {
                        format!("Rejected: {detail}")
                    };
                }
                self.refresh_passive();
                Ok(())
            }
            Ok(PhoneResponse::Denied) => {
                let mut g = self.inner.lock().expect("phone connectivity mutex");
                g.last_action = "Denied by AppBroker capability policy".to_owned();
                Ok(())
            }
            Ok(other) => {
                let mut g = self.inner.lock().expect("phone connectivity mutex");
                g.last_action = format!("Unexpected phone response: {other:?}");
                Ok(())
            }
            Err(err) => {
                let mut g = self.inner.lock().expect("phone connectivity mutex");
                g.last_action = format!("Phone IPC error: {err}");
                Err(err.to_string())
            }
        }
    }
}

fn apply_phone_state(g: &mut StateInner, state: &PhoneState) {
    g.paired = state.paired;
    g.device_name = state
        .device_name
        .clone()
        .unwrap_or_else(|| "Unpaired".to_owned());
    g.current_time_label = state
        .current_time_iso
        .clone()
        .unwrap_or_else(|| "—".to_owned());
    g.usb_tether = state.transports.usb_tether;
    g.usb_companion = state.transports.usb_companion;
    g.ble_connected = state.transports.ble_connected;
    g.a2dp_connected = state.transports.a2dp_connected;
    g.internet_online = state.transports.internet_online;

    if state.transports.usb_companion && state.transports.ble_connected {
        g.status_label = format!("{} (Wired+BT)", g.device_name);
        g.status_tone = "ok".to_owned();
    } else if state.transports.usb_companion
        || state.transports.ble_connected
        || state.transports.usb_tether
    {
        g.status_label = format!("{} (Partial)", g.device_name);
        g.status_tone = "info".to_owned();
    } else {
        g.status_label = "Waiting for iPhone".to_owned();
        g.status_tone = "warn".to_owned();
    }

    if let Some(bat) = state.battery {
        g.battery_percent = bat.percent;
        g.battery_charging = bat.charging;
        g.battery_label = if bat.charging {
            format!("{}% · Charging", bat.percent)
        } else {
            format!("{}%", bat.percent)
        };
    } else {
        g.battery_percent = 0;
        g.battery_charging = false;
        g.battery_label = "—".to_owned();
    }

    if let Some(media) = &state.media {
        g.media_status = match media.status {
            PlaybackStatus::Playing => "Playing".to_owned(),
            PlaybackStatus::Paused => "Paused".to_owned(),
            PlaybackStatus::Stopped => "Stopped".to_owned(),
        };
        g.media_title = media.title.clone();
        g.media_artist = media.artist.clone();
        g.media_album = media.album.clone();
        g.media_progress_label = format!(
            "{} / {}",
            format_mm_ss(media.position_ms),
            format_mm_ss(media.duration_ms)
        );
    } else {
        g.media_status = "Stopped".to_owned();
        g.media_title = "No active playback".to_owned();
        g.media_artist = "—".to_owned();
        g.media_album = "—".to_owned();
        g.media_progress_label = "0:00 / 0:00".to_owned();
    }

    g.notifications = state
        .notifications
        .iter()
        .map(|n| NotificationRow {
            uid: n.uid,
            app_name: n.app_name.clone(),
            title: n.title.clone(),
            message: n.message.clone(),
            category: match n.category {
                NotificationCategory::IncomingCall => "CALL",
                NotificationCategory::MissedCall => "MISSED",
                NotificationCategory::Message => "MSG",
                NotificationCategory::Navigation => "NAV",
                NotificationCategory::Calendar => "CAL",
                NotificationCategory::Social => "SOCIAL",
                NotificationCategory::Other => "INFO",
            },
            positive_label: n
                .positive_label
                .clone()
                .unwrap_or_else(|| "Accept".to_owned()),
            negative_label: n
                .negative_label
                .clone()
                .unwrap_or_else(|| "Dismiss".to_owned()),
        })
        .collect();

    if let Some(h) = &state.last_navigation_handoff {
        g.last_nav_handoff = format!(
            "#{} '{}' ({:.4}, {:.4}) -> {}",
            h.handoff_id, h.label, h.lat, h.lon, h.target_app_id
        );
    }
}

fn apply_location_state(g: &mut StateInner, state: &LocationState) {
    g.location_stale = state.stale;
    g.location_device = state
        .device
        .clone()
        .unwrap_or_else(|| "No GNSS device".to_owned());

    if state.stale {
        g.location_status = "Stale Fix".to_owned();
        g.location_tone = "warn".to_owned();
    } else if state.source_ready && state.fix.is_some() {
        g.location_status = "3D Fix".to_owned();
        g.location_tone = "ok".to_owned();
    } else if state.source_ready {
        g.location_status = "Acquiring".to_owned();
        g.location_tone = "info".to_owned();
    } else {
        g.location_status = "No GNSS".to_owned();
        g.location_tone = "warn".to_owned();
    }

    if let Some(fix) = &state.fix {
        g.location_source = match fix.source {
            LocationSourceKind::HardwareGnss => "Hardware GNSS (NMEA 0183)".to_owned(),
            LocationSourceKind::Companion => "iPhone CoreLocation".to_owned(),
        };
        let quality = match fix.quality {
            FixQuality::Fix3D => "3D",
            FixQuality::Fix2D => "2D",
            FixQuality::NoFix => "No Fix",
        };
        g.lat_label = format!("{:.5}°", fix.lat);
        g.lon_label = format!("{:.5}°", fix.lon);
        g.speed_label = format!("{:.1} km/h", fix.speed_mps * 3.6);
        g.heading_label = format!("{:.0}°", fix.heading_deg);
        g.accuracy_label = format!("±{:.1} m ({quality})", fix.accuracy_m);
        g.satellites_label = fix
            .satellites
            .map(|s| format!("{s} sats"))
            .unwrap_or_else(|| "—".to_owned());
    }
}

fn format_mm_ss(ms: u64) -> String {
    let total_secs = ms / 1000;
    format!("{}:{:02}", total_secs / 60, total_secs % 60)
}

fn resolve_phone_socket() -> PathBuf {
    if let Some(p) = env::var_os("STARSHIP_PHONE_LOCAL_SOCKET") {
        return PathBuf::from(p);
    }
    if let Some(dir) = env::var_os("XDG_RUNTIME_DIR") {
        return PathBuf::from(dir).join(PHONE_SOCKET);
    }
    PathBuf::from("/run/starship-phone").join(PHONE_SOCKET)
}

fn resolve_location_socket() -> PathBuf {
    if let Some(p) = env::var_os("STARSHIP_LOCATION_LOCAL_SOCKET") {
        return PathBuf::from(p);
    }
    if let Some(dir) = env::var_os("XDG_RUNTIME_DIR") {
        return PathBuf::from(dir).join(LOCATION_SOCKET);
    }
    PathBuf::from("/run/starship-phone").join(LOCATION_SOCKET)
}

fn connect_phone(sandbox: &AppSandboxModule, auth_only: bool) -> io::Result<UnixStream> {
    if sandbox.is_broker_active() {
        if auth_only {
            sandbox.request_companion_auth_stream()
        } else {
            sandbox.request_phone_stream()
        }
    } else {
        UnixStream::connect(resolve_phone_socket())
    }
}

fn connect_location(sandbox: &AppSandboxModule) -> io::Result<UnixStream> {
    if sandbox.is_broker_active() {
        sandbox.request_location_stream()
    } else {
        UnixStream::connect(resolve_location_socket())
    }
}

fn query_phone(
    sandbox: &AppSandboxModule,
    auth_only: bool,
    req: &PhoneRequest,
) -> io::Result<PhoneResponse> {
    let mut stream = connect_phone(sandbox, auth_only)?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    stream.write_all(&encode_phone(req)?)?;
    let mut hdr = [0u8; 4];
    stream.read_exact(&mut hdr)?;
    let len = checked_phone_len(u32::from_be_bytes(hdr))?;
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body)?;
    decode_phone(&body)
}

fn query_location(sandbox: &AppSandboxModule, req: &LocRequest) -> io::Result<LocResponse> {
    let mut stream = connect_location(sandbox)?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    stream.write_all(&encode_loc(req)?)?;
    let mut hdr = [0u8; 4];
    stream.read_exact(&mut hdr)?;
    let len = checked_loc_len(u32::from_be_bytes(hdr))?;
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body)?;
    decode_loc(&body)
}
