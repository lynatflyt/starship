//! Zero-untrusted-code wire types, validation, and framing for Cluster Widgets.
//!
//! Infotainment runs all widget logic inside its sandboxed app environment and sends only
//! validated, bounded payloads over `board0` to the Cluster board:
//! - Mode A (`StructuredCard`): typed native card state (`NowPlaying`, `TurnByTurn`, `StatusCard`)
//!   rendered by trusted QML templates inside `starship-shell`.
//! - Mode B (`FrameStream`): bounded, rate-limited pixel frames (`Rgba8888`, `Rgb888`, `Png`,
//!   `Jpeg`) validated and displayed safely by `starship-shell` without executing foreign code.

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::io;

pub const WIDGET_HOST_SOCKET: &str = "widget-host.sock";
pub const WIDGET_BOARD_SOCKET: &str = "widget-board.sock";
pub const CLUSTER_WIDGET_STATE_SOCKET: &str = "cluster-widget-state.sock";

/// Wire protocol version for zero-untrusted-code cluster widgets.
pub const VERSION: u32 = 2;

pub const MAX_CONTROL_BYTES: usize = 64 * 1024;
pub const MAX_WIDGET_ID_LEN: usize = 128;
pub const MAX_TEXT_LEN: usize = 160;
pub const MAX_BADGE_LEN: usize = 32;
pub const MAX_MANEUVER_LEN: usize = 32;
pub const MAX_STATUS_ITEMS: usize = 8;
pub const MAX_ITEM_KEY_LEN: usize = 48;
pub const MAX_ITEM_VALUE_LEN: usize = 96;

pub const MAX_FRAME_WIDTH: u32 = 2048;
pub const MAX_FRAME_HEIGHT: u32 = 1536;
/// Raw uncompressed frames stay bounded to 1024x1024 (4 MiB) so raw RGBA cannot saturate 1 Gbps.
/// Higher-resolution cluster slots (> 1024 px) must use compressed JPEG/PNG (or future H.264).
pub const MAX_RAW_FRAME_WIDTH: u32 = 1024;
pub const MAX_RAW_FRAME_HEIGHT: u32 = 1024;
/// Maximum raw uncompressed frame payload size (1024x1024 RGBA8888 = 4 MiB).
pub const MAX_FRAME_RAW_BYTES: usize =
    (MAX_RAW_FRAME_WIDTH as usize) * (MAX_RAW_FRAME_HEIGHT as usize) * 4;
/// Maximum compressed PNG/JPEG frame payload size (1 MiB for high-res up to 2048x1536).
pub const MAX_FRAME_ENCODED_BYTES: usize = 1024 * 1024;
pub const MAX_FRAME_FPS: u8 = 30;
pub const DEFAULT_FRAME_FPS: u8 = 15;
pub const DEFAULT_CREDIT_WINDOW: u16 = 3;
pub const MAX_CREDIT_WINDOW: u16 = 4;

pub const MAX_BOARD_FRAME_BYTES: usize = MAX_FRAME_RAW_BYTES + 1024;
pub const MAX_PRESENTATION_BYTES: usize = MAX_FRAME_RAW_BYTES + 4096;

const FRAME_BINARY_HEADER_SIZE: usize = 24;
const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
const PNG_MIN_IHDR_LEN: usize = 33; // 8-byte sig + 4-byte len + 4-byte "IHDR" + 13-byte body + 4-byte CRC

/// Parse `(width, height)` directly from a PNG's mandatory leading IHDR chunk without decoding pixels.
pub fn parse_png_dimensions(data: &[u8]) -> io::Result<(u32, u32)> {
    if data.len() < PNG_MIN_IHDR_LEN || data[..PNG_MAGIC.len()] != PNG_MAGIC {
        return Err(invalid_data("png frame missing valid PNG signature/IHDR"));
    }
    let ihdr_len = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);
    if ihdr_len != 13 || &data[12..16] != b"IHDR" {
        return Err(invalid_data("png frame missing valid leading IHDR chunk"));
    }
    let width = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
    let height = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
    if width == 0 || height == 0 {
        return Err(invalid_data("png IHDR declares zero dimension"));
    }
    Ok((width, height))
}

/// Parse `(width, height)` from a JPEG's SOF marker segment without decoding pixels.
/// Walks marker segments from SOI (`0xFF 0xD8`), skipping fill bytes and non-SOF segments
/// (`DHT`, `DAC`, `APPn`, `DQT`, etc.), and stops before `SOS` (`0xDA`) / `EOI` (`0xD9`).
pub fn parse_jpeg_dimensions(data: &[u8]) -> io::Result<(u32, u32)> {
    if data.len() < 4 || data[0] != 0xff || data[1] != 0xd8 {
        return Err(invalid_data("jpeg frame missing JPEG SOI header"));
    }
    let mut pos = 2usize;
    while pos < data.len() {
        if data[pos] != 0xff {
            return Err(invalid_data("jpeg frame malformed marker alignment"));
        }
        while pos < data.len() && data[pos] == 0xff {
            pos += 1;
        }
        if pos >= data.len() {
            return Err(invalid_data("jpeg frame truncated before SOF marker"));
        }
        let marker = data[pos];
        pos += 1;

        match marker {
            // Standalone markers with no length field (TEM, RST0..RST7)
            0x01 | 0xd0..=0xd7 => continue,
            // EOI or SOS before finding any SOF header
            0xd9 | 0xda => {
                return Err(invalid_data("jpeg frame missing SOF header before scan/EOI"));
            }
            // Stuffed 0x00 or repeated SOI is invalid at top-level marker framing
            0x00 | 0xd8 => {
                return Err(invalid_data("jpeg frame unexpected marker byte"));
            }
            _ => {}
        }

        if pos + 2 > data.len() {
            return Err(invalid_data("jpeg frame truncated segment length"));
        }
        let seg_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > data.len() {
            return Err(invalid_data("jpeg frame invalid segment length"));
        }

        // SOF0..SOF15 excluding DHT (0xC4), JPG reserved (0xC8), and DAC (0xCC)
        let is_sof = matches!(
            marker,
            0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf
        );
        if is_sof {
            if seg_len < 8 {
                return Err(invalid_data("jpeg SOF segment too short"));
            }
            let height = u16::from_be_bytes([data[pos + 3], data[pos + 4]]) as u32;
            let width = u16::from_be_bytes([data[pos + 5], data[pos + 6]]) as u32;
            if width == 0 || height == 0 {
                return Err(invalid_data("jpeg SOF declares zero dimension"));
            }
            return Ok((width, height));
        }

        pos += seg_len;
    }
    Err(invalid_data("jpeg frame missing SOF header"))
}

fn default_frame_fps() -> u8 {
    DEFAULT_FRAME_FPS
}

