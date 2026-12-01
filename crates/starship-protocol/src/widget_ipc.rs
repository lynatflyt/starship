//! Wire types and framing for zero-trust cluster widgets and the infotainment-to-cluster tunnel.

use serde::{de::DeserializeOwned, Deserialize, Deserializer, Serialize, Serializer};
use std::{collections::VecDeque, io};

pub const WIDGET_HOST_SOCKET: &str = "widget-host.sock";
pub const WIDGET_BOARD_SOCKET: &str = "widget-board.sock";
pub const VERSION: u32 = 1;
pub const ABI_VERSION: u32 = 1;

pub const MAX_CONTROL_BYTES: usize = 64 * 1024;
pub const MAX_DATA_PACKET_BYTES: usize = 256 * 1024;
pub const MAX_BUNDLE_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_ASSET_CACHE_BYTES: u64 = 64 * 1024 * 1024;

/// Hex-encoded 32-byte SHA-256 digest.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Sha256Digest(pub [u8; 32]);

impl Sha256Digest {
    pub fn to_hex(self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(64);
        for byte in self.0 {
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
        out
    }

    pub fn from_hex(s: &str) -> Result<Self, String> {
        if s.len() != 64 {
            return Err(format!("expected 64 hex chars, got {}", s.len()));
        }
        let bytes = s.as_bytes();
        let mut out = [0u8; 32];
        for (i, slot) in out.iter_mut().enumerate() {
            let hi = hex_nibble(bytes[i * 2])?;
            let lo = hex_nibble(bytes[i * 2 + 1])?;
            *slot = (hi << 4) | lo;
        }
        Ok(Self(out))
    }
}

fn hex_nibble(byte: u8) -> Result<u8, String> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        other => Err(format!("invalid hex byte: 0x{other:02x}")),
    }
}

impl Serialize for Sha256Digest {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for Sha256Digest {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::from_hex(&s).map_err(serde::de::Error::custom)
    }
}

/// Infotainment App -> System Host requests over `widget-host.sock`.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostRequest {
    OpenSession {
        widget_id: String,
        bundle_sha256: Sha256Digest,
        bundle_size: u64,
        arch: String,
    },
    CloseSession {
        session_id: u64,
    },
}

/// System Host -> Infotainment App events over `widget-host.sock`.
/// Notice: viewport dimensions, scale, and FPS are intentionally absent; the cluster widget
/// adapts natively via Wayland without exposing cluster layout policy to the infotainment app.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostEvent {
    Denied {
        reason: DenyReason,
    },
    /// Delivered alongside `data_fd` (and `upload_fd` if `upload_needed` is true) via `SCM_RIGHTS`.
    Approved {
        session_id: u64,
        upload_needed: bool,
    },
    UploadComplete {
        session_id: u64,
    },
    UploadFailed {
        session_id: u64,
        reason: String,
    },
    /// Emitted once the cluster binary signals `Ready` AND the compositor presents its first frame.
    Presented {
        session_id: u64,
    },
    /// Emitted if the window could not be presented or was torn down by the cluster.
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
    QuarantineBlocked,
    InvalidBundle,
    AlreadyActive,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DropReason {
    NeverPresented,
    GpuBudgetExceeded,
    GpuHang,
    Crashed,
    Preempted,
    LeaseExpired,
    SystemClosed,
}

/// Control messages carried over the Userland board tunnel (`WIDGET_BOARD_SOCKET`)
/// between Infotainment Widget Host and Cluster Supervisor (`starshipd`).
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BoardControlRequest {
    OpenWidget {
        session_id: u64,
        widget_id: String,
        bundle_sha256: Sha256Digest,
        bundle_size: u64,
        arch: String,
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
        upload_needed: bool,
    },
    Denied {
        session_id: u64,
        reason: DenyReason,
    },
    UploadComplete {
        session_id: u64,
    },
    UploadFailed {
        session_id: u64,
        reason: String,
    },
    Presented {
        session_id: u64,
    },
    NotPresented {
        session_id: u64,
        reason: DropReason,
    },
}

/// Board tunnel multiplex frame tags (distinct from `vehicle_ipc` so 3D streaming never blocks telemetry).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BoardFrameKind {
    Control = 0x01,
    BinaryChunk = 0x02,
    TunnelData = 0x03,
}

impl BoardFrameKind {
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            0x01 => Some(Self::Control),
            0x02 => Some(Self::BinaryChunk),
            0x03 => Some(Self::TunnelData),
            _ => None,
        }
    }
}

/// Typed channels on the `SOCK_SEQPACKET` tunnel (`data_fd` <-> `STARSHIP_WIDGET_CHAN_FD`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DataChannel {
    /// Reliable, ordered, highest priority (`Loaded`, `NeedAssets`, `Ready`, `Heartbeat`, `Shutdown`).
    Control = 0x01,
    /// Reliable, chunked, quota-governed asset stream (3D buildings, meshes, icon atlases).
    Asset = 0x02,
    /// Latest-wins navigation updates (camera pose, route deltas, active maneuver).
    NavData = 0x03,
}

