//! Real BlueZ D-Bus (`org.bluez`) client speaking Apple ANCS, BLE BAS (`0x2A19`),
//! BLE CTS (`0x2A2B`), and AVRCP `MediaPlayer1`.

use crate::state::{now_unix_ms, BluezCommand, SharedPhoneState};
use futures_util::StreamExt;
use starship_protocol::{
    ancs::{
        decode_battery_level, encode_get_notification_attributes,
        encode_perform_notification_action, friendly_app_name, ActionId, CategoryId, CurrentTime,
        DataSourceReassembler, EventId, NotificationSourceEvent, ANCS_CONTROL_POINT_UUID,
        ANCS_DATA_SOURCE_UUID, ANCS_NOTIFICATION_SOURCE_UUID, BAS_BATTERY_LEVEL_UUID,
        CTS_CURRENT_TIME_UUID, DEFAULT_REQUESTED_ATTRIBUTES,
    },
    phone_ipc::{
        MediaCommand, MediaState, NotificationAction, PhoneBattery, PhoneNotification,
        PlaybackStatus,
    },
};
use std::{collections::HashMap, time::Duration};
use tokio::sync::mpsc;
use zbus::{
    fdo::ObjectManagerProxy,
    message::Type as MessageType,
    zvariant::{OwnedValue, Value},
    Connection, MatchRule, MessageStream,
};

const BLUEZ_SERVICE: &str = "org.bluez";
const IFACE_DEVICE: &str = "org.bluez.Device1";
const IFACE_GATT_CHAR: &str = "org.bluez.GattCharacteristic1";
const IFACE_MEDIA_PLAYER: &str = "org.bluez.MediaPlayer1";
const RETRY_DELAY: Duration = Duration::from_secs(1);
const MAX_NOTIFICATIONS: usize = 32;

#[derive(Default)]
struct BluezPaths {
    device: Option<String>,
    ancs_notif_source: Option<String>,
    ancs_control_point: Option<String>,
    ancs_data_source: Option<String>,
    bas_battery: Option<String>,
    cts_time: Option<String>,
    media_player: Option<String>,
}

fn val_as_str(val: &OwnedValue) -> Option<String> {
    <&str>::try_from(val).ok().map(str::to_owned)
}

fn val_as_bool(val: &OwnedValue) -> Option<bool> {
    bool::try_from(val).ok()
}

fn val_as_u32(val: &OwnedValue) -> Option<u32> {
    u32::try_from(val).ok()
}

fn val_as_bytes(val: &OwnedValue) -> Option<Vec<u8>> {
    Vec::<u8>::try_from(val.clone()).ok()
}

fn parse_playback_status(s: &str) -> PlaybackStatus {
    match s.to_ascii_lowercase().as_str() {
        "playing" => PlaybackStatus::Playing,
        "paused" => PlaybackStatus::Paused,
        _ => PlaybackStatus::Stopped,
    }
}

fn apply_media_props(
    shared: &SharedPhoneState,
    props: &HashMap<String, OwnedValue>,
) {
    shared.update(|state| {
        state.transports.a2dp_connected = true;
        let media = state.media.get_or_insert_with(MediaState::default);
        if let Some(status) = props.get("Status").and_then(val_as_str) {
            media.status = parse_playback_status(&status);
        }
        if let Some(pos) = props.get("Position").and_then(val_as_u32) {
            media.position_ms = pos as u64;
        }
        if let Some(track_val) = props.get("Track") {
            if let Ok(dict) = HashMap::<String, OwnedValue>::try_from(track_val.clone()) {
                if let Some(title) = dict.get("Title").and_then(val_as_str) {
                    media.title = title;
                }
                if let Some(artist) = dict.get("Artist").and_then(val_as_str) {
                    media.artist = artist;
                }
                if let Some(album) = dict.get("Album").and_then(val_as_str) {
                    media.album = album;
                }
                if let Some(dur) = dict.get("Duration").and_then(val_as_u32) {
                    media.duration_ms = dur as u64;
                }
            }
        }
    });
}