fn default_credit_window() -> u16 {
    DEFAULT_CREDIT_WINDOW
}

fn default_supported_formats() -> Vec<FrameFormat> {
    vec![
        FrameFormat::Jpeg,
        FrameFormat::Png,
        FrameFormat::Rgba8888,
        FrameFormat::Rgb888,
    ]
}

fn default_max_fps() -> u8 {
    MAX_FRAME_FPS
}

fn default_max_frame_bytes() -> u32 {
    MAX_FRAME_ENCODED_BYTES as u32
}

fn invalid_data(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

pub fn validate_widget_id(id: &str) -> io::Result<()> {
    if !(1..=MAX_WIDGET_ID_LEN).contains(&id.len())
        || id.starts_with('.')
        || id.ends_with('.')
        || id.starts_with('-')
        || id.ends_with('-')
        || id.contains("..")
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return Err(invalid_data(format!("invalid widget_id '{id}'")));
    }
    Ok(())
}

fn validate_text(field: &str, value: &str, max_chars: usize, allow_empty: bool) -> io::Result<()> {
    let trimmed = value.trim();
    if !allow_empty && trimmed.is_empty() {
        return Err(invalid_data(format!("{field} cannot be empty")));
    }
    let char_count = value.chars().count();
    if char_count > max_chars {
        return Err(invalid_data(format!(
            "{field} exceeds {max_chars} chars ({char_count})"
        )));
    }
    if value.chars().any(char::is_control) {
        return Err(invalid_data(format!(
            "{field} contains disallowed control characters"
        )));
    }
    Ok(())
}

/// Supported pixel/image formats for Mode B (`FrameStream`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameFormat {
    Rgba8888 = 0,
    Rgb888 = 1,
    Png = 2,
    Jpeg = 3,
}

impl FrameFormat {
    pub fn is_raw(self) -> bool {
        matches!(self, Self::Rgba8888 | Self::Rgb888)
    }

    pub fn to_u8(self) -> u8 {
        self as u8
    }

    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Rgba8888),
            1 => Some(Self::Rgb888),
            2 => Some(Self::Png),
            3 => Some(Self::Jpeg),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rgba8888 => "rgba8888",
            Self::Rgb888 => "rgb888",
            Self::Png => "png",
            Self::Jpeg => "jpeg",
        }
    }
}

/// Cluster-authoritative viewport geometry & codec capabilities for the Right-50% `ClusterWidget` slot.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SlotGeometry {
    /// Physical backing pixel dimensions of the widget slot.
    pub physical_width: u32,
    pub physical_height: u32,
    /// Logical (DPI-independent) dimensions for readable typography/layout scaling.
    pub logical_width: u32,
    pub logical_height: u32,
    /// Device pixel ratio in fixed-point hundredths (`100` = 1.0x, `150` = 1.5x, `200` = 2.0x).
    pub scale_x100: u16,
    /// Safe inset margins `[top, right, bottom, left]` in logical pixels (e.g., curved cluster bezel).
    #[serde(default)]
    pub safe_insets: [u16; 4],
    /// Supported pixel/codec formats in Cluster preference order.
    #[serde(default = "default_supported_formats")]
    pub supported_formats: Vec<FrameFormat>,
    /// Maximum frame rate Cluster will accept for this slot.
    #[serde(default = "default_max_fps")]
    pub max_fps: u8,
    /// Maximum encoded frame byte budget Cluster will accept.
    #[serde(default = "default_max_frame_bytes")]
    pub max_frame_bytes: u32,
}

impl SlotGeometry {
    /// Fallback geometry used before `starship-shell` reports its live display dimensions.
    pub fn default_cluster_slot() -> Self {
        Self {
            physical_width: 640,
            physical_height: 480,
            logical_width: 640,
            logical_height: 480,
            scale_x100: 100,
            safe_insets: [0, 0, 0, 0],
            supported_formats: default_supported_formats(),
            max_fps: MAX_FRAME_FPS,
            max_frame_bytes: MAX_FRAME_ENCODED_BYTES as u32,
        }
    }

    pub fn from_logical_and_scale(logical_width: u32, logical_height: u32, scale_x100: u16) -> Self {
        let clamped_scale = scale_x100.clamp(50, 400);
        let lw = logical_width.clamp(1, MAX_FRAME_WIDTH);
        let lh = logical_height.clamp(1, MAX_FRAME_HEIGHT);
        let pw = ((u64::from(lw) * u64::from(clamped_scale) + 50) / 100)
            .clamp(1, u64::from(MAX_FRAME_WIDTH)) as u32;
        let ph = ((u64::from(lh) * u64::from(clamped_scale) + 50) / 100)
            .clamp(1, u64::from(MAX_FRAME_HEIGHT)) as u32;
        Self {
            physical_width: pw,
            physical_height: ph,
            logical_width: lw,
            logical_height: lh,
            scale_x100: clamped_scale,
            safe_insets: [0, 0, 0, 0],
            supported_formats: default_supported_formats(),
            max_fps: MAX_FRAME_FPS,
            max_frame_bytes: MAX_FRAME_ENCODED_BYTES as u32,
        }
    }

    pub fn validate(&self) -> io::Result<()> {
        if self.physical_width == 0 || self.physical_width > MAX_FRAME_WIDTH {
            return Err(invalid_data(format!(
                "slot physical_width {} outside 1..={MAX_FRAME_WIDTH}",
                self.physical_width
            )));
        }
        if self.physical_height == 0 || self.physical_height > MAX_FRAME_HEIGHT {
            return Err(invalid_data(format!(
                "slot physical_height {} outside 1..={MAX_FRAME_HEIGHT}",
                self.physical_height
            )));
        }
        if self.logical_width == 0 || self.logical_width > MAX_FRAME_WIDTH {
            return Err(invalid_data(format!(
                "slot logical_width {} outside 1..={MAX_FRAME_WIDTH}",
                self.logical_width
            )));
        }
        if self.logical_height == 0 || self.logical_height > MAX_FRAME_HEIGHT {
            return Err(invalid_data(format!(
                "slot logical_height {} outside 1..={MAX_FRAME_HEIGHT}",
                self.logical_height
            )));
        }
        if !(50..=400).contains(&self.scale_x100) {
            return Err(invalid_data(format!(
                "slot scale_x100 {} outside 50..=400",
                self.scale_x100
            )));
        }
        if self.supported_formats.is_empty() || self.supported_formats.len() > 8 {
            return Err(invalid_data("slot supported_formats must have 1..=8 entries"));
        }
        if self.max_fps == 0 || self.max_fps > MAX_FRAME_FPS {
            return Err(invalid_data(format!(
                "slot max_fps {} outside 1..={MAX_FRAME_FPS}",
                self.max_fps
            )));
        }
        if self.max_frame_bytes == 0 || self.max_frame_bytes as usize > MAX_FRAME_RAW_BYTES {
            return Err(invalid_data(format!(
                "slot max_frame_bytes {} out of bounds",
                self.max_frame_bytes
            )));
        }
        Ok(())
    }