impl DataChannel {
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            0x01 => Some(Self::Control),
            0x02 => Some(Self::Asset),
            0x03 => Some(Self::NavData),
            _ => None,
        }
    }
}

pub const DATA_FLAG_EOF: u8 = 0x01;
pub const DATA_FLAG_LATEST_WINS: u8 = 0x02;

/// Fixed 8-byte header prepended to every packet on `data_fd` / `STARSHIP_WIDGET_CHAN_FD`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DataPacketHeader {
    pub channel: DataChannel,
    pub flags: u8,
    pub payload_len: u32,
}

impl DataPacketHeader {
    pub const SIZE: usize = 8;

    pub fn encode(self) -> io::Result<[u8; Self::SIZE]> {
        checked_data_length(self.payload_len)?;
        let len = self.payload_len.to_be_bytes();
        Ok([
            self.channel as u8,
            self.flags,
            0,
            0,
            len[0],
            len[1],
            len[2],
            len[3],
        ])
    }

    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() < Self::SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated data packet header",
            ));
        }
        let channel = DataChannel::from_u8(bytes[0]).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "unknown widget data channel")
        })?;
        let flags = bytes[1];
        let payload_len = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        checked_data_length(payload_len)?;
        Ok(Self {
            channel,
            flags,
            payload_len,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DataPacket {
    pub channel: DataChannel,
    pub flags: u8,
    pub payload: Vec<u8>,
}

impl DataPacket {
    pub fn encode(&self) -> io::Result<Vec<u8>> {
        let payload_len = u32::try_from(self.payload.len()).map_err(io::Error::other)?;
        let header = DataPacketHeader {
            channel: self.channel,
            flags: self.flags,
            payload_len,
        }
        .encode()?;
        let mut out = Vec::with_capacity(DataPacketHeader::SIZE + self.payload.len());
        out.extend_from_slice(&header);
        out.extend_from_slice(&self.payload);
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        let header = DataPacketHeader::decode(bytes)?;
        let expected = DataPacketHeader::SIZE + header.payload_len as usize;
        if bytes.len() != expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "data packet length mismatch",
            ));
        }
        Ok(Self {
            channel: header.channel,
            flags: header.flags,
            payload: bytes[DataPacketHeader::SIZE..].to_vec(),
        })
    }
}

/// Control messages carried on `DataChannel::Control`.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WidgetControlMsg {
    /// Guest -> System -> Maps: sandbox binary started and initialized its Wayland + data FDs.
    Loaded { abi_version: u32 },
    /// System -> Guest / Maps: content-addressed assets already present in cluster LRU cache.
    CachedAssets { hashes: Vec<Sha256Digest> },
    /// Guest -> Maps: request streaming of missing asset hashes.
    NeedAssets { hashes: Vec<Sha256Digest> },
    /// Guest -> System: initial assets loaded, ready to present frames.
    Ready,
    /// Bidirectional liveness check (also resets Maps->Cluster staleness lease).
    Heartbeat { seq: u64 },
    /// System -> Guest: graceful shutdown notice prior to SIGKILL.
    Shutdown,
}

/// Priority & latest-wins scheduler for outbound widget tunnel packets.
/// - `Control` is strictly ordered and highest priority.
/// - `NavData` is medium priority and **latest-wins** (retains at most 1 queued frame, dropping stale ones).
/// - `Asset` is FIFO and yields to `Control` and `NavData`.
#[derive(Debug, Default)]
pub struct WidgetDataQueue {
    control: VecDeque<DataPacket>,
    latest_nav: Option<DataPacket>,
    assets: VecDeque<DataPacket>,
    pub dropped_nav_frames: u64,
}

impl WidgetDataQueue {
    pub fn push(&mut self, packet: DataPacket) {
        match packet.channel {
            DataChannel::Control => self.control.push_back(packet),
            DataChannel::NavData => {
                if self.latest_nav.replace(packet).is_some() {
                    self.dropped_nav_frames += 1;
                }
            }
            DataChannel::Asset => self.assets.push_back(packet),
        }
    }

    pub fn pop_next(&mut self) -> Option<DataPacket> {
        if let Some(pkt) = self.control.pop_front() {
            return Some(pkt);
        }
        if let Some(pkt) = self.latest_nav.take() {
            return Some(pkt);
        }
        self.assets.pop_front()
    }

    pub fn is_empty(&self) -> bool {
        self.control.is_empty() && self.latest_nav.is_none() && self.assets.is_empty()
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Envelope<T> {
    version: u32,
    message: T,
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

pub fn checked_control_length(length: u32) -> io::Result<usize> {
    match length as usize {
        length @ 1..=MAX_CONTROL_BYTES => Ok(length),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid widget control message size",
        )),
    }
}

pub fn checked_data_length(length: u32) -> io::Result<usize> {
    match length as usize {
        length @ 0..=MAX_DATA_PACKET_BYTES => Ok(length),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid widget data packet size",
        )),
    }
}