fn apply_device_props(
    shared: &SharedPhoneState,
    props: &HashMap<String, OwnedValue>,
) {
    shared.update(|state| {
        if let Some(connected) = props.get("Connected").and_then(val_as_bool) {
            state.transports.ble_connected = connected;
            state.paired = connected || state.transports.usb_companion;
            if !connected {
                state.transports.a2dp_connected = false;
                state.media = None;
                state.notifications.clear();
                state.current_time_iso = None;
                if !state.transports.usb_companion {
                    state.battery = None;
                    state.device_name = None;
                }
            }
        }
        if let Some(name) = props
            .get("Alias")
            .or_else(|| props.get("Name"))
            .and_then(val_as_str)
        {
            if !name.trim().is_empty() && state.transports.ble_connected {
                state.device_name = Some(name);
            }
        }
    });
}

async fn start_notify(conn: &Connection, path: &str) {
    let _ = conn
        .call_method(
            Some(BLUEZ_SERVICE),
            path,
            Some(IFACE_GATT_CHAR),
            "StartNotify",
            &(),
        )
        .await;
}

async fn read_char_value(conn: &Connection, path: &str) -> Option<Vec<u8>> {
    let opts: HashMap<&str, Value<'_>> = HashMap::new();
    let msg = conn
        .call_method(
            Some(BLUEZ_SERVICE),
            path,
            Some(IFACE_GATT_CHAR),
            "ReadValue",
            &(opts,),
        )
        .await
        .ok()?;
    msg.body().deserialize::<Vec<u8>>().ok()
}

async fn write_char_value(conn: &Connection, path: &str, data: &[u8]) -> Result<(), String> {
    let opts: HashMap<&str, Value<'_>> = HashMap::new();
    conn.call_method(
        Some(BLUEZ_SERVICE),
        path,
        Some(IFACE_GATT_CHAR),
        "WriteValue",
        &(data, opts),
    )
    .await
    .map(|_| ())
    .map_err(|err| err.to_string())
}

fn apply_bas_bytes(shared: &SharedPhoneState, bytes: &[u8]) {
    if let Some(percent) = decode_battery_level(bytes) {
        shared.update(|state| {
            let charging = state
                .battery
                .map(|b| b.charging)
                .unwrap_or(state.transports.usb_companion);
            state.battery = Some(PhoneBattery { percent, charging });
        });
    }
}

fn apply_cts_bytes(shared: &SharedPhoneState, bytes: &[u8]) {
    if let Some(ct) = CurrentTime::decode(bytes) {
        shared.update(|state| {
            state.current_time_iso = Some(ct.to_iso8601());
        });
    }
}

async fn subscribe_discovered_characteristics(
    conn: &Connection,
    paths: &BluezPaths,
    shared: &SharedPhoneState,
) {
    // Per Apple ANCS spec, subscribe to Data Source BEFORE Notification Source.
    if let Some(path) = paths.ancs_data_source.as_deref() {
        start_notify(conn, path).await;
    }
    if let Some(path) = paths.ancs_notif_source.as_deref() {
        start_notify(conn, path).await;
    }
    if let Some(path) = paths.bas_battery.as_deref() {
        if let Some(bytes) = read_char_value(conn, path).await {
            apply_bas_bytes(shared, &bytes);
        }
        start_notify(conn, path).await;
    }
    if let Some(path) = paths.cts_time.as_deref() {
        if let Some(bytes) = read_char_value(conn, path).await {
            apply_cts_bytes(shared, &bytes);
        }
        start_notify(conn, path).await;
    }
}

