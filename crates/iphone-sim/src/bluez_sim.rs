//! Simulated BlueZ (`org.bluez`) peripheral running on an unprivileged private `dbus-daemon`.

use crate::wire_log::{format_hex, WireLog};
use anyhow::{bail, Context, Result};
use starship_protocol::{
    ancs::{
        decode_get_notification_attributes, decode_perform_notification_action,
        encode_battery_level, encode_notification_attributes_response, CategoryId, CurrentTime,
        EventId, NotificationAttributeId, NotificationSourceEvent, ANCS_CONTROL_POINT_UUID,
        ANCS_DATA_SOURCE_UUID, ANCS_NOTIFICATION_SOURCE_UUID, ANCS_SERVICE_UUID,
        BAS_BATTERY_LEVEL_UUID, BAS_SERVICE_UUID, CTS_CURRENT_TIME_UUID, CTS_SERVICE_UUID,
        EVENT_FLAG_NEGATIVE_ACTION, EVENT_FLAG_POSITIVE_ACTION, EVENT_FLAG_PRE_EXISTING,
    },
    phone_ipc::NotificationCategory,
};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc;
use zbus::{
    interface,
    object_server::SignalEmitter,
    zvariant::{OwnedValue, Value},
    Connection,
};

const PATH_ADAPTER: &str = "/org/bluez/hci0";
const PATH_DEVICE: &str = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF";
const PATH_ANCS_SVC: &str = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF/service0010";
const PATH_ANCS_NS: &str = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF/service0010/char0011";
const PATH_ANCS_CP: &str = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF/service0010/char0012";
const PATH_ANCS_DS: &str = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF/service0010/char0013";
const PATH_BAS_SVC: &str = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF/service0020";
const PATH_BAS_LEVEL: &str = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF/service0020/char0021";
const PATH_CTS_SVC: &str = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF/service0030";
const PATH_CTS_TIME: &str = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF/service0030/char0031";
const PATH_PLAYER: &str = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF/player0";

/// Realistic 20-byte BLE ATT MTU chunking for ANCS Data Source notifications.
const BLE_ATT_CHUNK_SIZE: usize = 20;

#[derive(Clone, Debug)]
pub struct SimNotification {
    pub uid: u32,
    pub app_id: String,
    pub title: String,
    pub subtitle: String,
    pub message: String,
    pub category: CategoryId,
    pub positive_label: String,
    pub negative_label: String,
}

#[derive(Clone, Debug)]
pub struct SimTrack {
    pub title: &'static str,
    pub artist: &'static str,
    pub album: &'static str,
    pub duration_ms: u32,
}

pub const PLAYLIST: &[SimTrack] = &[
    SimTrack {
        title: "Midnight City",
        artist: "M83",
        album: "Hurry Up, We're Dreaming",
        duration_ms: 243_000,
    },
    SimTrack {
        title: "Nightcall",
        artist: "Kavinsky",
        album: "OutRun",
        duration_ms: 258_000,
    },
    SimTrack {
        title: "Resonance",
        artist: "HOME",
        album: "Odyssey",
        duration_ms: 212_000,
    },
];

#[derive(Clone, Debug)]
pub struct BluezSimState {
    pub device_name: String,
    pub connected: bool,
    pub battery_percent: u8,
    pub notifications: Vec<SimNotification>,
    pub next_uid: u32,
    pub media_status: String,
    pub track_index: usize,
    pub position_ms: u32,
}

impl Default for BluezSimState {
    fn default() -> Self {
        Self {
            device_name: "iPhone 16 Pro".to_owned(),
            connected: true,
            battery_percent: 84,
            notifications: vec![
                SimNotification {
                    uid: 101,
                    app_id: "com.apple.MobileSMS".to_owned(),
                    title: "Alex".to_owned(),
                    subtitle: String::new(),
                    message: "Meet at the Ferry Building at 6pm?".to_owned(),
                    category: CategoryId::Social,
                    positive_label: "Reply".to_owned(),
                    negative_label: "Clear".to_owned(),
                },
                SimNotification {
                    uid: 102,
                    app_id: "com.apple.mobilecal".to_owned(),
                    title: "Service Appointment".to_owned(),
                    subtitle: "In 25 min".to_owned(),
                    message: "Tire rotation at Starship Service Bay 2".to_owned(),
                    category: CategoryId::Schedule,
                    positive_label: "Snooze".to_owned(),
                    negative_label: "Dismiss".to_owned(),
                },
            ],
            next_uid: 103,
            media_status: "playing".to_owned(),
            track_index: 0,
            position_ms: 42_000,
        }
    }
}