pub fn decode_control<T: DeserializeOwned>(payload: &[u8]) -> io::Result<T> {
    let Envelope { version, message } = serde_json::from_slice(payload)?;
    if version != VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported widget message version",
        ));
    }
    Ok(message)
}

/// Encode a multiplexed frame for `WIDGET_BOARD_SOCKET`:
/// `[4-byte big-endian total length][1-byte BoardFrameKind][payload]`.
pub fn encode_board_frame(kind: BoardFrameKind, payload: &[u8]) -> io::Result<Vec<u8>> {
    let total_len = 1usize
        .checked_add(payload.len())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "frame overflow"))?;
    if total_len > MAX_DATA_PACKET_BYTES + 64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "board frame exceeds max size",
        ));
    }
    let len_u32 = u32::try_from(total_len).map_err(io::Error::other)?;
    let mut out = Vec::with_capacity(4 + total_len);
    out.extend_from_slice(&len_u32.to_be_bytes());
    out.push(kind as u8);
    out.extend_from_slice(payload);
    Ok(out)
}

pub fn encode_binary_chunk(session_id: u64, offset: u64, eof: bool, data: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(17 + data.len());
    payload.extend_from_slice(&session_id.to_be_bytes());
    payload.extend_from_slice(&offset.to_be_bytes());
    payload.push(u8::from(eof));
    payload.extend_from_slice(data);
    payload
}

pub fn decode_binary_chunk(payload: &[u8]) -> io::Result<(u64, u64, bool, &[u8])> {
    if payload.len() < 17 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "truncated binary chunk",
        ));
    }
    let session_id = u64::from_be_bytes(payload[0..8].try_into().unwrap());
    let offset = u64::from_be_bytes(payload[8..16].try_into().unwrap());
    let eof = payload[16] != 0;
    Ok((session_id, offset, eof, &payload[17..]))
}

pub fn encode_tunnel_data(session_id: u64, packet: &DataPacket) -> io::Result<Vec<u8>> {
    let encoded_packet = packet.encode()?;
    let mut payload = Vec::with_capacity(8 + encoded_packet.len());
    payload.extend_from_slice(&session_id.to_be_bytes());
    payload.extend_from_slice(&encoded_packet);
    Ok(payload)
}

pub fn decode_tunnel_data(payload: &[u8]) -> io::Result<(u64, DataPacket)> {
    if payload.len() < 8 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "truncated tunnel data frame",
        ));
    }
    let session_id = u64::from_be_bytes(payload[0..8].try_into().unwrap());
    let packet = DataPacket::decode(&payload[8..])?;
    Ok((session_id, packet))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_hex_roundtrips_and_rejects_bad_input() {
        let digest = Sha256Digest([0xab; 32]);
        let json = serde_json::to_string(&digest).unwrap();
        assert_eq!(json, format!("\"{}\"", "ab".repeat(32)));
        let back: Sha256Digest = serde_json::from_str(&json).unwrap();
        assert_eq!(back, digest);
        assert!(Sha256Digest::from_hex("abcd").is_err());
        assert!(Sha256Digest::from_hex(&"zz".repeat(32)).is_err());
    }

    #[test]
    fn host_event_omits_cluster_geometry_and_roundtrips() {
        let event = HostEvent::NotPresented {
            session_id: 42,
            reason: DropReason::GpuBudgetExceeded,
        };
        let encoded = encode_control(&event).unwrap();
        let len = u32::from_be_bytes(encoded[0..4].try_into().unwrap()) as usize;
        assert_eq!(len + 4, encoded.len());
        let decoded: HostEvent = decode_control(&encoded[4..]).unwrap();
        assert_eq!(decoded, event);
    }

    #[test]
    fn data_packet_header_and_latest_wins_queue_prioritize_correctly() {
        let mut queue = WidgetDataQueue::default();
        queue.push(DataPacket {
            channel: DataChannel::Asset,
            flags: 0,
            payload: b"mesh1".to_vec(),
        });
        queue.push(DataPacket {
            channel: DataChannel::NavData,
            flags: DATA_FLAG_LATEST_WINS,
            payload: b"stale_pose".to_vec(),
        });
        queue.push(DataPacket {
            channel: DataChannel::NavData,
            flags: DATA_FLAG_LATEST_WINS,
            payload: b"fresh_pose".to_vec(),
        });
        queue.push(DataPacket {
            channel: DataChannel::Control,
            flags: 0,
            payload: b"ready".to_vec(),
        });

        assert_eq!(queue.dropped_nav_frames, 1);

        let first = queue.pop_next().unwrap();
        assert_eq!(first.channel, DataChannel::Control);
        let second = queue.pop_next().unwrap();
        assert_eq!(second.channel, DataChannel::NavData);
        assert_eq!(second.payload, b"fresh_pose");
        let third = queue.pop_next().unwrap();
        assert_eq!(third.channel, DataChannel::Asset);
        assert!(queue.is_empty());

        let wire = second.encode().unwrap();
        let decoded = DataPacket::decode(&wire).unwrap();
        assert_eq!(decoded, second);
    }
}