fn register_interfaces(
    path: &str,
    ifaces: &HashMap<String, HashMap<String, OwnedValue>>,
    paths: &mut BluezPaths,
    shared: &SharedPhoneState,
) -> bool {
    let mut new_gatt = false;
    if let Some(props) = ifaces.get(IFACE_DEVICE) {
        paths.device = Some(path.to_owned());
        apply_device_props(shared, props);
    }
    if let Some(props) = ifaces.get(IFACE_GATT_CHAR) {
        if let Some(uuid) = props.get("UUID").and_then(val_as_str) {
            match uuid.to_ascii_lowercase().as_str() {
                ANCS_NOTIFICATION_SOURCE_UUID => {
                    paths.ancs_notif_source = Some(path.to_owned());
                    new_gatt = true;
                }
                ANCS_CONTROL_POINT_UUID => {
                    paths.ancs_control_point = Some(path.to_owned());
                }
                ANCS_DATA_SOURCE_UUID => {
                    paths.ancs_data_source = Some(path.to_owned());
                    new_gatt = true;
                }
                BAS_BATTERY_LEVEL_UUID => {
                    paths.bas_battery = Some(path.to_owned());
                    new_gatt = true;
                }
                CTS_CURRENT_TIME_UUID => {
                    paths.cts_time = Some(path.to_owned());
                    new_gatt = true;
                }
                _ => {}
            }
        }
    }
    if let Some(props) = ifaces.get(IFACE_MEDIA_PLAYER) {
        paths.media_player = Some(path.to_owned());
        apply_media_props(shared, props);
    }
    new_gatt
}

async fn connect_bus(bus_address: Option<&str>) -> zbus::Result<Connection> {
    if let Some(addr) = bus_address {
        zbus::connection::Builder::address(addr)?.build().await
    } else {
        Connection::system().await
    }
}

async fn handle_command(
    conn: Option<&Connection>,
    paths: &BluezPaths,
    shared: &SharedPhoneState,
    cmd: BluezCommand,
) {
    match cmd {
        BluezCommand::MediaControl { command, reply } => {
            let (Some(conn), Some(player_path)) = (conn, paths.media_player.as_deref()) else {
                let _ = reply.send((false, "no BlueZ MediaPlayer1 connected".to_owned()));
                return;
            };
            let method = match command {
                MediaCommand::Play => "Play",
                MediaCommand::Pause => "Pause",
                MediaCommand::Next => "Next",
                MediaCommand::Previous => "Previous",
                MediaCommand::TogglePlayPause => {
                    let is_playing = shared
                        .snapshot()
                        .media
                        .as_ref()
                        .map(|m| m.status == PlaybackStatus::Playing)
                        .unwrap_or(false);
                    if is_playing {
                        "Pause"
                    } else {
                        "Play"
                    }
                }
            };
            let res = conn
                .call_method(
                    Some(BLUEZ_SERVICE),
                    player_path,
                    Some(IFACE_MEDIA_PLAYER),
                    method,
                    &(),
                )
                .await;
            match res {
                Ok(_) => {
                    let _ = reply.send((true, format!("AVRCP {method}")));
                }
                Err(err) => {
                    let _ = reply.send((false, format!("AVRCP {method} failed: {err}")));
                }
            }
        }
        BluezCommand::ActOnNotification { uid, action, reply } => {
            let (Some(conn), Some(cp_path)) = (conn, paths.ancs_control_point.as_deref()) else {
                let _ = reply.send((false, "no ANCS Control Point connected".to_owned()));
                return;
            };
            let action_id = match action {
                NotificationAction::Positive => ActionId::Positive,
                NotificationAction::Negative | NotificationAction::Dismiss => ActionId::Negative,
            };
            let bytes = encode_perform_notification_action(uid, action_id);
            match write_char_value(conn, cp_path, &bytes).await {
                Ok(()) => {
                    let _ = reply.send((true, format!("ANCS action {action:?} sent for uid {uid}")));
                }
                Err(err) => {
                    let _ = reply.send((false, format!("ANCS Control Point write failed: {err}")));
                }
            }
        }
    }
}