pub enum BluezSimEvent {
    SetConnected(bool),
    SetBattery(u8),
    PushNotification {
        app_id: String,
        title: String,
        message: String,
        category: NotificationCategory,
        positive_label: Option<String>,
        negative_label: Option<String>,
    },
    MediaAction(String),
}

enum InternalCharSignal {
    AncsNotifSource {
        bytes: Vec<u8>,
        summary: String,
    },
    AncsDataSourceChunks {
        uid: u32,
        chunks: Vec<Vec<u8>>,
        full_bytes: Vec<u8>,
    },
    ReplayPreExistingAncs,
}

fn current_cts_bytes() -> Vec<u8> {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    CurrentTime::from_unix_secs(secs).encode().to_vec()
}

fn build_track_dict(track: &SimTrack) -> HashMap<String, OwnedValue> {
    let mut map = HashMap::new();
    map.insert(
        "Title".to_owned(),
        Value::from(track.title).try_to_owned().unwrap(),
    );
    map.insert(
        "Artist".to_owned(),
        Value::from(track.artist).try_to_owned().unwrap(),
    );
    map.insert(
        "Album".to_owned(),
        Value::from(track.album).try_to_owned().unwrap(),
    );
    map.insert(
        "Duration".to_owned(),
        Value::from(track.duration_ms).try_to_owned().unwrap(),
    );
    map
}

// ---------------------------------------------------------------------------
// D-Bus interfaces exported under `org.bluez`
// ---------------------------------------------------------------------------

struct Adapter1;

#[interface(name = "org.bluez.Adapter1")]
impl Adapter1 {
    #[zbus(property)]
    fn address(&self) -> &'static str {
        "00:1A:7D:DA:71:13"
    }

    #[zbus(property)]
    fn alias(&self) -> &'static str {
        "Starship Infotainment"
    }

    #[zbus(property)]
    fn powered(&self) -> bool {
        true
    }
}

struct Device1 {
    state: Arc<Mutex<BluezSimState>>,
}

