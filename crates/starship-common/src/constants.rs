/// Status bar height in pixels (top zone)
pub const STATUS_BAR_HEIGHT: u32 = 48;

/// Controller strip height in pixels (bottom zone)
pub const CONTROLLER_HEIGHT: u32 = 80;

/// Main content height in pixels (center zone)
/// Calculated: SCREEN_HEIGHT - STATUS_BAR_HEIGHT - CONTROLLER_HEIGHT
pub const MAIN_HEIGHT: u32 = 672;

/// Media slot width when expanded (pixels)
pub const MEDIA_SLOT_WIDTH: u32 = 300;

/// Target refresh rate (Hz)
pub const REFRESH_RATE: u32 = 60;

/// Frame time in milliseconds (for 60fps)
pub const FRAME_TIME_MS: u64 = 16;

/// D-Bus well-known name for vehicle service
pub const DBUS_VEHICLE_NAME: &str = "com.starship.Vehicle1";

/// D-Bus well-known name for audio service
pub const DBUS_AUDIO_NAME: &str = "com.starship.Audio1";

/// D-Bus well-known name for system service
pub const DBUS_SYSTEM_NAME: &str = "com.starship.System1";

/// D-Bus object path for vehicle service
pub const DBUS_VEHICLE_PATH: &str = "/com/starship/Vehicle1";

/// D-Bus object path for audio service
pub const DBUS_AUDIO_PATH: &str = "/com/starship/Audio1";

/// D-Bus object path for system service
pub const DBUS_SYSTEM_PATH: &str = "/com/starship/System1";
