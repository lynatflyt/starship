//! Real Apple ANCS (Apple Notification Center Service), BLE BAS (Battery Service),
//! and BLE CTS (Current Time Service) GATT UUIDs and binary wire codecs.

use crate::phone_ipc::NotificationCategory;

/// Apple Notification Center Service (ANCS) primary GATT service UUID.
pub const ANCS_SERVICE_UUID: &str = "7905f431-b5ce-4e99-a40f-4b1e122d00d0";
/// ANCS Notification Source characteristic UUID (notify, 8-byte events).
pub const ANCS_NOTIFICATION_SOURCE_UUID: &str = "9fbf120d-6301-42d9-8c58-25e699a21dbd";
/// ANCS Control Point characteristic UUID (write, attribute requests & actions).
pub const ANCS_CONTROL_POINT_UUID: &str = "69d1d8f3-45e1-49a8-9821-9bbdfdaad9d9";
/// ANCS Data Source characteristic UUID (notify, TLV attribute responses).
pub const ANCS_DATA_SOURCE_UUID: &str = "22eac6e9-24d6-4bb5-be44-b36ace7c7bfb";

/// Bluetooth SIG Battery Service (BAS) UUID (`0x180F`).
pub const BAS_SERVICE_UUID: &str = "0000180f-0000-1000-8000-00805f9b34fb";
/// Bluetooth SIG Battery Level characteristic UUID (`0x2A19`).
pub const BAS_BATTERY_LEVEL_UUID: &str = "00002a19-0000-1000-8000-00805f9b34fb";

/// Bluetooth SIG Current Time Service (CTS) UUID (`0x1805`).
pub const CTS_SERVICE_UUID: &str = "00001805-0000-1000-8000-00805f9b34fb";
/// Bluetooth SIG Current Time characteristic UUID (`0x2A2B`).
pub const CTS_CURRENT_TIME_UUID: &str = "00002a2b-0000-1000-8000-00805f9b34fb";

pub const EVENT_FLAG_SILENT: u8 = 1 << 0;
pub const EVENT_FLAG_IMPORTANT: u8 = 1 << 1;
pub const EVENT_FLAG_PRE_EXISTING: u8 = 1 << 2;
pub const EVENT_FLAG_POSITIVE_ACTION: u8 = 1 << 3;
pub const EVENT_FLAG_NEGATIVE_ACTION: u8 = 1 << 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum EventId {
    NotificationAdded = 0,
    NotificationModified = 1,
    NotificationRemoved = 2,
}

impl EventId {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::NotificationAdded),
            1 => Some(Self::NotificationModified),
            2 => Some(Self::NotificationRemoved),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum CategoryId {
    Other = 0,
    IncomingCall = 1,
    MissedCall = 2,
    Voicemail = 3,
    Social = 4,
    Schedule = 5,
    Email = 6,
    News = 7,
    HealthAndFitness = 8,
    BusinessAndFinance = 9,
    Location = 10,
    Entertainment = 11,
}