    /// Negotiate the exact stream contract for an app's requested mode against this cluster slot.
    ///
    /// - Keeps requested dimensions if they already fit within the slot & format cap, or clamps
    ///   them cleanly to the slot's physical resolution (and raw uncompressed caps).
    /// - For high-res slots (`> 1024px`) where the app requested a raw format, upgrades to `Jpeg`
    ///   if supported by the slot (or clamps raw bounds to `MAX_RAW_FRAME_*`).
    pub fn negotiate_mode(&self, requested: WidgetPayloadMode) -> WidgetPayloadMode {
        match requested {
            WidgetPayloadMode::StructuredCard => WidgetPayloadMode::StructuredCard,
            WidgetPayloadMode::FrameStream {
                max_width,
                max_height,
                format,
                max_fps,
            } => {
                let mut negotiated_format = if self.supported_formats.contains(&format) {
                    format
                } else {
                    self.supported_formats
                        .first()
                        .copied()
                        .unwrap_or(FrameFormat::Jpeg)
                };
                let target_w = max_width.min(self.physical_width).clamp(1, MAX_FRAME_WIDTH);
                let target_h = max_height.min(self.physical_height).clamp(1, MAX_FRAME_HEIGHT);

                let (final_w, final_h) = if negotiated_format.is_raw()
                    && (target_w > MAX_RAW_FRAME_WIDTH || target_h > MAX_RAW_FRAME_HEIGHT)
                {
                    if self.supported_formats.contains(&FrameFormat::Jpeg) {
                        negotiated_format = FrameFormat::Jpeg;
                        (target_w, target_h)
                    } else {
                        (
                            target_w.min(MAX_RAW_FRAME_WIDTH),
                            target_h.min(MAX_RAW_FRAME_HEIGHT),
                        )
                    }
                } else {
                    (target_w, target_h)
                };

                WidgetPayloadMode::FrameStream {
                    max_width: final_w,
                    max_height: final_h,
                    format: negotiated_format,
                    max_fps: max_fps.min(self.max_fps).clamp(1, MAX_FRAME_FPS),
                }
            }
        }
    }
}

/// Session negotiation mode between Infotainment and Cluster.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum WidgetPayloadMode {
    /// Mode A: Typed native cards rendered by trusted QML templates inside `starship-shell`.
    StructuredCard,
    /// Mode B: Bounded, rate-limited pixel frame stream rendered safely by `starship-shell`.
    FrameStream {
        max_width: u32,
        max_height: u32,
        format: FrameFormat,
        #[serde(default = "default_frame_fps")]
        max_fps: u8,
    },
}

impl WidgetPayloadMode {
    pub fn validate(&self) -> io::Result<()> {
        match *self {
            Self::StructuredCard => Ok(()),
            Self::FrameStream {
                max_width,
                max_height,
                format,
                max_fps,
            } => {
                let (w_cap, h_cap) = if format.is_raw() {
                    (MAX_RAW_FRAME_WIDTH, MAX_RAW_FRAME_HEIGHT)
                } else {
                    (MAX_FRAME_WIDTH, MAX_FRAME_HEIGHT)
                };
                if max_width == 0 || max_width > w_cap {
                    return Err(invalid_data(format!(
                        "max_width {max_width} outside 1..={w_cap} for {format:?}"
                    )));
                }
                if max_height == 0 || max_height > h_cap {
                    return Err(invalid_data(format!(
                        "max_height {max_height} outside 1..={h_cap} for {format:?}"
                    )));
                }
                if max_fps == 0 || max_fps > MAX_FRAME_FPS {
                    return Err(invalid_data(format!(
                        "max_fps {max_fps} outside 1..={MAX_FRAME_FPS}"
                    )));
                }
                Ok(())
            }
        }
    }
}

/// Mode A: Typed native card payloads with strict field bounds.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "card_kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CardPayload {
    NowPlaying {
        title: String,
        artist: String,
        album: String,
        progress_ms: u64,
        duration_ms: u64,
        playing: bool,
    },
    TurnByTurn {
        instruction: String,
        distance_meters: u32,
        street_name: String,
        maneuver: String,
    },
    StatusCard {
        title: String,
        subtitle: String,
        badge: String,
        items: Vec<(String, String)>,
    },
}

impl CardPayload {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::NowPlaying { .. } => "now_playing",
            Self::TurnByTurn { .. } => "turn_by_turn",
            Self::StatusCard { .. } => "status_card",
        }
    }

    pub fn validate(&self) -> io::Result<()> {
        match self {
            Self::NowPlaying {
                title,
                artist,
                album,
                progress_ms: _,
                duration_ms: _,
                playing: _,
            } => {
                validate_text("now_playing.title", title, MAX_TEXT_LEN, false)?;
                validate_text("now_playing.artist", artist, MAX_TEXT_LEN, true)?;
                validate_text("now_playing.album", album, MAX_TEXT_LEN, true)?;
            }
            Self::TurnByTurn {
                instruction,
                distance_meters: _,
                street_name,
                maneuver,
            } => {
                validate_text("turn_by_turn.instruction", instruction, MAX_TEXT_LEN, false)?;
                validate_text("turn_by_turn.street_name", street_name, MAX_TEXT_LEN, true)?;
                validate_text("turn_by_turn.maneuver", maneuver, MAX_MANEUVER_LEN, false)?;
            }
            Self::StatusCard {
                title,
                subtitle,
                badge,
                items,
            } => {
                validate_text("status_card.title", title, MAX_TEXT_LEN, false)?;
                validate_text("status_card.subtitle", subtitle, MAX_TEXT_LEN, true)?;
                validate_text("status_card.badge", badge, MAX_BADGE_LEN, true)?;
                if items.len() > MAX_STATUS_ITEMS {
                    return Err(invalid_data(format!(
                        "status_card.items exceeds {MAX_STATUS_ITEMS} entries ({})",
                        items.len()
                    )));
                }
                for (key, value) in items {
                    validate_text("status_card.item.key", key, MAX_ITEM_KEY_LEN, false)?;
                    validate_text("status_card.item.value", value, MAX_ITEM_VALUE_LEN, false)?;
                }
            }
        }
        Ok(())
    }

    pub fn to_json_string(&self) -> io::Result<String> {
        self.validate()?;
        serde_json::to_string(self).map_err(io::Error::other)
    }
}

/// Mode B: Validated, bounded pixel/image frame payload.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FramePayload {
    pub width: u32,
    pub height: u32,
    pub format: FrameFormat,
    /// Monotonic per-session frame sequence number (echoed in `FrameAck`).
    pub seq: u64,
    pub data: Vec<u8>,
}

