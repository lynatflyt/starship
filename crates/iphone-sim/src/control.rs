//! Control socket protocol for driving a running `iphone-sim` instance from the CLI or GUI.

use serde::{Deserialize, Serialize};
use starship_protocol::phone_ipc::NotificationCategory;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthPolicy {
    Approve,
    Deny,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum SimCommand {
    Status,
    Plug,
    Unplug,
    SetInternet {
        enabled: bool,
    },
    SetBattery {
        percent: u8,
        charging: Option<bool>,
    },
    Notify {
        app_id: String,
        title: String,
        message: String,
        category: NotificationCategory,
        positive_label: Option<String>,
        negative_label: Option<String>,
    },
    SendMap {
        lat: f64,
        lon: f64,
        label: String,
        raw_url: Option<String>,
    },
    SetAuthPolicy {
        policy: AuthPolicy,
    },
    Media {
        action: String,
    },
    GpsPause {
        paused: bool,
    },
    GpsStale {
        stale: bool,
    },
    GpsDetach {
        detached: bool,
    },
    GpsJump {
        lat: f64,
        lon: f64,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SimStatus {
    pub device_name: String,
    pub plugged_in: bool,
    pub ble_connected: bool,
    pub internet_enabled: bool,
    pub internet_active: bool,
    pub internet_backend: String,
    pub battery_percent: u8,
    pub battery_charging: bool,
    pub auth_policy: AuthPolicy,
    pub active_notifications: usize,
    pub media_status: String,
    pub media_track: String,
    pub gps_paused: bool,
    pub gps_stale: bool,
    pub gps_detached: bool,
    pub gps_lat: f64,
    pub gps_lon: f64,
    pub gnss_tty: String,
    pub usbmuxd_sock: String,
    pub bluez_bus: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SimReply {
    Ok { detail: String },
    Status { status: SimStatus },
    Err { message: String },
}
