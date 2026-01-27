use anyhow::Result;
use slint::ComponentHandle;
use starship_sdk::media::{
    MediaActionType, MediaCommandType, MediaMetadata, PlaybackState, PlaybackStatus,
};
use starship_sdk::StarshipApp;

slint::include_modules!();

#[tokio::main]
async fn main() -> Result<()> {
    let app = StarshipApp::new("com.starship.apple-music").await?;
    let media = app.media_controller().await?;
    let theme = app.theme_controller();
    let colors = theme.current_colors().await?;

    let window = Music::new()?;
    window.set_bg_color(slint::Color::from_argb_encoded(colors.background));

    // Initial state
    window.set_track_title("SDK Demo".into());
    window.set_artist("Starship".into());

    // Wire up Play/Pause
    let media_ctrl = std::sync::Arc::new(media);
    let win_weak = window.as_weak();
    let playing = std::sync::Arc::new(std::sync::Mutex::new(false));

    // Clones for the command listener
    let cmd_media = media_ctrl.clone();
    let cmd_playing = playing.clone();
    let cmd_win_weak = win_weak.clone();

    window.on_play_pause(move || {
        let mut p = playing.lock().unwrap();
        *p = !*p;

        let state = if *p {
            PlaybackStatus::Playing
        } else {
            PlaybackStatus::Paused
        };
        if let Some(w) = win_weak.upgrade() {
            w.set_is_playing(*p);
        }

        let m = media_ctrl.clone();
        tokio::spawn(async move {
            let meta = MediaMetadata {
                title: "SDK Demo".to_string(),
                artist: "Starship".to_string(),
                ..Default::default()
            };
            let pb_state = PlaybackState {
                status: state,
                supported_actions: vec![
                    MediaActionType::PlayPause,
                    MediaActionType::Next,
                    MediaActionType::Previous,
                ],
                ..Default::default()
            };
            let _ = m.update_state(pb_state, meta).await;
        });
    });

    // Remote Command Listener
    tokio::spawn(async move {
        let mut stream = cmd_media.subscribe_commands();

        while let Ok(cmd) = stream.recv().await {
            if cmd.cmd == MediaCommandType::PlayPause {
                eprintln!("MUSIC: Received PlayPause command");
                let is_playing = {
                    let mut p = cmd_playing.lock().unwrap();
                    *p = !*p;
                    *p
                };
                eprintln!("MUSIC: New state is_playing={}", is_playing);

                let state = if is_playing {
                    PlaybackStatus::Playing
                } else {
                    PlaybackStatus::Paused
                };

                // Update UI
                let _ = slint::invoke_from_event_loop({
                    let w_weak = cmd_win_weak.clone();
                    move || {
                        if let Some(w) = w_weak.upgrade() {
                            w.set_is_playing(is_playing);
                        }
                    }
                });

                // Notify System
                let m = cmd_media.clone();
                tokio::spawn(async move {
                    let meta = MediaMetadata {
                        title: "SDK Demo".to_string(),
                        artist: "Starship".to_string(),
                        ..Default::default()
                    };
                    let pb_state = PlaybackState {
                        status: state,
                        supported_actions: vec![
                            MediaActionType::PlayPause,
                            MediaActionType::Next,
                            MediaActionType::Previous,
                        ],
                        ..Default::default()
                    };
                    eprintln!("MUSIC: Sending update_state to system: {:?}", state);
                    if let Err(e) = m.update_state(pb_state, meta).await {
                        eprintln!("MUSIC: Failed to update state: {}", e);
                    } else {
                        eprintln!("MUSIC: State update sent successfully");
                    }
                });
            }
        }
    });

    window.run()?;
    Ok(())
}