impl FramePayload {
    pub fn validate(&self) -> io::Result<()> {
        let (w_cap, h_cap) = if self.format.is_raw() {
            (MAX_RAW_FRAME_WIDTH, MAX_RAW_FRAME_HEIGHT)
        } else {
            (MAX_FRAME_WIDTH, MAX_FRAME_HEIGHT)
        };
        if self.width == 0 || self.width > w_cap {
            return Err(invalid_data(format!(
                "frame width {} outside 1..={w_cap} for {:?}",
                self.width, self.format
            )));
        }
        if self.height == 0 || self.height > h_cap {
            return Err(invalid_data(format!(
                "frame height {} outside 1..={h_cap} for {:?}",
                self.height, self.format
            )));
        }
        if self.data.is_empty() {
            return Err(invalid_data("frame payload data cannot be empty"));
        }

        let pixels = (self.width as usize)
            .checked_mul(self.height as usize)
            .ok_or_else(|| invalid_data("frame dimension overflow"))?;

        match self.format {
            FrameFormat::Rgba8888 => {
                let expected = pixels
                    .checked_mul(4)
                    .ok_or_else(|| invalid_data("rgba8888 byte count overflow"))?;
                if expected > MAX_FRAME_RAW_BYTES {
                    return Err(invalid_data("rgba8888 frame exceeds MAX_FRAME_RAW_BYTES"));
                }
                if self.data.len() != expected {
                    return Err(invalid_data(format!(
                        "rgba8888 payload size {} != expected {expected}",
                        self.data.len()
                    )));
                }
            }
            FrameFormat::Rgb888 => {
                let expected = pixels
                    .checked_mul(3)
                    .ok_or_else(|| invalid_data("rgb888 byte count overflow"))?;
                if expected > MAX_FRAME_RAW_BYTES {
                    return Err(invalid_data("rgb888 frame exceeds MAX_FRAME_RAW_BYTES"));
                }
                if self.data.len() != expected {
                    return Err(invalid_data(format!(
                        "rgb888 payload size {} != expected {expected}",
                        self.data.len()
                    )));
                }
            }
            FrameFormat::Png => {
                if self.data.len() > MAX_FRAME_ENCODED_BYTES {
                    return Err(invalid_data(format!(
                        "png frame size {} exceeds {MAX_FRAME_ENCODED_BYTES}",
                        self.data.len()
                    )));
                }
                let (encoded_w, encoded_h) = parse_png_dimensions(&self.data)?;
                if encoded_w != self.width || encoded_h != self.height {
                    return Err(invalid_data(format!(
                        "png IHDR dimensions {encoded_w}x{encoded_h} do not match declared {}x{}",
                        self.width, self.height
                    )));
                }
            }
            FrameFormat::Jpeg => {
                if self.data.len() > MAX_FRAME_ENCODED_BYTES {
                    return Err(invalid_data(format!(
                        "jpeg frame size {} exceeds {MAX_FRAME_ENCODED_BYTES}",
                        self.data.len()
                    )));
                }
                let (encoded_w, encoded_h) = parse_jpeg_dimensions(&self.data)?;
                if encoded_w != self.width || encoded_h != self.height {
                    return Err(invalid_data(format!(
                        "jpeg SOF dimensions {encoded_w}x{encoded_h} do not match declared {}x{}",
                        self.width, self.height
                    )));
                }
            }
        }
        Ok(())
    }

    pub fn validate_against_mode(&self, mode: WidgetPayloadMode) -> io::Result<()> {
        self.validate()?;
        match mode {
            WidgetPayloadMode::StructuredCard => Err(invalid_data(
                "frame payload rejected for StructuredCard session",
            )),
            WidgetPayloadMode::FrameStream {
                max_width,
                max_height,
                format,
                max_fps: _,
            } => {
                if self.format != format {
                    return Err(invalid_data(format!(
                        "frame format {:?} does not match negotiated {:?}",
                        self.format, format
                    )));
                }
                if self.width > max_width || self.height > max_height {
                    return Err(invalid_data(format!(
                        "frame {}x{} exceeds negotiated bounds {}x{}",
                        self.width, self.height, max_width, max_height
                    )));
                }
                Ok(())
            }
        }
    }

    pub fn encode_binary(&self) -> io::Result<Vec<u8>> {
        self.validate()?;
        let data_len = u32::try_from(self.data.len()).map_err(io::Error::other)?;
        let mut out = Vec::with_capacity(FRAME_BINARY_HEADER_SIZE + self.data.len());
        out.extend_from_slice(&self.width.to_be_bytes());
        out.extend_from_slice(&self.height.to_be_bytes());
        out.push(self.format.to_u8());
        out.extend_from_slice(&[0u8; 3]);
        out.extend_from_slice(&data_len.to_be_bytes());
        out.extend_from_slice(&self.seq.to_be_bytes());
        out.extend_from_slice(&self.data);
        Ok(out)
    }

    pub fn decode_binary(bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() < FRAME_BINARY_HEADER_SIZE {
            return Err(invalid_data("truncated frame binary header"));
        }
        let width = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let height = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let format = FrameFormat::from_u8(bytes[8])
            .ok_or_else(|| invalid_data(format!("unknown frame format tag {}", bytes[8])))?;
        let data_len = u32::from_be_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
        let seq = u64::from_be_bytes(bytes[16..24].try_into().unwrap());
        if bytes.len() != FRAME_BINARY_HEADER_SIZE + data_len {
            return Err(invalid_data("frame binary payload length mismatch"));
        }
        let frame = Self {
            width,
            height,
            format,
            seq,
            data: bytes[FRAME_BINARY_HEADER_SIZE..].to_vec(),
        };
        frame.validate()?;
        Ok(frame)
    }
}

/// Infotainment App -> Widget Host control messages over `widget-host.sock` or broker FD.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostRequest {
    OpenSession {
        widget_id: String,
        mode: WidgetPayloadMode,
    },
    Heartbeat {
        session_id: u64,
        seq: u64,
    },
    CloseSession {
        session_id: u64,
    },
}

