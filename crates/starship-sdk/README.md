# Starship SDK

The official Rust SDK for building applets for the Starship IVI (In-Vehicle Infotainment) system.

This library abstracts the underlying D-Bus IPC, providing a clean, type-safe API for interacting with the system daemon, managing media playback, and accessing vehicle data.

## Installation

Add the SDK to your `Cargo.toml`. If you are developing within the Starship workspace:

```toml
[dependencies]
starship-sdk = { path = "../starship-sdk" }
tokio = { version = "1", features = ["full"] }
anyhow = "1.0"
```

## Core Concepts

*   **Applet**: A standalone process (GUI or background) that connects to the Starship system.
*   **System Daemon**: The central authority that manages state, permissions, and audio focus.
*   **App ID**: A unique string identifier for your app (e.g., `com.starship.music`).

## Quick Start

### 1. Initialize the App

The entry point for any interaction is `StarshipApp`. This establishes the connection to the system bus.

```rust
use starship_sdk::StarshipApp;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Connect to the system
    let app = StarshipApp::new("com.my.applet").await?;
    
    println!("Connected to Starship System!");
    
    // ... your app logic ...
    
    Ok(())
}
```

### 2. Media Integration

If your app plays audio (music, radio, books), use the `MediaController` to register with the system. This allows the Status Bar and Quick Settings to display your track info and control playback.

#### Register and Update State

```rust
use starship_protocol::media::{MediaMetadata, PlaybackState, PlaybackStatus, MediaActionType};

// Get the controller
let media = app.media_controller().await?;

// Define metadata
let meta = MediaMetadata {
    title: "Bohemian Rhapsody".to_string(),
    artist: "Queen".to_string(),
    album: "A Night at the Opera".to_string(),
    art_url: "file:///tmp/cover.jpg".to_string(),
};

// Define state
let state = PlaybackState {
    status: PlaybackStatus::Playing,
    position_ms: 45000, // 45 seconds in
    duration_ms: 354000,
    playback_rate: 1.0,
    supported_actions: vec![
        MediaActionType::PlayPause,
        MediaActionType::Next,
        MediaActionType::Previous
    ],
};

// Push to system
media.update_state(state, meta).await?;
```

#### Handle Remote Commands

The system (e.g., steering wheel buttons, status bar) sends commands back to your app.

```rust
use starship_protocol::media::MediaCommandType;

let mut rx = media.subscribe_commands();

tokio::spawn(async move {
    while let Ok(command) = rx.recv().await {
        match command.cmd {
            MediaCommandType::PlayPause => {
                println!("Toggle playback!");
                // Toggle your internal player...
                // Then call media.update_state(...)
            }
            MediaCommandType::Next => {
                println!("Skip track!");
            }
            MediaCommandType::Seek => {
                println!("Seek to {} ms", command.seek_position_ms);
            }
            _ => {}
        }
    }
});
```

## Configuration (Coming Soon)

The SDK will support typed access to the persistent configuration store managed by `starship-systemd`.

```rust
// Future API Preview
// let config = app.config();
// let theme: String = config.get("theme").await?;
```

## Examples

See `crates/starship-apptemplate` for a complete, runnable example using the Slint UI framework.