impl CategoryId {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::IncomingCall,
            2 => Self::MissedCall,
            3 => Self::Voicemail,
            4 => Self::Social,
            5 => Self::Schedule,
            6 => Self::Email,
            7 => Self::News,
            8 => Self::HealthAndFitness,
            9 => Self::BusinessAndFinance,
            10 => Self::Location,
            11 => Self::Entertainment,
            _ => Self::Other,
        }
    }

    pub fn to_ipc(self) -> NotificationCategory {
        match self {
            Self::IncomingCall => NotificationCategory::IncomingCall,
            Self::MissedCall => NotificationCategory::MissedCall,
            Self::Social | Self::Email | Self::Voicemail => NotificationCategory::Message,
            Self::Location => NotificationCategory::Navigation,
            Self::Schedule => NotificationCategory::Calendar,
            Self::News | Self::Entertainment => NotificationCategory::Social,
            Self::HealthAndFitness | Self::BusinessAndFinance | Self::Other => {
                NotificationCategory::Other
            }
        }
    }

    pub fn from_ipc(category: NotificationCategory) -> Self {
        match category {
            NotificationCategory::IncomingCall => Self::IncomingCall,
            NotificationCategory::MissedCall => Self::MissedCall,
            NotificationCategory::Message => Self::Social,
            NotificationCategory::Navigation => Self::Location,
            NotificationCategory::Calendar => Self::Schedule,
            NotificationCategory::Social => Self::News,
            NotificationCategory::Other => Self::Other,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NotificationSourceEvent {
    pub event_id: EventId,
    pub event_flags: u8,
    pub category_id: CategoryId,
    pub category_count: u8,
    pub notification_uid: u32,
}

impl NotificationSourceEvent {
    pub fn encode(self) -> [u8; 8] {
        let uid = self.notification_uid.to_le_bytes();
        [
            self.event_id as u8,
            self.event_flags,
            self.category_id as u8,
            self.category_count,
            uid[0],
            uid[1],
            uid[2],
            uid[3],
        ]
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != 8 {
            return None;
        }
        let event_id = EventId::from_u8(bytes[0])?;
        let event_flags = bytes[1];
        let category_id = CategoryId::from_u8(bytes[2]);
        let category_count = bytes[3];
        let notification_uid = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        Some(Self {
            event_id,
            event_flags,
            category_id,
            category_count,
            notification_uid,
        })
    }

    pub fn has_positive_action(&self) -> bool {
        (self.event_flags & EVENT_FLAG_POSITIVE_ACTION) != 0
    }

    pub fn has_negative_action(&self) -> bool {
        (self.event_flags & EVENT_FLAG_NEGATIVE_ACTION) != 0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum CommandId {
    GetNotificationAttributes = 0,
    GetAppAttributes = 1,
    PerformNotificationAction = 2,
}

impl CommandId {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::GetNotificationAttributes),
            1 => Some(Self::GetAppAttributes),
            2 => Some(Self::PerformNotificationAction),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum NotificationAttributeId {
    AppIdentifier = 0,
    Title = 1,
    Subtitle = 2,
    Message = 3,
    MessageSize = 4,
    Date = 5,
    PositiveActionLabel = 6,
    NegativeActionLabel = 7,
}

impl NotificationAttributeId {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::AppIdentifier),
            1 => Some(Self::Title),
            2 => Some(Self::Subtitle),
            3 => Some(Self::Message),
            4 => Some(Self::MessageSize),
            5 => Some(Self::Date),
            6 => Some(Self::PositiveActionLabel),
            7 => Some(Self::NegativeActionLabel),
            _ => None,
        }
    }

    /// Per Apple ANCS spec, Title, Subtitle, and Message include a 2-byte LE max-length
    /// parameter in `GetNotificationAttributes` requests.
    pub fn takes_max_length(self) -> bool {
        matches!(self, Self::Title | Self::Subtitle | Self::Message)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum ActionId {
    Positive = 0,
    Negative = 1,
}

impl ActionId {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Positive),
            1 => Some(Self::Negative),
            _ => None,
        }
    }
}

/// Default set of attributes `starship-phoned` requests for each new ANCS notification.
pub const DEFAULT_REQUESTED_ATTRIBUTES: &[(NotificationAttributeId, Option<u16>)] = &[
    (NotificationAttributeId::AppIdentifier, None),
    (NotificationAttributeId::Title, Some(128)),
    (NotificationAttributeId::Subtitle, Some(128)),
    (NotificationAttributeId::Message, Some(512)),
    (NotificationAttributeId::Date, None),
    (NotificationAttributeId::PositiveActionLabel, None),
    (NotificationAttributeId::NegativeActionLabel, None),
];

pub fn encode_get_notification_attributes(
    notification_uid: u32,
    attrs: &[(NotificationAttributeId, Option<u16>)],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + attrs.len() * 3);
    out.push(CommandId::GetNotificationAttributes as u8);
    out.extend_from_slice(&notification_uid.to_le_bytes());
    for &(attr, max_len) in attrs {
        out.push(attr as u8);
        if attr.takes_max_length() {
            out.extend_from_slice(&max_len.unwrap_or(256).to_le_bytes());
        }
    }
    out
}

