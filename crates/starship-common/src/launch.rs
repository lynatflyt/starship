use std::path::{Path, PathBuf};

/// A dedicated Wayland listener (or authenticated compositor slot) identifies an applet's zone.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum AppletRole {
    StatusBar,
    QuickSettings,
    MainContent,
    /// Ephemeral, zero-trust 3rd-party widget rendered under trusted cluster UI.
    ClusterWidget,
}

impl AppletRole {
    /// Required static system applet roles bound as Wayland listening sockets at boot.
    pub const ALL: [Self; 3] = [Self::StatusBar, Self::QuickSettings, Self::MainContent];

    /// All compositor layout roles including ephemeral widgets.
    pub const ALL_ZONES: [Self; 4] = [
        Self::StatusBar,
        Self::QuickSettings,
        Self::MainContent,
        Self::ClusterWidget,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::StatusBar => "status",
            Self::QuickSettings => "settings",
            Self::MainContent => "main",
            Self::ClusterWidget => "widget",
        }
    }

    pub fn is_widget(self) -> bool {
        matches!(self, Self::ClusterWidget)
    }

    pub fn presented(self, runtime: &Path) -> PathBuf {
        runtime.join(format!("presented-{}", self.name()))
    }

    pub fn failure(self, runtime: &Path) -> PathBuf {
        runtime.join(format!("failed-{}", self.name()))
    }
}

pub const READY_FILE: &str = "ready";
pub const WIDGET_CTL_SOCKET: &str = "widget-ctl.sock";