/// Widget Host -> Infotainment App events.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostEvent {
    Denied {
        reason: DenyReason,
    },
    Approved {
        session_id: u64,
        mode: WidgetPayloadMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        geometry: Option<SlotGeometry>,
        #[serde(default = "default_credit_window")]
        credit_window: u16,
    },
    /// Emitted when Cluster resizes or changes display scaling during an active session.
    Reconfigure {
        session_id: u64,
        mode: WidgetPayloadMode,
        geometry: SlotGeometry,
    },
    /// Flow-control acknowledgment emitted by Cluster once a Mode B frame is accepted/presented.
    FrameAck {
        session_id: u64,
        seq: u64,
        credits: u16,
    },
    /// Emitted once the first validated card or frame has been presented by Cluster.
    Presented {
        session_id: u64,
    },
    HeartbeatAck {
        session_id: u64,
        seq: u64,
    },
    /// Emitted if the widget session could not be presented or was torn down by Cluster.
    NotPresented {
        session_id: u64,
        reason: DropReason,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DenyReason {
    PolicyDenied,
    ClusterUnavailable,
    InvalidRequest,
    InvalidPayload,
    AlreadyActive,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DropReason {
    NeverPresented,
    RateLimitExceeded,
    InvalidPayload,
    Preempted,
    LeaseExpired,
    InfotainmentDisconnected,
    SystemClosed,
}

/// Control messages carried over `WIDGET_BOARD_SOCKET` (`board0`)
/// between Infotainment Widget Host and Cluster Widget Receiver (`starshipd`).
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BoardControlRequest {
    OpenWidget {
        session_id: u64,
        widget_id: String,
        mode: WidgetPayloadMode,
    },
    Heartbeat {
        session_id: u64,
        seq: u64,
    },
    CloseWidget {
        session_id: u64,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BoardControlEvent {
    Approved {
        session_id: u64,
        mode: WidgetPayloadMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        geometry: Option<SlotGeometry>,
        #[serde(default = "default_credit_window")]
        credit_window: u16,
    },
    Reconfigure {
        session_id: u64,
        mode: WidgetPayloadMode,
        geometry: SlotGeometry,
    },
    FrameAck {
        session_id: u64,
        seq: u64,
        credits: u16,
    },
    Denied {
        session_id: u64,
        reason: DenyReason,
    },
    Presented {
        session_id: u64,
    },
    HeartbeatAck {
        session_id: u64,
        seq: u64,
    },
    NotPresented {
        session_id: u64,
        reason: DropReason,
    },
}

/// Multiplex frame tags used on both `widget-host` and `widget-board` streams.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BoardFrameKind {
    Control = 0x01,
    CardPayload = 0x02,
    FramePayload = 0x03,
}

impl BoardFrameKind {
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            0x01 => Some(Self::Control),
            0x02 => Some(Self::CardPayload),
            0x03 => Some(Self::FramePayload),
            _ => None,
        }
    }
}

/// Reverse-direction status report sent from `starship-shell` back to Cluster `starshipd`
/// over the bidirectional `STARSHIP_CLUSTER_WIDGET_STATE_SOCKET`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ShellReport {
    SlotGeometry { geometry: SlotGeometry },
    FramePresented { seq: u64 },
}

pub fn encode_shell_report(report: &ShellReport) -> io::Result<Vec<u8>> {
    if let ShellReport::SlotGeometry { geometry } = report {
        geometry.validate()?;
    }
    encode_control(report)
}

pub fn decode_shell_report_body(body: &[u8]) -> io::Result<ShellReport> {
    let report: ShellReport = decode_control(body)?;
    if let ShellReport::SlotGeometry { ref geometry } = report {
        geometry.validate()?;
    }
    Ok(report)
}

/// Local trusted presentation update sent from Cluster `starshipd` to `starship-shell`
/// over `STARSHIP_CLUSTER_WIDGET_STATE_SOCKET`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ClusterPresentation {
    Idle,
    Card {
        widget_id: String,
        card: CardPayload,
    },
    Frame {
        widget_id: String,
        frame: FramePayload,
    },
}

const PRESENTATION_TAG_IDLE: u8 = 0x00;
const PRESENTATION_TAG_CARD: u8 = 0x01;
const PRESENTATION_TAG_FRAME: u8 = 0x02;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Envelope<T> {
    version: u32,
    message: T,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PresentedCardWire {
    widget_id: String,
    card: CardPayload,
}

pub fn checked_control_length(length: u32) -> io::Result<usize> {
    match length as usize {
        length @ 1..=MAX_CONTROL_BYTES => Ok(length),
        _ => Err(invalid_data("invalid widget control message size")),
    }
}

pub fn checked_board_frame_length(length: u32) -> io::Result<usize> {
    match length as usize {
        length @ 1..=MAX_BOARD_FRAME_BYTES => Ok(length),
        _ => Err(invalid_data("invalid widget board frame size")),
    }
}

pub fn checked_presentation_length(length: u32) -> io::Result<usize> {
    match length as usize {
        length @ 1..=MAX_PRESENTATION_BYTES => Ok(length),
        _ => Err(invalid_data("invalid cluster presentation frame size")),
    }
}

pub fn encode_control<T: Serialize>(message: &T) -> io::Result<Vec<u8>> {
    let payload = serde_json::to_vec(&Envelope {
        version: VERSION,
        message,
    })?;
    let length = u32::try_from(payload.len()).map_err(io::Error::other)?;
    checked_control_length(length)?;
    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&length.to_be_bytes());
    frame.extend(payload);
    Ok(frame)
}

pub fn decode_control<T: DeserializeOwned>(payload: &[u8]) -> io::Result<T> {
    if payload.is_empty() || payload.len() > MAX_CONTROL_BYTES {
        return Err(invalid_data("widget control payload out of bounds"));
    }
    let Envelope { version, message } = serde_json::from_slice(payload)?;
    if version != VERSION {
        return Err(invalid_data("unsupported widget message version"));
    }
    Ok(message)
}

/// Encode a multiplexed frame:
/// `[4-byte big-endian total length][1-byte BoardFrameKind][payload]`.
pub fn encode_board_frame(kind: BoardFrameKind, payload: &[u8]) -> io::Result<Vec<u8>> {
    let total_len = 1usize
        .checked_add(payload.len())
        .ok_or_else(|| invalid_data("frame overflow"))?;
    let len_u32 = u32::try_from(total_len).map_err(io::Error::other)?;
    checked_board_frame_length(len_u32)?;
    let mut out = Vec::with_capacity(4 + total_len);
    out.extend_from_slice(&len_u32.to_be_bytes());
    out.push(kind as u8);
    out.extend_from_slice(payload);
    Ok(out)
}

/// Decode a complete multiplexed frame previously encoded with `encode_board_frame`.
pub fn decode_board_frame(frame: &[u8]) -> io::Result<(BoardFrameKind, &[u8])> {
    if frame.len() < 5 {
        return Err(invalid_data("truncated board frame"));
    }
    let total_len = checked_board_frame_length(u32::from_be_bytes([
        frame[0], frame[1], frame[2], frame[3],
    ]))?;
    if frame.len() != 4 + total_len {
        return Err(invalid_data("board frame length mismatch"));
    }
    let kind = BoardFrameKind::from_u8(frame[4])
        .ok_or_else(|| invalid_data("unknown board frame kind"))?;
    Ok((kind, &frame[5..]))
}