pub fn decode_get_notification_attributes(
    bytes: &[u8],
) -> Option<(u32, Vec<(NotificationAttributeId, Option<u16>)>)> {
    if bytes.len() < 5 || bytes[0] != CommandId::GetNotificationAttributes as u8 {
        return None;
    }
    let uid = u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
    let mut idx = 5;
    let mut attrs = Vec::new();
    while idx < bytes.len() {
        let attr = NotificationAttributeId::from_u8(bytes[idx])?;
        idx += 1;
        if attr.takes_max_length() {
            if idx + 2 > bytes.len() {
                return None;
            }
            let max_len = u16::from_le_bytes([bytes[idx], bytes[idx + 1]]);
            idx += 2;
            attrs.push((attr, Some(max_len)));
        } else {
            attrs.push((attr, None));
        }
    }
    Some((uid, attrs))
}

pub fn encode_perform_notification_action(notification_uid: u32, action: ActionId) -> [u8; 6] {
    let uid = notification_uid.to_le_bytes();
    [
        CommandId::PerformNotificationAction as u8,
        uid[0],
        uid[1],
        uid[2],
        uid[3],
        action as u8,
    ]
}

pub fn decode_perform_notification_action(bytes: &[u8]) -> Option<(u32, ActionId)> {
    if bytes.len() != 6 || bytes[0] != CommandId::PerformNotificationAction as u8 {
        return None;
    }
    let uid = u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
    let action = ActionId::from_u8(bytes[5])?;
    Some((uid, action))
}

/// Encodes an ANCS Data Source response to `GetNotificationAttributes`.
pub fn encode_notification_attributes_response(
    notification_uid: u32,
    attrs: &[(NotificationAttributeId, &str)],
) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(CommandId::GetNotificationAttributes as u8);
    out.extend_from_slice(&notification_uid.to_le_bytes());
    for &(attr, value) in attrs {
        let bytes = value.as_bytes();
        let len = bytes.len().min(u16::MAX as usize);
        out.push(attr as u8);
        out.extend_from_slice(&(len as u16).to_le_bytes());
        out.extend_from_slice(&bytes[..len]);
    }
    out
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DecodedNotificationAttributes {
    pub notification_uid: u32,
    pub app_id: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub message: String,
    pub date: Option<String>,
    pub positive_label: Option<String>,
    pub negative_label: Option<String>,
}

/// Reassembles fragmented BLE GATT Data Source notifications into a complete
/// `GetNotificationAttributes` response.
#[derive(Debug, Default)]
pub struct DataSourceReassembler {
    buffer: Vec<u8>,
    expected_attr_count: usize,
}

impl DataSourceReassembler {
    pub fn new(expected_attr_count: usize) -> Self {
        Self {
            buffer: Vec::new(),
            expected_attr_count,
        }
    }

    pub fn reset(&mut self) {
        self.buffer.clear();
    }

    pub fn set_expected_attrs(&mut self, expected_attr_count: usize) {
        self.expected_attr_count = expected_attr_count;
    }

