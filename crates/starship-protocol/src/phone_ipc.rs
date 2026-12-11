//! JSON messages for `starship-phoned`'s local phone, notification, media, and companion IPC API.

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::io;

pub const LOCAL_SOCKET: &str = "phone.sock";
pub const VERSION: u32 = 1;
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;
pub const DEFAULT_MAPS_APP_ID: &str = "org.starship.maps";

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TransportState {
    pub usb_tether: bool,
    pub usb_companion: bool,
    pub ble_connected: bool,
    pub a2dp_connected: bool,
    pub internet_online: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PhoneBattery {
    pub percent: u8,
    pub charging: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationCategory {
    IncomingCall,
    MissedCall,
    Message,
    Navigation,
    Calendar,
    Social,
    Other,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PhoneNotification {
    pub uid: u32,
    pub app_id: String,
    pub app_name: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    pub message: String,
    pub category: NotificationCategory,
    pub timestamp_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub positive_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub negative_label: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationAction {
    Dismiss,
    Positive,
    Negative,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackStatus {
    #[default]
    Stopped,
    Playing,
    Paused,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MediaState {
    pub status: PlaybackStatus,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u64,
    pub position_ms: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaCommand {
    Play,
    Pause,
    TogglePlayPause,
    Next,
    Previous,
}

/// Destination handed off from Starship's first-party iOS companion app.
/// By policy, first-party companion handoffs target Starship's designated Maps app (`target_app_id`).
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NavigationHandoff {
    pub handoff_id: u64,
    pub target_app_id: String,
    pub lat: f64,
    pub lon: f64,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_url: Option<String>,
    pub timestamp_ms: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthHandoffStatus {
    Pending,
    Approved,
    Denied,
    Expired,
    Unavailable,
}

/// App-scoped OAuth / session token handoff completed on the paired iPhone.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AuthHandoffResult {
    pub request_id: u64,
    pub app_id: String,
    pub provider: String,
    pub status: AuthHandoffStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in_secs: Option<u64>,
    pub detail: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PhoneState {
    pub paired: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_time_iso: Option<String>,
    pub transports: TransportState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battery: Option<PhoneBattery>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<MediaState>,
    #[serde(default)]
    pub notifications: Vec<PhoneNotification>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_navigation_handoff: Option<NavigationHandoff>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    GetState,
    Subscribe,
    MediaControl {
        command: MediaCommand,
    },
    ActOnNotification {
        uid: u32,
        action: NotificationAction,
    },
    RequestAuthHandoff {
        request_id: u64,
        app_id: String,
        provider: String,
        scopes: Vec<String>,
        auth_url: String,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Response {
    State { state: PhoneState },
    Heartbeat,
    Ack { ok: bool, detail: String },
    NavigationHandoff { handoff: NavigationHandoff },
    AuthHandoff { result: AuthHandoffResult },
    Denied,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Message<T> {
    version: u32,
    message: T,
}

pub fn encode<T: Serialize>(message: &T) -> io::Result<Vec<u8>> {
    let payload = serde_json::to_vec(&Message {
        version: VERSION,
        message,
    })?;
    let length = u32::try_from(payload.len()).map_err(io::Error::other)?;
    checked_length(length)?;
    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&length.to_be_bytes());
    frame.extend(payload);
    Ok(frame)
}

pub fn checked_length(length: u32) -> io::Result<usize> {
    match length as usize {
        length @ 1..=MAX_MESSAGE_BYTES => Ok(length),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid phone message size",
        )),
    }
}

pub fn decode<T: DeserializeOwned>(payload: &[u8]) -> io::Result<T> {
    let Message { version, message } = serde_json::from_slice(payload)?;
    if version != VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported phone message version",
        ));
    }
    Ok(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_request_and_response_roundtrip() {
        let req = Request::RequestAuthHandoff {
            request_id: 9,
            app_id: "org.starship.music".to_owned(),
            provider: "apple_music".to_owned(),
            scopes: vec!["library.read".to_owned()],
            auth_url: "https://music.example.invalid/oauth".to_owned(),
        };
        let frame = encode(&req).unwrap();
        let len = checked_length(u32::from_be_bytes(frame[..4].try_into().unwrap())).unwrap();
        assert_eq!(len, frame.len() - 4);
        let decoded: Request = decode(&frame[4..]).unwrap();
        assert_eq!(decoded, req);

        let resp = Response::NavigationHandoff {
            handoff: NavigationHandoff {
                handoff_id: 1,
                target_app_id: DEFAULT_MAPS_APP_ID.to_owned(),
                lat: 37.7749,
                lon: -122.4194,
                label: "Ferry Building".to_owned(),
                raw_url: Some("https://maps.apple.com/?ll=37.7749,-122.4194".to_owned()),
                timestamp_ms: 1_700_000_000_000,
            },
        };
        let resp_frame = encode(&resp).unwrap();
        let decoded_resp: Response = decode(&resp_frame[4..]).unwrap();
        assert_eq!(decoded_resp, resp);
    }

    #[test]
    fn rejects_unsupported_version_and_oversized_frame() {
        assert!(checked_length(0).is_err());
        assert!(checked_length((MAX_MESSAGE_BYTES + 1) as u32).is_err());
        let bad = br#"{"version":99,"message":{"kind":"get_state"}}"#;
        assert!(decode::<Request>(bad).is_err());
    }
}
