use anyhow::Result;
use slint::ComponentHandle;
use starship_protocol::media::{
    MediaActionType, MediaCommandType, MediaMetadata, PlaybackState, PlaybackStatus,
};
use starship_sdk::StarshipApp;
use std::sync::{Arc, Mutex};
use tracing::{info, warn};
use tracing_subscriber::{fmt, prelude::*, EnvFilter};
use zbus::proxy;

slint::include_modules!();

/// D-Bus proxy for the Starship System1 service
#[proxy(
    interface = "com.starship.System1",
    default_service = "com.starship.System1",
    default_path = "/com/starship/System1"
)]
trait System1 {
    /// Get the current system theme
    #[zbus(property)]
    fn theme(&self) -> zbus::Result<String>;
}

/// Theme colors for light and dark modes
struct ThemeColors {
    background: u32,
    text: u32,
}

impl ThemeColors {
    fn dark() -> Self {
        Self {
            background: 0xFF1e1e1e, // Dark gray
            text: 0xFFffffff,       // White
        }
    }

    fn light() -> Self {
        Self {
            background: 0xFFf5f5f5, // Light gray
            text: 0xFF1e1e1e,       // Dark gray
        }
    }

    fn from_theme_name(name: &str) -> Self {
        match name {
            "light" => Self::light(),
            "dark" | _ => Self::dark(), // Default to dark
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::registry()
        .with(fmt::layer())
        .with(EnvFilter::from_default_env().add_directive("starship=debug".parse()?))
        .init();

    info!("Starting AppTemplate");

    // Initialize SDK
    let app = match StarshipApp::new("com.starship.apptemplate").await {
        Ok(app) => app,
        Err(e) => {
            warn!("Failed to connect to Starship System: {}", e);
            warn!("Ensure 'starship-systemd' is running (use ./scripts/start-starship.sh dev)");
            return Err(e);
        }
    };
    let media = Arc::new(app.media_controller().await?);

    // Create UI
    let window = AppTemplate::new()?;
    let _window_handle = window.as_weak();

    // --- Theme Logic (Raw ZBus for now) ---
    // In the future, SDK will handle config/theme
    let conn = zbus::Connection::session().await?;
    let sys_proxy = System1Proxy::new(&conn).await?;
    let theme_name = sys_proxy
        .theme()
        .await
        .unwrap_or_else(|_| "dark".to_string());
    let colors = ThemeColors::from_theme_name(&theme_name);

    window.set_bg_color(slint::Color::from_argb_encoded(colors.background));
    window.set_text_color(slint::Color::from_argb_encoded(colors.text));

    // --- Media Logic ---
    let playback_state = Arc::new(Mutex::new(false)); // Is playing?

    // Handle UI "Play/Pause" click
    let media_clone = media.clone();
    let state_clone = playback_state.clone();
    let window_weak = window.as_weak();

    window.on_toggle_play(move || {
        let mut playing = state_clone.lock().unwrap();
        *playing = !*playing;

        let status = if *playing {
            PlaybackStatus::Playing
        } else {
            PlaybackStatus::Paused
        };
        let title = if *playing { "SDK Demo Song" } else { "Paused" };

        // Update UI immediately
        if let Some(win) = window_weak.upgrade() {
            win.set_is_playing(*playing);
            win.set_media_title(title.into());
        }

        // Update System
        let media_ctrl = media_clone.clone();
        tokio::spawn(async move {
            let meta = MediaMetadata {
                title: "SDK Demo Song".to_string(),
                artist: "Starship SDK".to_string(),
                ..Default::default()
            };

            let state = PlaybackState {
                status,
                supported_actions: vec![MediaActionType::PlayPause],
                ..Default::default()
            };

            if let Err(e) = media_ctrl.update_state(state, meta).await {
                warn!("Failed to update media state: {}", e);
            }
        });
    });

    // Handle System Commands (e.g. from QuickSettings)
    let mut command_rx = media.subscribe_commands();
    let window_weak_cmd = window.as_weak();
    let _state_clone_cmd = playback_state.clone();

    tokio::spawn(async move {
        while let Ok(cmd) = command_rx.recv().await {
            info!("Received command: {:?}", cmd);

            // For simplicity, just toggle for Play/Pause/PlayPause
            match cmd.cmd {
                MediaCommandType::Play | MediaCommandType::Pause | MediaCommandType::PlayPause => {
                    if let Some(win) = window_weak_cmd.upgrade() {
                        win.invoke_toggle_play();
                    }
                }
                _ => {}
            }
        }
    });

    // Run Slint on the main thread (blocking)
    // Note: Since we are in a tokio::main, we need to be careful.
    // Slint's winit backend likes to be on the main thread.
    // However, tokio::main wraps the real main.
    // For this simple example, we'll run slint::run_event_loop()
    // but typically we might need a separate thread for logic if the UI loop blocks.
    // Luckily, Slint is event-driven.

    window.run()?;
    Ok(())
}
