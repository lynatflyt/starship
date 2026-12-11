//! Wire protocol between `starship-phoned` and the first-party Starship iOS Companion App
//! tunneled over USB via `usbmuxd` (`COMPANION_TCP_PORT`), plus real `usbmuxd` v1 binary/plist
//! framing helpers.

use crate::phone_ipc::AuthHandoffStatus;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::io;

/// Localhost TCP port on the iPhone that the Swift companion app listens on (reached via `usbmuxd`).
pub const COMPANION_TCP_PORT: u16 = 49401;
pub const COMPANION_PROTOCOL_VERSION: u32 = 1;
pub const MAX_COMPANION_FRAME_BYTES: usize = 64 * 1024;

/// `usbmuxd` binary protocol v1 header constants.
pub const USBMUX_HEADER_LEN: usize = 16;
pub const USBMUX_VERSION_PLIST: u32 = 1;
pub const USBMUX_MESSAGE_PLIST: u32 = 8;
pub const MAX_USBMUX_PLIST_BYTES: usize = 256 * 1024;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PhoneToCar {
    Hello {
        device_name: String,
        ios_version: String,
        app_version: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        battery_percent: Option<u8>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        charging: Option<bool>,
    },
    NavigationHandoff {
        lat: f64,
        lon: f64,
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        raw_url: Option<String>,
    },
    AuthHandoffResponse {
        request_id: u64,
        status: AuthHandoffStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        access_token: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires_in_secs: Option<u64>,
        detail: String,
    },
    BatteryUpdate {
        percent: u8,
        charging: bool,
    },
    Heartbeat,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CarToPhone {
    Welcome {
        car_name: String,
        maps_app_id: String,
        protocol_version: u32,
    },
    AuthHandoffRequest {
        request_id: u64,
        app_id: String,
        provider: String,
        scopes: Vec<String>,
        auth_url: String,
    },
    Heartbeat,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Envelope<T> {
    version: u32,
    message: T,
}

pub fn checked_length(length: u32) -> io::Result<usize> {
    match length as usize {
        len @ 1..=MAX_COMPANION_FRAME_BYTES => Ok(len),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid companion frame size",
        )),
    }
}

pub fn encode_frame<T: Serialize>(message: &T) -> io::Result<Vec<u8>> {
    let payload = serde_json::to_vec(&Envelope {
        version: COMPANION_PROTOCOL_VERSION,
        message,
    })?;
    let length = u32::try_from(payload.len()).map_err(io::Error::other)?;
    checked_length(length)?;
    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&length.to_be_bytes());
    frame.extend_from_slice(&payload);
    Ok(frame)
}

pub fn decode_frame<T: DeserializeOwned>(payload: &[u8]) -> io::Result<T> {
    let Envelope { version, message } = serde_json::from_slice(payload)?;
    if version != COMPANION_PROTOCOL_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported companion protocol version",
        ));
    }
    Ok(message)
}

// ---------------------------------------------------------------------------
// Real `usbmuxd` v1 binary header + XML property list framing
// ---------------------------------------------------------------------------

/// Encodes a `usbmuxd` v1 plist packet (16-byte LE header + XML plist bytes).
pub fn usbmux_encode_plist(tag: u32, xml_plist: &str) -> Vec<u8> {
    let payload = xml_plist.as_bytes();
    let total_len = (USBMUX_HEADER_LEN + payload.len()) as u32;
    let mut out = Vec::with_capacity(total_len as usize);
    out.extend_from_slice(&total_len.to_le_bytes());
    out.extend_from_slice(&USBMUX_VERSION_PLIST.to_le_bytes());
    out.extend_from_slice(&USBMUX_MESSAGE_PLIST.to_le_bytes());
    out.extend_from_slice(&tag.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// Decodes a 16-byte `usbmuxd` v1 header into `(payload_len, version, msg_type, tag)`.
pub fn usbmux_decode_header(header: [u8; USBMUX_HEADER_LEN]) -> io::Result<(usize, u32, u32, u32)> {
    let total_len = u32::from_le_bytes([header[0], header[1], header[2], header[3]]) as usize;
    let version = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
    let msg_type = u32::from_le_bytes([header[8], header[9], header[10], header[11]]);
    let tag = u32::from_le_bytes([header[12], header[13], header[14], header[15]]);
    if total_len < USBMUX_HEADER_LEN || total_len - USBMUX_HEADER_LEN > MAX_USBMUX_PLIST_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid usbmuxd packet length",
        ));
    }
    Ok((total_len - USBMUX_HEADER_LEN, version, msg_type, tag))
}

