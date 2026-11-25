use std::path::{Path, PathBuf};

/// A dedicated Wayland listener identifies the applet's zone across restarts.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum AppletRole {
    StatusBar,
    QuickSettings,
    MainContent,
}

impl AppletRole {
    pub const ALL: [Self; 3] = [Self::StatusBar, Self::QuickSettings, Self::MainContent];

    pub fn name(self) -> &'static str {
        match self {
            Self::StatusBar => "status",
            Self::QuickSettings => "settings",
            Self::MainContent => "main",
        }
    }

    pub fn presented(self, runtime: &Path) -> PathBuf {
        runtime.join(format!("presented-{}", self.name()))
    }

    pub fn failure(self, runtime: &Path) -> PathBuf {
        runtime.join(format!("failed-{}", self.name()))
    }
}

pub const READY_FILE: &str = "ready";