/// Encode a validated Mode A card payload body (`[session_id: u64 BE][control JSON]`).
pub fn encode_card_frame(session_id: u64, card: &CardPayload) -> io::Result<Vec<u8>> {
    card.validate()?;
    let encoded = encode_control(card)?;
    let body = &encoded[4..];
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(&session_id.to_be_bytes());
    out.extend_from_slice(body);
    Ok(out)
}

/// Decode and validate a Mode A card payload body.
pub fn decode_card_frame(payload: &[u8]) -> io::Result<(u64, CardPayload)> {
    if payload.len() < 9 {
        return Err(invalid_data("truncated card payload frame"));
    }
    let session_id = u64::from_be_bytes(payload[0..8].try_into().unwrap());
    let card: CardPayload = decode_control(&payload[8..])?;
    card.validate()?;
    Ok((session_id, card))
}

/// Encode a validated Mode B pixel frame body (`[session_id: u64 BE][binary FramePayload]`).
pub fn encode_pixel_frame(session_id: u64, frame: &FramePayload) -> io::Result<Vec<u8>> {
    let encoded = frame.encode_binary()?;
    let mut out = Vec::with_capacity(8 + encoded.len());
    out.extend_from_slice(&session_id.to_be_bytes());
    out.extend_from_slice(&encoded);
    Ok(out)
}

/// Decode and validate a Mode B pixel frame body.
pub fn decode_pixel_frame(payload: &[u8]) -> io::Result<(u64, FramePayload)> {
    if payload.len() < 8 + FRAME_BINARY_HEADER_SIZE {
        return Err(invalid_data("truncated pixel frame"));
    }
    let session_id = u64::from_be_bytes(payload[0..8].try_into().unwrap());
    let frame = FramePayload::decode_binary(&payload[8..])?;
    Ok((session_id, frame))
}