/// Runs the real BlueZ D-Bus client (ANCS + BAS + CTS + AVRCP `MediaPlayer1`).
pub async fn run(
    bus_address: Option<String>,
    shared: SharedPhoneState,
    mut cmd_rx: mpsc::Receiver<BluezCommand>,
) {
    loop {
        let conn = match connect_bus(bus_address.as_deref()).await {
            Ok(conn) => conn,
            Err(_) => {
                // Drain any pending commands cleanly while waiting for D-Bus.
                tokio::select! {
                    maybe_cmd = cmd_rx.recv() => {
                        match maybe_cmd {
                            Some(cmd) => handle_command(None, &BluezPaths::default(), &shared, cmd).await,
                            None => return,
                        }
                    }
                    _ = tokio::time::sleep(RETRY_DELAY) => {}
                }
                continue;
            }
        };

        let run_res = run_connected(&conn, &shared, &mut cmd_rx).await;

        shared.update(|state| {
            state.transports.ble_connected = false;
            state.transports.a2dp_connected = false;
            state.paired = state.transports.usb_companion;
            state.media = None;
            state.notifications.clear();
            state.current_time_iso = None;
            if !state.transports.usb_companion {
                state.battery = None;
                state.device_name = None;
            }
        });

        if !run_res {
            return;
        }
        tokio::time::sleep(RETRY_DELAY).await;
    }
}

