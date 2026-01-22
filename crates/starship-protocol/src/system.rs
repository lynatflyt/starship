use crate::media::{MediaCommand as MediaCmd, MediaMetadata, PlaybackState};
use starship_common::{DBUS_SYSTEM_NAME, DBUS_SYSTEM_PATH};
use zbus::proxy;
use zbus::zvariant::OwnedValue;

/// D-Bus proxy for the System service (client-side)
#[proxy(
    interface = "com.starship.System1",
    default_service = "com.starship.System1",
    default_path = "/com/starship/System1"
)]
pub trait System {
    /// Store a configuration value for a specific app
    fn set_config(&self, app_id: &str, key: &str, value: OwnedValue) -> zbus::Result<()>;

    /// Retrieve a configuration value for a specific app
    fn get_config(&self, app_id: &str, key: &str) -> zbus::Result<OwnedValue>;

    /// Store a secure secret for a specific app
    ///
    /// Note: In a real implementation, we would verify the caller's identity.
    fn set_secret(&self, app_id: &str, key: &str, value: &str) -> zbus::Result<()>;

    /// Retrieve a secure secret for a specific app
    fn get_secret(&self, app_id: &str, key: &str) -> zbus::Result<String>;

    // Media API

    /// Register the calling app as a media player
    fn register_media_player(&self, app_id: &str) -> zbus::Result<()>;

    /// Update media state for the app
    fn update_media_state(
        &self,
        app_id: &str,
        state: PlaybackState,
        meta: MediaMetadata,
    ) -> zbus::Result<()>;

    /// Send a command to the active media player
    fn send_media_command(&self, command: MediaCmd) -> zbus::Result<()>;

    /// Signal: Active media player or state changed (broadcast to UI)
    #[zbus(signal)]
    fn active_media_changed(
        &self,
        app_id: &str,
        state: PlaybackState,
        meta: MediaMetadata,
    ) -> zbus::Result<()>;

    /// Signal: Command sent from System/UI to a specific App
    #[zbus(signal)]
    fn media_command(&self, target_app_id: &str, command: MediaCmd) -> zbus::Result<()>;

    // Global System Properties
    /// Current system theme ("dark", "light", "auto")
    #[zbus(property)]
    fn theme(&self) -> zbus::Result<String>;

    /// Set system theme
    #[zbus(property)]
    fn set_theme(&self, theme: &str) -> zbus::Result<()>;

    /// Distance unit ("metric", "imperial")
    #[zbus(property)]
    fn distance_unit(&self) -> zbus::Result<String>;

    /// Set distance unit
    #[zbus(property)]
    fn set_distance_unit(&self, unit: &str) -> zbus::Result<()>;

    /// Temperature unit ("celsius", "fahrenheit")
    #[zbus(property)]
    fn temperature_unit(&self) -> zbus::Result<String>;

    /// Set temperature unit
    #[zbus(property)]
    fn set_temperature_unit(&self, unit: &str) -> zbus::Result<()>;
}

/// Helper to get D-Bus service name
pub fn system_service_name() -> &'static str {
    DBUS_SYSTEM_NAME
}

/// Helper to get D-Bus object path
pub fn system_object_path() -> &'static str {
    DBUS_SYSTEM_PATH
}