    /// Feeds one GATT notification chunk. Returns `Some` once all expected attributes
    /// have been completely received and parsed.
    pub fn push_chunk(&mut self, chunk: &[u8]) -> Option<DecodedNotificationAttributes> {
        if self.buffer.len() + chunk.len() > 8192 {
            self.buffer.clear();
        }
        self.buffer.extend_from_slice(chunk);
        if self.buffer.len() < 5 {
            return None;
        }
        if self.buffer[0] != CommandId::GetNotificationAttributes as u8 {
            self.buffer.clear();
            return None;
        }
        let uid = u32::from_le_bytes([
            self.buffer[1],
            self.buffer[2],
            self.buffer[3],
            self.buffer[4],
        ]);
        let mut idx = 5;
        let mut parsed_count = 0usize;
        let mut decoded = DecodedNotificationAttributes {
            notification_uid: uid,
            ..Default::default()
        };

        while parsed_count < self.expected_attr_count {
            if idx + 3 > self.buffer.len() {
                return None;
            }
            let Some(attr) = NotificationAttributeId::from_u8(self.buffer[idx]) else {
                self.buffer.clear();
                return None;
            };
            let len = u16::from_le_bytes([self.buffer[idx + 1], self.buffer[idx + 2]]) as usize;
            idx += 3;
            if idx + len > self.buffer.len() {
                return None;
            }
            let value = String::from_utf8_lossy(&self.buffer[idx..idx + len]).into_owned();
            idx += len;
            match attr {
                NotificationAttributeId::AppIdentifier => decoded.app_id = value,
                NotificationAttributeId::Title => decoded.title = value,
                NotificationAttributeId::Subtitle => {
                    decoded.subtitle = if value.is_empty() { None } else { Some(value) };
                }
                NotificationAttributeId::Message => decoded.message = value,
                NotificationAttributeId::Date => {
                    decoded.date = if value.is_empty() { None } else { Some(value) };
                }
                NotificationAttributeId::PositiveActionLabel => {
                    decoded.positive_label = if value.is_empty() { None } else { Some(value) };
                }
                NotificationAttributeId::NegativeActionLabel => {
                    decoded.negative_label = if value.is_empty() { None } else { Some(value) };
                }
                NotificationAttributeId::MessageSize => {}
            }
            parsed_count += 1;
        }

        self.buffer.drain(..idx);
        Some(decoded)
    }
}

/// Decodes Bluetooth SIG Battery Level (`0x2A19`) single-byte characteristic.
pub fn decode_battery_level(bytes: &[u8]) -> Option<u8> {
    let val = *bytes.first()?;
    (val <= 100).then_some(val)
}

/// Encodes Bluetooth SIG Battery Level (`0x2A19`).
pub fn encode_battery_level(percent: u8) -> [u8; 1] {
    [percent.min(100)]
}

/// Bluetooth SIG Current Time Service (`0x2A2B`) 10-byte characteristic value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CurrentTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hours: u8,
    pub minutes: u8,
    pub seconds: u8,
    pub day_of_week: u8,
    pub fractions256: u8,
    pub adjust_reason: u8,
}

impl CurrentTime {
    pub fn encode(self) -> [u8; 10] {
        let year = self.year.to_le_bytes();
        [
            year[0],
            year[1],
            self.month,
            self.day,
            self.hours,
            self.minutes,
            self.seconds,
            self.day_of_week,
            self.fractions256,
            self.adjust_reason,
        ]
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 10 {
            return None;
        }
        let year = u16::from_le_bytes([bytes[0], bytes[1]]);
        let month = bytes[2];
        let day = bytes[3];
        let hours = bytes[4];
        let minutes = bytes[5];
        let seconds = bytes[6];
        if !(1..=12).contains(&month)
            || !(1..=31).contains(&day)
            || hours > 23
            || minutes > 59
            || seconds > 59
        {
            return None;
        }
        Some(Self {
            year,
            month,
            day,
            hours,
            minutes,
            seconds,
            day_of_week: bytes[7],
            fractions256: bytes[8],
            adjust_reason: bytes[9],
        })
    }

    pub fn to_iso8601(self) -> String {
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            self.year, self.month, self.day, self.hours, self.minutes, self.seconds
        )
    }

    /// Converts UTC Unix timestamp seconds to a Bluetooth CTS `CurrentTime`.
    pub fn from_unix_secs(unix_secs: u64) -> Self {
        let days = (unix_secs / 86_400) as i64;
        let sod = unix_secs % 86_400;
        let hours = (sod / 3600) as u8;
        let minutes = ((sod % 3600) / 60) as u8;
        let seconds = (sod % 60) as u8;

        // Civil calendar from days since 1970-01-01 (Howard Hinnant algorithm).
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097) as u64;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let y = (yoe as i64) + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = (y + if m <= 2 { 1 } else { 0 }) as u16;
        // 1970-01-01 was Thursday (4 in BLE CTS where 1=Mon..7=Sun).
        let day_of_week = (((days + 3).rem_euclid(7)) + 1) as u8;

        Self {
            year,
            month: m as u8,
            day: d as u8,
            hours,
            minutes,
            seconds,
            day_of_week,
            fractions256: 0,
            adjust_reason: 0,
        }
    }
}