pub fn usbmux_listen_plist() -> String {
    r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>MessageType</key>
    <string>Listen</string>
    <key>ClientVersionString</key>
    <string>starship-phoned</string>
    <key>ProgName</key>
    <string>starship-phoned</string>
</dict>
</plist>"#
        .to_owned()
}

/// Builds a real `usbmuxd` `Connect` request plist. Note that `usbmuxd` expects
/// `PortNumber` encoded in network byte order (`tcp_port.to_be()`).
pub fn usbmux_connect_plist(device_id: u32, tcp_port: u16) -> String {
    let port_nbo = tcp_port.to_be();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>MessageType</key>
    <string>Connect</string>
    <key>DeviceID</key>
    <integer>{device_id}</integer>
    <key>PortNumber</key>
    <integer>{port_nbo}</integer>
    <key>ClientVersionString</key>
    <string>starship-phoned</string>
    <key>ProgName</key>
    <string>starship-phoned</string>
</dict>
</plist>"#
    )
}

pub fn usbmux_result_plist(number: i32) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>MessageType</key>
    <string>Result</string>
    <key>Number</key>
    <integer>{number}</integer>
</dict>
</plist>"#
    )
}

pub fn usbmux_attached_plist(device_id: u32, serial: &str, product_id: u16) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>MessageType</key>
    <string>Attached</string>
    <key>DeviceID</key>
    <integer>{device_id}</integer>
    <key>Properties</key>
    <dict>
        <key>ConnectionType</key>
        <string>USB</string>
        <key>DeviceID</key>
        <integer>{device_id}</integer>
        <key>ProductID</key>
        <integer>{product_id}</integer>
        <key>SerialNumber</key>
        <string>{serial}</string>
    </dict>
</dict>
</plist>"#
    )
}

pub fn usbmux_detached_plist(device_id: u32) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>MessageType</key>
    <string>Detached</string>
    <key>DeviceID</key>
    <integer>{device_id}</integer>
</dict>
</plist>"#
    )
}

/// Extracts `<key>{key}</key> ... <string>VALUE</string>` from a `usbmuxd` XML plist.
pub fn plist_get_string(xml: &str, key: &str) -> Option<String> {
    let needle = format!("<key>{key}</key>");
    let start = xml.find(&needle)? + needle.len();
    let after = &xml[start..];
    let open = after.find("<string>")? + "<string>".len();
    let rest = &after[open..];
    let close = rest.find("</string>")?;
    Some(rest[..close].trim().to_owned())
}

/// Extracts `<key>{key}</key> ... <integer>VALUE</integer>` from a `usbmuxd` XML plist.
pub fn plist_get_i64(xml: &str, key: &str) -> Option<i64> {
    let needle = format!("<key>{key}</key>");
    let start = xml.find(&needle)? + needle.len();
    let after = &xml[start..];
    let open = after.find("<integer>")? + "<integer>".len();
    let rest = &after[open..];
    let close = rest.find("</integer>")?;
    rest[..close].trim().parse::<i64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn companion_frame_roundtrip() {
        let msg = PhoneToCar::NavigationHandoff {
            lat: 37.7955,
            lon: -122.3937,
            label: "Ferry Building".to_owned(),
            raw_url: Some("https://maps.apple.com/?ll=37.7955,-122.3937".to_owned()),
        };
        let frame = encode_frame(&msg).unwrap();
        let len = checked_length(u32::from_be_bytes(frame[..4].try_into().unwrap())).unwrap();
        assert_eq!(len, frame.len() - 4);
        let decoded: PhoneToCar = decode_frame(&frame[4..]).unwrap();
        assert_eq!(decoded, msg);
    }

    #[test]
    fn usbmux_plist_roundtrip() {
        let xml = usbmux_connect_plist(7, COMPANION_TCP_PORT);
        let pkt = usbmux_encode_plist(3, &xml);
        let (plen, ver, kind, tag) = usbmux_decode_header(pkt[..16].try_into().unwrap()).unwrap();
        assert_eq!(ver, USBMUX_VERSION_PLIST);
        assert_eq!(kind, USBMUX_MESSAGE_PLIST);
        assert_eq!(tag, 3);
        let body = std::str::from_utf8(&pkt[16..16 + plen]).unwrap();
        assert_eq!(plist_get_string(body, "MessageType").as_deref(), Some("Connect"));
        assert_eq!(plist_get_i64(body, "DeviceID"), Some(7));
        let port_nbo = plist_get_i64(body, "PortNumber").unwrap() as u16;
        assert_eq!(u16::from_be(port_nbo), COMPANION_TCP_PORT);
    }
}
