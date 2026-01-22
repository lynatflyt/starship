use serde::{Deserialize, Serialize};
use zbus::zvariant::Type;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Type)]
pub struct MediaMetadata {
    pub title: String,
    pub artist: String,
    pub album: String,   // Empty if unknown
    pub art_url: String, // Empty if unknown
}

impl Default for MediaMetadata {
    fn default() -> Self {
        Self {
            title: "Unknown".to_string(),
            artist: "Unknown".to_string(),
            album: "".to_string(),
            art_url: "".to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Type)]
pub enum PlaybackStatus {
    Playing,
    Paused,
    Stopped,
    Buffering,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Type)]
pub enum MediaActionType {
    Play,
    Pause,
    PlayPause,
    Stop,
    Next,
    Previous,
    SeekForward,
    SeekBackward,
    Shuffle,
    Repeat,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Type)]
pub struct PlaybackState {
    pub status: PlaybackStatus,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub playback_rate: f32, // 1.0 = normal
    pub supported_actions: Vec<MediaActionType>,
}

impl Default for PlaybackState {
    fn default() -> Self {
        Self {
            status: PlaybackStatus::Stopped,
            position_ms: 0,
            duration_ms: 0,
            playback_rate: 1.0,
            supported_actions: vec![],
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Type)]
pub enum MediaCommandType {
    Play,
    Pause,
    PlayPause,
    Stop,
    Next,
    Previous,
    Seek,
}

/// Commands sent from System/QuickSettings to the App
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Type)]
pub struct MediaCommand {
    pub cmd: MediaCommandType,
    pub seek_position_ms: u64, // 0 if unused
}