#[interface(name = "org.bluez.Device1")]
impl Device1 {
    #[zbus(property)]
    fn address(&self) -> &'static str {
        "AA:BB:CC:DD:EE:FF"
    }

    #[zbus(property)]
    fn name(&self) -> String {
        self.state.lock().unwrap().device_name.clone()
    }

    #[zbus(property)]
    fn alias(&self) -> String {
        self.state.lock().unwrap().device_name.clone()
    }

    #[zbus(property)]
    fn paired(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn trusted(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn connected(&self) -> bool {
        self.state.lock().unwrap().connected
    }
}

struct GattService1 {
    uuid: String,
}

#[interface(name = "org.bluez.GattService1")]
impl GattService1 {
    #[zbus(property, name = "UUID")]
    fn uuid(&self) -> &str {
        &self.uuid
    }

    #[zbus(property)]
    fn primary(&self) -> bool {
        true
    }
}

enum CharRole {
    AncsNotifSource,
    AncsControlPoint,
    AncsDataSource,
    BasBattery,
    CtsTime,
}

struct GattCharacteristic1 {
    uuid: String,
    flags: Vec<String>,
    role: CharRole,
    value: Arc<Mutex<Vec<u8>>>,
    state: Arc<Mutex<BluezSimState>>,
    internal_tx: mpsc::UnboundedSender<InternalCharSignal>,
    wire_log: WireLog,
}

#[interface(name = "org.bluez.GattCharacteristic1")]
impl GattCharacteristic1 {
    #[zbus(property, name = "UUID")]
    fn uuid(&self) -> &str {
        &self.uuid
    }

    #[zbus(property)]
    fn flags(&self) -> Vec<String> {
        self.flags.clone()
    }

    #[zbus(property)]
    fn value(&self) -> Vec<u8> {
        match self.role {
            CharRole::BasBattery => {
                encode_battery_level(self.state.lock().unwrap().battery_percent).to_vec()
            }
            CharRole::CtsTime => current_cts_bytes(),
            _ => self.value.lock().unwrap().clone(),
        }
    }

    async fn read_value(&self, _options: HashMap<String, OwnedValue>) -> Vec<u8> {
        let val = self.value();
        match self.role {
            CharRole::BasBattery => {
                self.wire_log.push(
                    "BLE",
                    "CAR -> SIM",
                    format!("BAS 0x2A19 ReadValue -> {}%", val.first().copied().unwrap_or(0)),
                    format_hex(&val),
                    val.len(),
                );
            }
            CharRole::CtsTime => {
                let iso = CurrentTime::decode(&val)
                    .map(|c| c.to_iso8601())
                    .unwrap_or_else(|| "invalid".to_owned());
                self.wire_log.push(
                    "BLE",
                    "CAR -> SIM",
                    format!("CTS 0x2A2B ReadValue -> {iso}"),
                    format_hex(&val),
                    val.len(),
                );
            }
            _ => {}
        }
        val
    }

    async fn write_value(&self, value: Vec<u8>, _options: HashMap<String, OwnedValue>) {
        if !matches!(self.role, CharRole::AncsControlPoint) {
            return;
        }
        if let Some((uid, req_attrs)) = decode_get_notification_attributes(&value) {
            self.wire_log.push(
                "ANCS",
                "CAR -> SIM",
                format!(
                    "ControlPoint GetNotificationAttributes (uid={uid}, {} attrs)",
                    req_attrs.len()
                ),
                format_hex(&value),
                value.len(),
            );
            let notif = {
                let g = self.state.lock().unwrap();
                g.notifications.iter().find(|n| n.uid == uid).cloned()
            };
            if let Some(n) = notif {
                let mut pairs: Vec<(NotificationAttributeId, String)> = Vec::new();
                for (attr, max_len) in req_attrs {
                    let mut val = match attr {
                        NotificationAttributeId::AppIdentifier => n.app_id.clone(),
                        NotificationAttributeId::Title => n.title.clone(),
                        NotificationAttributeId::Subtitle => n.subtitle.clone(),
                        NotificationAttributeId::Message => n.message.clone(),
                        NotificationAttributeId::MessageSize => n.message.len().to_string(),
                        NotificationAttributeId::Date => "20261210T233000".to_owned(),
                        NotificationAttributeId::PositiveActionLabel => n.positive_label.clone(),
                        NotificationAttributeId::NegativeActionLabel => n.negative_label.clone(),
                    };
                    if let Some(limit) = max_len {
                        val.truncate(limit as usize);
                    }
                    pairs.push((attr, val));
                }
                let refs: Vec<(NotificationAttributeId, &str)> =
                    pairs.iter().map(|(a, s)| (*a, s.as_str())).collect();
                let full_resp = encode_notification_attributes_response(uid, &refs);
                let chunks: Vec<Vec<u8>> = full_resp
                    .chunks(BLE_ATT_CHUNK_SIZE)
                    .map(|c| c.to_vec())
                    .collect();
                let _ = self
                    .internal_tx
                    .send(InternalCharSignal::AncsDataSourceChunks {
                        uid,
                        chunks,
                        full_bytes: full_resp,
                    });
            }
        } else if let Some((uid, action)) = decode_perform_notification_action(&value) {
            self.wire_log.push(
                "ANCS",
                "CAR -> SIM",
                format!("ControlPoint PerformNotificationAction (uid={uid}, action={action:?})"),
                format_hex(&value),
                value.len(),
            );
            let removed = {
                let mut g = self.state.lock().unwrap();
                let before = g.notifications.len();
                let cat = g
                    .notifications
                    .iter()
                    .find(|n| n.uid == uid)
                    .map(|n| n.category)
                    .unwrap_or(CategoryId::Other);
                g.notifications.retain(|n| n.uid != uid);
                (g.notifications.len() != before).then_some(cat)
            };
            if let Some(category_id) = removed {
                let ev = NotificationSourceEvent {
                    event_id: EventId::NotificationRemoved,
                    event_flags: 0,
                    category_id,
                    category_count: 0,
                    notification_uid: uid,
                };
                let _ = self
                    .internal_tx
                    .send(InternalCharSignal::AncsNotifSource {
                        bytes: ev.encode().to_vec(),
                        summary: format!("NotificationSource Removed (uid={uid})"),
                    });
            }
        }
    }

    async fn start_notify(&self) {
        if matches!(self.role, CharRole::AncsNotifSource) {
            self.wire_log.push(
                "ANCS",
                "CAR -> SIM",
                "StartNotify on ANCS Notification Source",
                format!("UUID: {}", self.uuid),
                0,
            );
            let _ = self.internal_tx.send(InternalCharSignal::ReplayPreExistingAncs);
        }
    }

    async fn stop_notify(&self) {}
}

struct MediaPlayer1 {
    state: Arc<Mutex<BluezSimState>>,
    wire_log: WireLog,
}

#[interface(name = "org.bluez.MediaPlayer1")]
impl MediaPlayer1 {
    #[zbus(property)]
    fn status(&self) -> String {
        self.state.lock().unwrap().media_status.clone()
    }

    #[zbus(property)]
    fn position(&self) -> u32 {
        self.state.lock().unwrap().position_ms
    }

    #[zbus(property)]
    fn track(&self) -> HashMap<String, OwnedValue> {
        let idx = self.state.lock().unwrap().track_index % PLAYLIST.len();
        build_track_dict(&PLAYLIST[idx])
    }

    async fn play(&self, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) {
        {
            self.state.lock().unwrap().media_status = "playing".to_owned();
        }
        self.wire_log.push(
            "AVRCP",
            "CAR -> SIM",
            "MediaPlayer1.Play()",
            "Status -> playing",
            0,
        );
        let _ = self.status_changed(&emitter).await;
    }

    async fn pause(&self, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) {
        {
            self.state.lock().unwrap().media_status = "paused".to_owned();
        }
        self.wire_log.push(
            "AVRCP",
            "CAR -> SIM",
            "MediaPlayer1.Pause()",
            "Status -> paused",
            0,
        );
        let _ = self.status_changed(&emitter).await;
    }

    async fn next(&self, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) {
        let track = {
            let mut g = self.state.lock().unwrap();
            g.track_index = (g.track_index + 1) % PLAYLIST.len();
            g.position_ms = 0;
            &PLAYLIST[g.track_index]
        };
        self.wire_log.push(
            "AVRCP",
            "CAR -> SIM",
            format!("MediaPlayer1.Next() -> {} — {}", track.title, track.artist),
            format!("Album: {}\nDuration: {} ms", track.album, track.duration_ms),
            0,
        );
        let _ = self.track_changed(&emitter).await;
        let _ = self.position_changed(&emitter).await;
    }

    async fn previous(&self, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) {
        let track = {
            let mut g = self.state.lock().unwrap();
            g.track_index = (g.track_index + PLAYLIST.len() - 1) % PLAYLIST.len();
            g.position_ms = 0;
            &PLAYLIST[g.track_index]
        };
        self.wire_log.push(
            "AVRCP",
            "CAR -> SIM",
            format!("MediaPlayer1.Previous() -> {} — {}", track.title, track.artist),
            format!("Album: {}\nDuration: {} ms", track.album, track.duration_ms),
            0,
        );
        let _ = self.track_changed(&emitter).await;
        let _ = self.position_changed(&emitter).await;
    }
}

// ---------------------------------------------------------------------------
// Private unprivileged `dbus-daemon` lifecycle
// ---------------------------------------------------------------------------

struct PrivateDbusDaemon {
    child: Child,
    bus_path: PathBuf,
    conf_path: PathBuf,
}

impl PrivateDbusDaemon {
    fn spawn(bus_path: &Path) -> Result<Self> {
        let _ = fs::remove_file(bus_path);
        let conf_path = bus_path.with_extension("conf");
        let xml = format!(
            r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:path={}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#,
            bus_path.display()
        );
        fs::write(&conf_path, xml)
            .with_context(|| format!("write dbus config {}", conf_path.display()))?;

        let child = Command::new("dbus-daemon")
            .arg(format!("--config-file={}", conf_path.display()))
            .arg("--nofork")
            .arg("--nopidfile")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("spawn private dbus-daemon (is dbus installed?)")?;

        Ok(Self {
            child,
            bus_path: bus_path.to_path_buf(),
            conf_path,
        })
    }
}

impl Drop for PrivateDbusDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.bus_path);
        let _ = fs::remove_file(&self.conf_path);
    }
}