/// Friendly fallback display name for common Apple bundle IDs when App Attributes are not queried.
pub fn friendly_app_name(bundle_id: &str) -> String {
    match bundle_id {
        "com.apple.MobileSMS" => "Messages".to_owned(),
        "com.apple.mobilephone" => "Phone".to_owned(),
        "com.apple.mobilecal" => "Calendar".to_owned(),
        "com.apple.mobilemail" => "Mail".to_owned(),
        "com.apple.Maps" => "Apple Maps".to_owned(),
        "org.starship.companion" => "Starship".to_owned(),
        other => other
            .rsplit('.')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("iPhone")
            .to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ancs_notification_source_roundtrip() {
        let ev = NotificationSourceEvent {
            event_id: EventId::NotificationAdded,
            event_flags: EVENT_FLAG_POSITIVE_ACTION | EVENT_FLAG_NEGATIVE_ACTION,
            category_id: CategoryId::Social,
            category_count: 2,
            notification_uid: 0x0102_0304,
        };
        let encoded = ev.encode();
        assert_eq!(encoded, [0, 0x18, 4, 2, 0x04, 0x03, 0x02, 0x01]);
        assert_eq!(NotificationSourceEvent::decode(&encoded), Some(ev));
    }

    #[test]
    fn ancs_control_point_and_fragmented_data_source_roundtrip() {
        let req = encode_get_notification_attributes(42, DEFAULT_REQUESTED_ATTRIBUTES);
        let (uid, attrs) = decode_get_notification_attributes(&req).unwrap();
        assert_eq!(uid, 42);
        assert_eq!(attrs.len(), DEFAULT_REQUESTED_ATTRIBUTES.len());

        let action_cmd = encode_perform_notification_action(42, ActionId::Positive);
        assert_eq!(
            decode_perform_notification_action(&action_cmd),
            Some((42, ActionId::Positive))
        );

        let response = encode_notification_attributes_response(
            42,
            &[
                (
                    NotificationAttributeId::AppIdentifier,
                    "com.apple.MobileSMS",
                ),
                (NotificationAttributeId::Title, "Alex"),
                (NotificationAttributeId::Subtitle, ""),
                (NotificationAttributeId::Message, "ETA 10 minutes!"),
                (NotificationAttributeId::Date, "20261210T232500"),
                (NotificationAttributeId::PositiveActionLabel, "Reply"),
                (NotificationAttributeId::NegativeActionLabel, "Clear"),
            ],
        );

        // Simulate 20-byte BLE ATT MTU chunks.
        let mut reassembler = DataSourceReassembler::new(DEFAULT_REQUESTED_ATTRIBUTES.len());
        let mut decoded = None;
        for chunk in response.chunks(20) {
            if let Some(done) = reassembler.push_chunk(chunk) {
                decoded = Some(done);
            }
        }
        let decoded = decoded.expect("complete response");
        assert_eq!(decoded.notification_uid, 42);
        assert_eq!(decoded.app_id, "com.apple.MobileSMS");
        assert_eq!(decoded.title, "Alex");
        assert_eq!(decoded.subtitle, None);
        assert_eq!(decoded.message, "ETA 10 minutes!");
        assert_eq!(decoded.positive_label.as_deref(), Some("Reply"));
        assert_eq!(decoded.negative_label.as_deref(), Some("Clear"));
    }

    #[test]
    fn bas_and_cts_roundtrip() {
        assert_eq!(decode_battery_level(&encode_battery_level(87)), Some(87));
        assert_eq!(decode_battery_level(&[101]), None);

        // 2024-02-29T12:34:56Z (leap day, Thursday) = 1709210096
        let ct = CurrentTime::from_unix_secs(1_709_210_096);
        assert_eq!(ct.to_iso8601(), "2024-02-29T12:34:56Z");
        assert_eq!(ct.day_of_week, 4);
        assert_eq!(CurrentTime::decode(&ct.encode()), Some(ct));
    }
}