/// Returns `true` to retry after disconnect, `false` if command channel closed (shutdown).
async fn run_connected(
    conn: &Connection,
    shared: &SharedPhoneState,
    cmd_rx: &mut mpsc::Receiver<BluezCommand>,
) -> bool {
    let Ok(om_proxy) = ObjectManagerProxy::builder(conn)
        .destination(BLUEZ_SERVICE)
        .and_then(|b| b.path("/"))
    else {
        return true;
    };
    let Ok(om_proxy) = om_proxy.build().await else {
        return true;
    };

    let Ok(managed) = om_proxy.get_managed_objects().await else {
        return true;
    };

    let mut paths = BluezPaths::default();
    let mut pending_ancs: HashMap<u32, NotificationSourceEvent> = HashMap::new();
    let mut reassembler = DataSourceReassembler::new(DEFAULT_REQUESTED_ATTRIBUTES.len());

    // Subscribe to signals BEFORE calling StartNotify so we never miss initial notifications.
    let Ok(mut ifaces_added) = om_proxy.receive_interfaces_added().await else {
        return true;
    };
    let Ok(mut ifaces_removed) = om_proxy.receive_interfaces_removed().await else {
        return true;
    };
    let Ok(rule) = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .interface("org.freedesktop.DBus.Properties")
        .and_then(|b| b.member("PropertiesChanged"))
        .map(|b| b.build())
    else {
        return true;
    };
    let Ok(mut props_stream) = MessageStream::for_match_rule(rule, conn, None).await else {
        return true;
    };

    for (obj_path, ifaces) in managed {
        let converted: HashMap<String, HashMap<String, OwnedValue>> = ifaces
            .into_iter()
            .map(|(k, v)| (k.as_str().to_owned(), v))
            .collect();
        register_interfaces(obj_path.as_str(), &converted, &mut paths, shared);
    }
    subscribe_discovered_characteristics(conn, &paths, shared).await;

    loop {
        tokio::select! {
            maybe_cmd = cmd_rx.recv() => {
                let Some(cmd) = maybe_cmd else {
                    return false;
                };
                handle_command(Some(conn), &paths, shared, cmd).await;
            }
            maybe_added = ifaces_added.next() => {
                let Some(sig) = maybe_added else {
                    return true;
                };
                if let Ok(args) = sig.args() {
                    let converted: HashMap<String, HashMap<String, OwnedValue>> = args
                        .interfaces_and_properties
                        .into_iter()
                        .map(|(k, v)| {
                            (
                                k.as_str().to_owned(),
                                v.into_iter()
                                    .filter_map(|(pk, pv)| Some((pk.to_owned(), pv.try_to_owned().ok()?)))
                                    .collect(),
                            )
                        })
                        .collect();
                    if register_interfaces(args.object_path.as_str(), &converted, &mut paths, shared) {
                        subscribe_discovered_characteristics(conn, &paths, shared).await;
                    }
                }
            }
            maybe_removed = ifaces_removed.next() => {
                let Some(sig) = maybe_removed else {
                    return true;
                };
                if let Ok(args) = sig.args() {
                    let path = args.object_path.as_str();
                    if paths.media_player.as_deref() == Some(path) {
                        paths.media_player = None;
                        shared.update(|state| {
                            state.transports.a2dp_connected = false;
                            state.media = None;
                        });
                    }
                    if paths.device.as_deref() == Some(path) {
                        paths = BluezPaths::default();
                        shared.update(|state| {
                            state.transports.ble_connected = false;
                            state.transports.a2dp_connected = false;
                            state.paired = state.transports.usb_companion;
                            state.media = None;
                            state.notifications.clear();
                            state.current_time_iso = None;
                        });
                    }
                }
            }
            maybe_msg = props_stream.next() => {
                let Some(Ok(msg)) = maybe_msg else {
                    return true;
                };
                let Some(path) = msg.header().path().map(|p| p.as_str().to_owned()) else {
                    continue;
                };
                let Ok((iface, changed, _invalidated)) = msg
                    .body()
                    .deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
                else {
                    continue;
                };
                match iface.as_str() {
                    IFACE_DEVICE if paths.device.as_deref() == Some(path.as_str()) => {
                        apply_device_props(shared, &changed);
                    }
                    IFACE_MEDIA_PLAYER if paths.media_player.as_deref() == Some(path.as_str()) => {
                        apply_media_props(shared, &changed);
                    }
                    IFACE_GATT_CHAR => {
                        let Some(bytes) = changed.get("Value").and_then(val_as_bytes) else {
                            continue;
                        };
                        if paths.ancs_notif_source.as_deref() == Some(path.as_str()) {
                            if let Some(ev) = NotificationSourceEvent::decode(&bytes) {
                                match ev.event_id {
                                    EventId::NotificationRemoved => {
                                        pending_ancs.remove(&ev.notification_uid);
                                        shared.update(|state| {
                                            state.notifications.retain(|n| n.uid != ev.notification_uid);
                                        });
                                    }
                                    EventId::NotificationAdded | EventId::NotificationModified => {
                                        pending_ancs.insert(ev.notification_uid, ev);
                                        if let Some(cp_path) = paths.ancs_control_point.as_deref() {
                                            let req = encode_get_notification_attributes(
                                                ev.notification_uid,
                                                DEFAULT_REQUESTED_ATTRIBUTES,
                                            );
                                            let _ = write_char_value(conn, cp_path, &req).await;
                                        }
                                    }
                                }
                            }
                        } else if paths.ancs_data_source.as_deref() == Some(path.as_str()) {
                            let mut first = true;
                            loop {
                                let slice = if first {
                                    first = false;
                                    bytes.as_slice()
                                } else {
                                    &[]
                                };
                                let Some(attrs) = reassembler.push_chunk(slice) else {
                                    break;
                                };
                                let meta = pending_ancs.remove(&attrs.notification_uid);
                                let category = meta
                                    .map(|m| m.category_id)
                                    .unwrap_or(CategoryId::Other)
                                    .to_ipc();
                                let notif = PhoneNotification {
                                    uid: attrs.notification_uid,
                                    app_name: friendly_app_name(&attrs.app_id),
                                    app_id: attrs.app_id,
                                    title: attrs.title,
                                    subtitle: attrs.subtitle,
                                    message: attrs.message,
                                    category,
                                    timestamp_ms: now_unix_ms(),
                                    positive_label: attrs.positive_label,
                                    negative_label: attrs.negative_label,
                                };
                                shared.update(|state| {
                                    state.notifications.retain(|n| n.uid != notif.uid);
                                    state.notifications.insert(0, notif);
                                    state.notifications.truncate(MAX_NOTIFICATIONS);
                                });
                            }
                        } else if paths.bas_battery.as_deref() == Some(path.as_str()) {
                            apply_bas_bytes(shared, &bytes);
                        } else if paths.cts_time.as_deref() == Some(path.as_str()) {
                            apply_cts_bytes(shared, &bytes);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}