/// Encode a `ClusterPresentation` message for `STARSHIP_CLUSTER_WIDGET_STATE_SOCKET`:
/// `[4-byte big-endian length][1-byte tag][payload]`.
pub fn encode_presentation(update: &ClusterPresentation) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    match update {
        ClusterPresentation::Idle => {
            body.push(PRESENTATION_TAG_IDLE);
        }
        ClusterPresentation::Card { widget_id, card } => {
            validate_widget_id(widget_id)?;
            card.validate()?;
            body.push(PRESENTATION_TAG_CARD);
            let encoded = encode_control(&PresentedCardWire {
                widget_id: widget_id.clone(),
                card: card.clone(),
            })?;
            body.extend_from_slice(&encoded[4..]);
        }
        ClusterPresentation::Frame { widget_id, frame } => {
            validate_widget_id(widget_id)?;
            let bin = frame.encode_binary()?;
            let id_bytes = widget_id.as_bytes();
            let id_len = u16::try_from(id_bytes.len()).map_err(io::Error::other)?;
            body.reserve(1 + 2 + id_bytes.len() + bin.len());
            body.push(PRESENTATION_TAG_FRAME);
            body.extend_from_slice(&id_len.to_be_bytes());
            body.extend_from_slice(id_bytes);
            body.extend_from_slice(&bin);
        }
    }
    let len = u32::try_from(body.len()).map_err(io::Error::other)?;
    checked_presentation_length(len)?;
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Decode the body (after the 4-byte big-endian length prefix) of a `ClusterPresentation`.
pub fn decode_presentation_body(body: &[u8]) -> io::Result<ClusterPresentation> {
    if body.is_empty() || body.len() > MAX_PRESENTATION_BYTES {
        return Err(invalid_data("invalid presentation body length"));
    }
    match body[0] {
        PRESENTATION_TAG_IDLE => {
            if body.len() != 1 {
                return Err(invalid_data("unexpected trailing bytes in Idle update"));
            }
            Ok(ClusterPresentation::Idle)
        }
        PRESENTATION_TAG_CARD => {
            let wire: PresentedCardWire = decode_control(&body[1..])?;
            validate_widget_id(&wire.widget_id)?;
            wire.card.validate()?;
            Ok(ClusterPresentation::Card {
                widget_id: wire.widget_id,
                card: wire.card,
            })
        }
        PRESENTATION_TAG_FRAME => {
            if body.len() < 3 {
                return Err(invalid_data("truncated Frame presentation header"));
            }
            let id_len = u16::from_be_bytes([body[1], body[2]]) as usize;
            if body.len() < 3 + id_len {
                return Err(invalid_data("truncated Frame presentation widget_id"));
            }
            let widget_id = std::str::from_utf8(&body[3..3 + id_len])
                .map_err(|_| invalid_data("invalid UTF-8 widget_id in Frame presentation"))?
                .to_owned();
            validate_widget_id(&widget_id)?;
            let frame = FramePayload::decode_binary(&body[3 + id_len..])?;
            Ok(ClusterPresentation::Frame { widget_id, frame })
        }
        other => Err(invalid_data(format!("unknown presentation tag {other}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_and_board_frame_roundtrip() {
        let req = HostRequest::OpenSession {
            widget_id: "org.starship.music.now_playing".into(),
            mode: WidgetPayloadMode::FrameStream {
                max_width: 640,
                max_height: 480,
                format: FrameFormat::Rgba8888,
                max_fps: 20,
            },
        };
        let encoded_ctrl = encode_control(&req).unwrap();
        let frame = encode_board_frame(BoardFrameKind::Control, &encoded_ctrl[4..]).unwrap();
        let (kind, body) = decode_board_frame(&frame).unwrap();
        assert_eq!(kind, BoardFrameKind::Control);
        let decoded: HostRequest = decode_control(body).unwrap();
        assert_eq!(decoded, req);

        let ev = HostEvent::NotPresented {
            session_id: 42,
            reason: DropReason::RateLimitExceeded,
        };
        let ev_ctrl = encode_control(&ev).unwrap();
        let decoded_ev: HostEvent = decode_control(&ev_ctrl[4..]).unwrap();
        assert_eq!(decoded_ev, ev);
    }

    #[test]
    fn card_payload_roundtrips_and_enforces_string_and_item_bounds() {
        let now_playing = CardPayload::NowPlaying {
            title: "Starlight".into(),
            artist: "Muse".into(),
            album: "Black Holes and Revelations".into(),
            progress_ms: 42_000,
            duration_ms: 240_000,
            playing: true,
        };
        let wire = encode_card_frame(7, &now_playing).unwrap();
        let (sid, back) = decode_card_frame(&wire).unwrap();
        assert_eq!(sid, 7);
        assert_eq!(back, now_playing);

        let tbt = CardPayload::TurnByTurn {
            instruction: "Turn right onto Market St".into(),
            distance_meters: 250,
            street_name: "Market St".into(),
            maneuver: "turn_right".into(),
        };
        assert!(tbt.validate().is_ok());

        let status = CardPayload::StatusCard {
            title: "Charging".into(),
            subtitle: "Supercharger Bay 4".into(),
            badge: "FAST".into(),
            items: vec![
                ("Power".into(), "142 kW".into()),
                ("Target".into(), "80%".into()),
            ],
        };
        assert!(status.validate().is_ok());

        // Oversized title must be rejected.
        let overlong = CardPayload::NowPlaying {
            title: "x".repeat(MAX_TEXT_LEN + 1),
            artist: "A".into(),
            album: "B".into(),
            progress_ms: 0,
            duration_ms: 1000,
            playing: true,
        };
        assert!(overlong.validate().is_err());
        assert!(encode_card_frame(1, &overlong).is_err());

        // Control characters must be rejected.
        let ctrl_chars = CardPayload::TurnByTurn {
            instruction: "Turn\nright".into(),
            distance_meters: 100,
            street_name: "Main".into(),
            maneuver: "turn_right".into(),
        };
        assert!(ctrl_chars.validate().is_err());

        // Too many items in StatusCard must be rejected.
        let too_many_items = CardPayload::StatusCard {
            title: "Telemetry".into(),
            subtitle: "Overflow".into(),
            badge: "WARN".into(),
            items: (0..=MAX_STATUS_ITEMS)
                .map(|i| (format!("K{i}"), format!("V{i}")))
                .collect(),
        };
        assert!(too_many_items.validate().is_err());
    }

    fn make_png_header(width: u32, height: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity(PNG_MIN_IHDR_LEN);
        out.extend_from_slice(&PNG_MAGIC);
        out.extend_from_slice(&13u32.to_be_bytes());
        out.extend_from_slice(b"IHDR");
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&[8, 6, 0, 0, 0]); // bit depth, color type, compression, filter, interlace
        out.extend_from_slice(&[0u8; 4]); // CRC placeholder
        out
    }

    fn make_jpeg_header(sof_marker: u8, width: u16, height: u16) -> Vec<u8> {
        let mut out = vec![0xff, 0xd8]; // SOI
        // APP0 JFIF segment (16 bytes total)
        out.extend_from_slice(&[0xff, 0xe0, 0x00, 0x10]);
        out.extend_from_slice(&[0u8; 14]);
        // DHT segment (should be skipped, not treated as SOF!)
        out.extend_from_slice(&[0xff, 0xc4, 0x00, 0x04, 0x00, 0x00]);
        // Extra 0xFF fill byte before SOF marker
        out.extend_from_slice(&[0xff, 0xff, sof_marker, 0x00, 0x0b, 0x08]);
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&[0x01, 0x01, 0x11, 0x00]); // 1 component
        out.extend_from_slice(&[0xff, 0xd9]); // EOI
        out
    }

    #[test]
    fn frame_payload_validates_dimensions_magic_and_mode_bounds() {
        let rgba = FramePayload {
            width: 16,
            height: 8,
            format: FrameFormat::Rgba8888,
            seq: 1,
            data: vec![0xaa; 16 * 8 * 4],
        };
        let mode = WidgetPayloadMode::FrameStream {
            max_width: 320,
            max_height: 240,
            format: FrameFormat::Rgba8888,
            max_fps: 15,
        };
        assert!(rgba.validate_against_mode(mode).is_ok());

        let wire = encode_pixel_frame(99, &rgba).unwrap();
        let framed = encode_board_frame(BoardFrameKind::FramePayload, &wire).unwrap();
        let (kind, body) = decode_board_frame(&framed).unwrap();
        assert_eq!(kind, BoardFrameKind::FramePayload);
        let (sid, decoded) = decode_pixel_frame(body).unwrap();
        assert_eq!(sid, 99);
        assert_eq!(decoded, rgba);

        // Oversized dimensions rejected.
        let too_wide = FramePayload {
            width: MAX_FRAME_WIDTH + 1,
            height: 1,
            format: FrameFormat::Png,
            seq: 2,
            data: make_png_header(MAX_FRAME_WIDTH + 1, 1),
        };
        assert!(too_wide.validate().is_err());

        // High-res JPEG up to 2048x1536 accepted; raw RGBA above 1024x1024 rejected.
        let hi_res_jpeg = FramePayload {
            width: 1920,
            height: 1080,
            format: FrameFormat::Jpeg,
            seq: 3,
            data: make_jpeg_header(0xc0, 1920, 1080),
        };
        assert!(hi_res_jpeg.validate().is_ok());

        // Valid PNG with matching IHDR dimensions accepted.
        let ok_png = FramePayload {
            width: 256,
            height: 128,
            format: FrameFormat::Png,
            seq: 4,
            data: make_png_header(256, 128),
        };
        assert!(ok_png.validate().is_ok());

        // Oversized compressed PNG rejected.
        let mut huge_png = make_png_header(256, 256);
        huge_png.resize(MAX_FRAME_ENCODED_BYTES + 1, 0);
        let over_png = FramePayload {
            width: 256,
            height: 256,
            format: FrameFormat::Png,
            seq: 5,
            data: huge_png,
        };
        assert!(over_png.validate().is_err());

        // PNG without magic/IHDR rejected.
        let bogus_png = FramePayload {
            width: 32,
            height: 32,
            format: FrameFormat::Png,
            seq: 6,
            data: b"\x7fELFnot_a_png".to_vec(),
        };
        assert!(bogus_png.validate().is_err());

        // Valid JPEG SOF0 & SOF2 accepted.
        let ok_jpeg = FramePayload {
            width: 64,
            height: 48,
            format: FrameFormat::Jpeg,
            seq: 7,
            data: make_jpeg_header(0xc0, 64, 48),
        };
        assert!(ok_jpeg.validate().is_ok());
        let ok_prog_jpeg = FramePayload {
            width: 320,
            height: 240,
            format: FrameFormat::Jpeg,
            seq: 8,
            data: make_jpeg_header(0xc2, 320, 240),
        };
        assert!(ok_prog_jpeg.validate().is_ok());

        // Raw byte length mismatch rejected.
        let short_rgba = FramePayload {
            width: 4,
            height: 4,
            format: FrameFormat::Rgba8888,
            seq: 9,
            data: vec![0; 12],
        };
        assert!(short_rgba.validate().is_err());

        // Exceeding negotiated mode bounds rejected.
        let exceeds_mode = FramePayload {
            width: 400,
            height: 200,
            format: FrameFormat::Rgba8888,
            seq: 10,
            data: vec![0; 400 * 200 * 4],
        };
        assert!(exceeds_mode.validate_against_mode(mode).is_err());
        assert!(rgba
            .validate_against_mode(WidgetPayloadMode::StructuredCard)
            .is_err());
    }

    #[test]
    fn png_and_jpeg_reject_encoded_header_dimension_mismatches_and_decompression_bombs() {
        // Decompression bomb: declares 1x1, but PNG IHDR encodes 16384x16384.
        let png_bomb = FramePayload {
            width: 1,
            height: 1,
            format: FrameFormat::Png,
            seq: 1,
            data: make_png_header(16384, 16384),
        };
        assert!(png_bomb.validate().is_err());

        // Negotiated-bound bypass attempt: declares 32x32, but PNG IHDR encodes 512x512.
        let png_bypass = FramePayload {
            width: 32,
            height: 32,
            format: FrameFormat::Png,
            seq: 2,
            data: make_png_header(512, 512),
        };
        let small_png_mode = WidgetPayloadMode::FrameStream {
            max_width: 64,
            max_height: 64,
            format: FrameFormat::Png,
            max_fps: 15,
        };
        assert!(png_bypass.validate_against_mode(small_png_mode).is_err());

        // Truncated PNG (only magic, missing IHDR) rejected.
        let png_trunc = FramePayload {
            width: 16,
            height: 16,
            format: FrameFormat::Png,
            seq: 3,
            data: PNG_MAGIC.to_vec(),
        };
        assert!(png_trunc.validate().is_err());

        // Decompression bomb: declares 1x1, but JPEG SOF0 encodes 8192x8192.
        let jpeg_bomb = FramePayload {
            width: 1,
            height: 1,
            format: FrameFormat::Jpeg,
            seq: 4,
            data: make_jpeg_header(0xc0, 8192, 8192),
        };
        assert!(jpeg_bomb.validate().is_err());

        // Negotiated-bound bypass attempt: declares 32x32, but JPEG SOF encodes 256x256.
        let jpeg_bypass = FramePayload {
            width: 32,
            height: 32,
            format: FrameFormat::Jpeg,
            seq: 5,
            data: make_jpeg_header(0xc0, 256, 256),
        };
        let small_jpeg_mode = WidgetPayloadMode::FrameStream {
            max_width: 64,
            max_height: 64,
            format: FrameFormat::Jpeg,
            max_fps: 15,
        };
        assert!(jpeg_bypass.validate_against_mode(small_jpeg_mode).is_err());

        // JPEG missing SOF before SOS/EOI rejected.
        let jpeg_no_sof = FramePayload {
            width: 16,
            height: 16,
            format: FrameFormat::Jpeg,
            seq: 6,
            data: vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x04, 0x00, 0x00, 0xff, 0xd9],
        };
        assert!(jpeg_no_sof.validate().is_err());
    }

    #[test]
    fn presentation_wire_roundtrips_idle_card_and_frame() {
        for sample in [
            ClusterPresentation::Idle,
            ClusterPresentation::Card {
                widget_id: "org.starship.examples.card".into(),
                card: CardPayload::StatusCard {
                    title: "System".into(),
                    subtitle: "Zero-untrusted-code".into(),
                    badge: "OK".into(),
                    items: vec![("Mode".into(), "Native Card".into())],
                },
            },
            ClusterPresentation::Frame {
                widget_id: "org.starship.maps.radar".into(),
                frame: FramePayload {
                    width: 4,
                    height: 2,
                    format: FrameFormat::Rgb888,
                    seq: 77,
                    data: vec![0x42; 4 * 2 * 3],
                },
            },
        ] {
            let wire = encode_presentation(&sample).unwrap();
            let len = checked_presentation_length(u32::from_be_bytes(wire[0..4].try_into().unwrap()))
                .unwrap();
            assert_eq!(len + 4, wire.len());
            let back = decode_presentation_body(&wire[4..]).unwrap();
            assert_eq!(back, sample);
        }
    }

    #[test]
    fn widget_mode_and_id_validation_reject_invalid_values() {
        assert!(validate_widget_id("org.starship.examples").is_ok());
        assert!(validate_widget_id("").is_err());
        assert!(validate_widget_id("../evil").is_err());
        assert!(validate_widget_id(&"a".repeat(MAX_WIDGET_ID_LEN + 1)).is_err());

        assert!(WidgetPayloadMode::FrameStream {
            max_width: 0,
            max_height: 240,
            format: FrameFormat::Rgba8888,
            max_fps: 15,
        }
        .validate()
        .is_err());
        assert!(WidgetPayloadMode::FrameStream {
            max_width: 320,
            max_height: 240,
            format: FrameFormat::Rgba8888,
            max_fps: MAX_FRAME_FPS + 1,
        }
        .validate()
        .is_err());
    }

    #[test]
    fn slot_geometry_negotiation_and_shell_report_roundtrip() {
        let geom = SlotGeometry::from_logical_and_scale(640, 480, 200);
        assert_eq!(geom.physical_width, 1280);
        assert_eq!(geom.physical_height, 960);
        assert!(geom.validate().is_ok());

        // Requesting high-res JPEG gets locked to exact 1280x960 slot dimensions.
        let negotiated = geom.negotiate_mode(WidgetPayloadMode::FrameStream {
            max_width: 2048,
            max_height: 1536,
            format: FrameFormat::Jpeg,
            max_fps: 30,
        });
        assert_eq!(
            negotiated,
            WidgetPayloadMode::FrameStream {
                max_width: 1280,
                max_height: 960,
                format: FrameFormat::Jpeg,
                max_fps: 30,
            }
        );

        // Requesting small raw RGBA stays within requested size.
        let small_raw = geom.negotiate_mode(WidgetPayloadMode::FrameStream {
            max_width: 320,
            max_height: 240,
            format: FrameFormat::Rgba8888,
            max_fps: 15,
        });
        assert_eq!(
            small_raw,
            WidgetPayloadMode::FrameStream {
                max_width: 320,
                max_height: 240,
                format: FrameFormat::Rgba8888,
                max_fps: 15,
            }
        );

        // ShellReport roundtrip for SlotGeometry and FramePresented.
        for report in [
            ShellReport::SlotGeometry {
                geometry: geom.clone(),
            },
            ShellReport::FramePresented { seq: 42 },
        ] {
            let wire = encode_shell_report(&report).unwrap();
            let decoded = decode_shell_report_body(&wire[4..]).unwrap();
            assert_eq!(decoded, report);
        }

        // Reconfigure and FrameAck control roundtrip.
        let reconf = HostEvent::Reconfigure {
            session_id: 9,
            mode: negotiated,
            geometry: geom,
        };
        let reconf_wire = encode_control(&reconf).unwrap();
        assert_eq!(decode_control::<HostEvent>(&reconf_wire[4..]).unwrap(), reconf);

        let ack = HostEvent::FrameAck {
            session_id: 9,
            seq: 42,
            credits: 1,
        };
        let ack_wire = encode_control(&ack).unwrap();
        assert_eq!(decode_control::<HostEvent>(&ack_wire[4..]).unwrap(), ack);
    }
}
