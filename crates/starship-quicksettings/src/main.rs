use anyhow::Result;
use futures_util::StreamExt;
use slint::ComponentHandle;
use starship_protocol::media::{MediaCommand, MediaCommandType};
use starship_sdk::StarshipApp;
use tracing::{info, warn};
use tracing_subscriber::{fmt, prelude::*, EnvFilter};

slint::include_modules!();

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::registry()
        .with(fmt::layer())
        .with(EnvFilter::from_default_env().add_directive("starship=debug".parse()?))
        .init();

    info!("Starting QuickSettings");

    // Initialize SDK
    let app = StarshipApp::new("com.starship.quicksettings").await?;
    let proxy = app.system_proxy();

    // Create UI
    let window = QuickSettings::new()?;
    let _window_handle = window.as_weak();

    // --- Theme Logic ---
    // For now, raw call via proxy since SDK config isn't ready
    let theme_name = proxy.theme().await.unwrap_or_else(|_| "dark".to_string());
    let (bg, text) = if theme_name == "light" {
        (0xFFf5f5f5, 0xFF1e1e1e)
    } else {
        (0xFF1e1e1e, 0xFFffffff)
    };

    window.set_bg_color(slint::Color::from_argb_encoded(bg));
    window.set_text_color(slint::Color::from_argb_encoded(text));

    // --- Media Controls ---

    // 1. Listen for updates
    let mut media_stream = proxy.receive_active_media_changed().await?;
    let win_weak = window.as_weak();

    tokio::spawn(async move {
        while let Some(signal) = media_stream.next().await {
            if let Ok(args) = signal.args() {
                let meta = args.meta;

                let state = args.state;

                let is_playing = state.status == starship_protocol::media::PlaybackStatus::Playing;

                info!(
                    "QS: Received Media Update: status={:?}, is_playing={}",
                    state.status, is_playing
                );

                let _ = slint::invoke_from_event_loop({
                    let w_weak = win_weak.clone();
                    move || {
                        if let Some(win) = w_weak.upgrade() {
                            win.set_media_title(meta.title.into());
                            win.set_media_artist(meta.artist.into());
                            win.set_is_playing(is_playing);
                        }
                    }
                });
            }
        }
    });

    // 2. Handle buttons
    let proxy_clone = proxy.clone();
    window.on_play_pause(move || {
        let p = proxy_clone.clone();
        tokio::spawn(async move {
            let cmd = MediaCommand {
                cmd: MediaCommandType::PlayPause,
                seek_position_ms: 0,
            };
            if let Err(e) = p.send_media_command(cmd).await {
                warn!("Failed to send PlayPause: {}", e);
            }
        });
    });

    let proxy_clone = proxy.clone();
    window.on_next(move || {
        let p = proxy_clone.clone();
        tokio::spawn(async move {
            let cmd = MediaCommand {
                cmd: MediaCommandType::Next,
                seek_position_ms: 0,
            };
            let _ = p.send_media_command(cmd).await;
        });
    });

    let proxy_clone = proxy.clone();
    window.on_previous(move || {
        let p = proxy_clone.clone();
        tokio::spawn(async move {
            let cmd = MediaCommand {
                cmd: MediaCommandType::Previous,
                seek_position_ms: 0,
            };
            let _ = p.send_media_command(cmd).await;
        });
    });

    window.run()?;
    Ok(())
}