async fn emit_char_value(
    conn: &Connection,
    path: &str,
    storage: &Arc<Mutex<Vec<u8>>>,
    bytes: Vec<u8>,
) {
    *storage.lock().unwrap() = bytes;
    if let Ok(iface_ref) = conn
        .object_server()
        .interface::<_, GattCharacteristic1>(path)
        .await
    {
        let _ = iface_ref
            .get()
            .await
            .value_changed(iface_ref.signal_emitter())
            .await;
    }
}

/// Runs the simulated `org.bluez` D-Bus service on a private `dbus-daemon` at `bus_path`.
pub async fn run(
    bus_path: PathBuf,
    state: Arc<Mutex<BluezSimState>>,
    mut event_rx: mpsc::Receiver<BluezSimEvent>,
    wire_log: WireLog,
) -> Result<()> {
    let _daemon = PrivateDbusDaemon::spawn(&bus_path)?;
    let address = format!("unix:path={}", bus_path.display());

    let mut conn = None;
    for _ in 0..100 {
        if let Ok(c) = zbus::connection::Builder::address(address.as_str())?
            .build()
            .await
        {
            conn = Some(c);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let Some(conn) = conn else {
        bail!("timed out waiting for private dbus-daemon at {address}");
    };

    let (internal_tx, mut internal_rx) = mpsc::unbounded_channel::<InternalCharSignal>();
    let ns_val = Arc::new(Mutex::new(Vec::<u8>::new()));
    let cp_val = Arc::new(Mutex::new(Vec::<u8>::new()));
    let ds_val = Arc::new(Mutex::new(Vec::<u8>::new()));
    let bas_val = Arc::new(Mutex::new(vec![state.lock().unwrap().battery_percent]));
    let cts_val = Arc::new(Mutex::new(current_cts_bytes()));

    let server = conn.object_server();
    server.at("/", zbus::fdo::ObjectManager).await?;
    server.at(PATH_ADAPTER, Adapter1).await?;
    server
        .at(
            PATH_DEVICE,
            Device1 {
                state: Arc::clone(&state),
            },
        )
        .await?;
    server
        .at(
            PATH_ANCS_SVC,
            GattService1 {
                uuid: ANCS_SERVICE_UUID.to_owned(),
            },
        )
        .await?;
    server
        .at(
            PATH_ANCS_NS,
            GattCharacteristic1 {
                uuid: ANCS_NOTIFICATION_SOURCE_UUID.to_owned(),
                flags: vec!["notify".to_owned()],
                role: CharRole::AncsNotifSource,
                value: Arc::clone(&ns_val),
                state: Arc::clone(&state),
                internal_tx: internal_tx.clone(),
                wire_log: wire_log.clone(),
            },
        )
        .await?;
    server
        .at(
            PATH_ANCS_CP,
            GattCharacteristic1 {
                uuid: ANCS_CONTROL_POINT_UUID.to_owned(),
                flags: vec!["write".to_owned()],
                role: CharRole::AncsControlPoint,
                value: Arc::clone(&cp_val),
                state: Arc::clone(&state),
                internal_tx: internal_tx.clone(),
                wire_log: wire_log.clone(),
            },
        )
        .await?;
    server
        .at(
            PATH_ANCS_DS,
            GattCharacteristic1 {
                uuid: ANCS_DATA_SOURCE_UUID.to_owned(),
                flags: vec!["notify".to_owned()],
                role: CharRole::AncsDataSource,
                value: Arc::clone(&ds_val),
                state: Arc::clone(&state),
                internal_tx: internal_tx.clone(),
                wire_log: wire_log.clone(),
            },
        )
        .await?;
    server
        .at(
            PATH_BAS_SVC,
            GattService1 {
                uuid: BAS_SERVICE_UUID.to_owned(),
            },
        )
        .await?;
    server
        .at(
            PATH_BAS_LEVEL,
            GattCharacteristic1 {
                uuid: BAS_BATTERY_LEVEL_UUID.to_owned(),
                flags: vec!["read".to_owned(), "notify".to_owned()],
                role: CharRole::BasBattery,
                value: Arc::clone(&bas_val),
                state: Arc::clone(&state),
                internal_tx: internal_tx.clone(),
                wire_log: wire_log.clone(),
            },
        )
        .await?;
    server
        .at(
            PATH_CTS_SVC,
            GattService1 {
                uuid: CTS_SERVICE_UUID.to_owned(),
            },
        )
        .await?;
    server
        .at(
            PATH_CTS_TIME,
            GattCharacteristic1 {
                uuid: CTS_CURRENT_TIME_UUID.to_owned(),
                flags: vec!["read".to_owned(), "notify".to_owned()],
                role: CharRole::CtsTime,
                value: Arc::clone(&cts_val),
                state: Arc::clone(&state),
                internal_tx,
                wire_log: wire_log.clone(),
            },
        )
        .await?;
    server
        .at(
            PATH_PLAYER,
            MediaPlayer1 {
                state: Arc::clone(&state),
                wire_log: wire_log.clone(),
            },
        )
        .await?;

    conn.request_name("org.bluez").await?;
    wire_log.push(
        "BLE",
        "SIM -> CAR",
        "org.bluez ready (ANCS + BAS + CTS + AVRCP)",
        format!("Private D-Bus: {address}"),
        0,
    );

    let mut media_tick = tokio::time::interval(Duration::from_secs(1));
    media_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            maybe_sig = internal_rx.recv() => {
                let Some(sig) = maybe_sig else { break; };
                match sig {
                    InternalCharSignal::AncsNotifSource { bytes, summary } => {
                        wire_log.push("ANCS", "SIM -> CAR", summary, format_hex(&bytes), bytes.len());
                        emit_char_value(&conn, PATH_ANCS_NS, &ns_val, bytes).await;
                    }
                    InternalCharSignal::AncsDataSourceChunks { uid, chunks, full_bytes } => {
                        wire_log.push(
                            "ANCS",
                            "SIM -> CAR",
                            format!(
                                "DataSource TLV response (uid={uid}, {} bytes in {}x20B BLE chunks)",
                                full_bytes.len(),
                                chunks.len()
                            ),
                            format_hex(&full_bytes),
                            full_bytes.len(),
                        );
                        for chunk in chunks {
                            emit_char_value(&conn, PATH_ANCS_DS, &ds_val, chunk).await;
                        }
                    }
                    InternalCharSignal::ReplayPreExistingAncs => {
                        let existing: Vec<(u32, CategoryId)> = {
                            let g = state.lock().unwrap();
                            g.notifications.iter().map(|n| (n.uid, n.category)).collect()
                        };
                        for (uid, cat) in existing {
                            let ev = NotificationSourceEvent {
                                event_id: EventId::NotificationAdded,
                                event_flags: EVENT_FLAG_PRE_EXISTING
                                    | EVENT_FLAG_POSITIVE_ACTION
                                    | EVENT_FLAG_NEGATIVE_ACTION,
                                category_id: cat,
                                category_count: 1,
                                notification_uid: uid,
                            };
                            let bytes = ev.encode().to_vec();
                            wire_log.push(
                                "ANCS",
                                "SIM -> CAR",
                                format!("NotificationSource Added (uid={uid}, pre-existing)"),
                                format_hex(&bytes),
                                bytes.len(),
                            );
                            emit_char_value(&conn, PATH_ANCS_NS, &ns_val, bytes).await;
                        }
                    }
                }
            }
            maybe_ev = event_rx.recv() => {
                let Some(ev) = maybe_ev else { break; };
                match ev {
                    BluezSimEvent::SetConnected(connected) => {
                        state.lock().unwrap().connected = connected;
                        wire_log.push(
                            "BLE",
                            "SIM -> CAR",
                            format!("Device1.Connected -> {connected}"),
                            format!("Object: {PATH_DEVICE}"),
                            0,
                        );
                        if let Ok(iface_ref) = conn.object_server().interface::<_, Device1>(PATH_DEVICE).await {
                            let _ = iface_ref.get().await.connected_changed(iface_ref.signal_emitter()).await;
                        }
                    }
                    BluezSimEvent::SetBattery(percent) => {
                        let pct = percent.min(100);
                        state.lock().unwrap().battery_percent = pct;
                        let bytes = encode_battery_level(pct).to_vec();
                        wire_log.push(
                            "BLE",
                            "SIM -> CAR",
                            format!("BAS 0x2A19 Notify -> {pct}%"),
                            format_hex(&bytes),
                            bytes.len(),
                        );
                        emit_char_value(&conn, PATH_BAS_LEVEL, &bas_val, bytes).await;
                    }
                    BluezSimEvent::PushNotification {
                        app_id,
                        title,
                        message,
                        category,
                        positive_label,
                        negative_label,
                    } => {
                        let cat_id = CategoryId::from_ipc(category);
                        let uid = {
                            let mut g = state.lock().unwrap();
                            let uid = g.next_uid;
                            g.next_uid += 1;
                            g.notifications.insert(
                                0,
                                SimNotification {
                                    uid,
                                    app_id,
                                    title: title.clone(),
                                    subtitle: String::new(),
                                    message,
                                    category: cat_id,
                                    positive_label: positive_label.unwrap_or_else(|| "Accept".to_owned()),
                                    negative_label: negative_label.unwrap_or_else(|| "Dismiss".to_owned()),
                                },
                            );
                            uid
                        };
                        let ev = NotificationSourceEvent {
                            event_id: EventId::NotificationAdded,
                            event_flags: EVENT_FLAG_POSITIVE_ACTION | EVENT_FLAG_NEGATIVE_ACTION,
                            category_id: cat_id,
                            category_count: 1,
                            notification_uid: uid,
                        };
                        let bytes = ev.encode().to_vec();
                        wire_log.push(
                            "ANCS",
                            "SIM -> CAR",
                            format!("NotificationSource Added (uid={uid}, '{title}')"),
                            format_hex(&bytes),
                            bytes.len(),
                        );
                        emit_char_value(&conn, PATH_ANCS_NS, &ns_val, bytes).await;
                    }
                    BluezSimEvent::MediaAction(action) => {
                        if let Ok(iface_ref) = conn.object_server().interface::<_, MediaPlayer1>(PATH_PLAYER).await {
                            let emitter = iface_ref.signal_emitter();
                            let player = iface_ref.get().await;
                            match action.as_str() {
                                "play" => player.play(emitter.clone()).await,
                                "pause" => player.pause(emitter.clone()).await,
                                "next" => player.next(emitter.clone()).await,
                                "prev" | "previous" => player.previous(emitter.clone()).await,
                                _ => {}
                            }
                        }
                    }
                }
            }
            _ = media_tick.tick() => {
                let (changed_pos, changed_track) = {
                    let mut g = state.lock().unwrap();
                    if g.connected && g.media_status == "playing" {
                        let dur = PLAYLIST[g.track_index % PLAYLIST.len()].duration_ms;
                        g.position_ms += 1000;
                        if g.position_ms >= dur {
                            g.position_ms = 0;
                            g.track_index = (g.track_index + 1) % PLAYLIST.len();
                            (true, true)
                        } else {
                            (true, false)
                        }
                    } else {
                        (false, false)
                    }
                };
                if changed_pos || changed_track {
                    if let Ok(iface_ref) = conn.object_server().interface::<_, MediaPlayer1>(PATH_PLAYER).await {
                        let emitter = iface_ref.signal_emitter();
                        let player = iface_ref.get().await;
                        if changed_track {
                            let _ = player.track_changed(emitter).await;
                        }
                        let _ = player.position_changed(emitter).await;
                    }
                }
            }
        }
    }
    Ok(())
}
