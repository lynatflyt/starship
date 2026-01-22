# Starship - Custom Automotive Linux Dashboard

A modular, multi-process In-Vehicle Infotainment (IVI) system built in Rust for a personal truck.

## Features

- **Process Isolation**: Each app runs as a separate process - crashes don't cascade
- **Nested Development**: Runs as a window inside your existing desktop for easy development
- **Wayland Native**: Custom Smithay-based compositor with zone-based window management
- **Declarative UI**: Slint framework for reactive, touch-friendly interfaces
- **Centralized State**: `starship-systemd` manages global state (permissions, active media, focus)
- **SDK**: `starship-sdk` simplifies applet development without raw D-Bus handling

## Screenshots

The shell displays a dashboard with:
- Speed gauge (km/h)
- RPM gauge
- Fuel level bar
- Coolant temperature
- Battery voltage
- Current time

## Project Status

### Completed (Phase 1 & 2)
- [x] Cargo workspace structure
- [x] Smithay 0.7 compositor with winit backend
- [x] Wayland socket creation and client handling
- [x] Basic window management (xdg-shell)
- [x] Zone layout system (status bar + main area)
- [x] Slint-based shell UI with gauges
- [x] Mock vehicle data daemon with D-Bus
- [x] **New:** System Daemon (`starship-systemd`) for global state
- [x] **New:** Applet SDK (`starship-sdk`)
- [x] **New:** Media API & Playback Control

### Planned
- [ ] Music player app (Spotify/Local)
- [ ] Vehicle diagnostics view
- [ ] DRM backend for direct hardware rendering
- [ ] Touch gesture support
- [ ] 3D truck visualization (WGPU)

## Architecture

The system follows a "Kiosk" model where the System Daemon is the source of truth.

```
┌─────────────────────────────────────────────────────────┐
│                    Compositor (Host)                     │
│  ┌─────────────────────────────────────────────────────┐│
│  │              Status Bar Zone (48px)                 ││
│  ├─────────────────────────────────────────────────────┤│
│  │                                                     ││
│  │                  Main Zone                          ││
│  │              (Active Applet)                        ││
│  │                                                     ││
│  └─────────────────────────────────────────────────────┘│
└─────────────────────────────────────────────────────────┘
         │                    │                    │
    ┌────┴────┐          ┌────┴────┐          ┌────┴────┐
    │  Shell  │          │  Media  │          │ Vehicle │
    │ Applet  │          │ Applet  │          │ Applet  │
    └────┬────┘          └────┬────┘          └────┬────┘
         │ Uses SDK           │ Uses SDK           │ Uses SDK
         └────────────────────┼────────────────────┘
                              │ D-Bus (Session Bus)
    ┌─────────────────────────▼─────────────────────────┐
    │                                                   │
    │                 starship-systemd                  │
    │          (State, Config, Media Registry)          │
    │                                                   │
    └───────────────────────────────────────────────────┘
```

## Project Structure

```
starship/
├── Cargo.toml                      # Workspace configuration
├── scripts/
│   └── start-starship.sh           # Launch helper script
└── crates/
    ├── starship-sdk/               # Applet SDK (High-level API)
    ├── starship-protocol/          # D-Bus interface definitions & Types
    ├── starship-common/            # Shared constants & error types
    │
    ├── starship-compositor/        # Wayland compositor
    ├── starship-systemd/           # System state daemon (The Brain)
    ├── starship-vehicled/          # Vehicle data daemon (Mock/OBD)
    │
    ├── starship-shell/             # Dashboard UI
    ├── starship-statusbar/         # Top status bar
    ├── starship-quicksettings/     # Bottom/Overlay controls
    └── starship-apptemplate/       # Example SDK applet
```

## Quick Start

### Prerequisites

- Rust (stable, 1.75+)
- Linux with Wayland support (running inside GNOME/KDE/Sway/Hyprland works)
- Development libraries: `libwayland-dev`, `libxkbcommon-dev`
- `libdbus-1-dev` (for Secret Service API)

### Running

We provide a helper script to manage the multi-process environment.

#### 1. Full Environment
Starts the Compositor, System Daemon, Vehicle Mock, and all default UI shells.

```bash
./scripts/start-starship.sh full
```

#### 2. Development Mode
Starts only the background daemons (System, Vehicle). Useful if you want to run a specific applet (like `starship-apptemplate`) manually to debug it.

```bash
# Terminal 1: Start daemons
./scripts/start-starship.sh dev

# Terminal 2: Run an applet
cargo run -p starship-apptemplate
```

#### 3. Run Example App
Running the full environment? You can launch the template app to test the SDK:

```bash
./scripts/start-starship.sh app
```

## Developing Applets

Create a new crate and add `starship-sdk` to your dependencies.

```rust
// Cargo.toml
[dependencies]
starship-sdk = { path = "../../crates/starship-sdk" }
tokio = { version = "1", features = ["full"] }
```

```rust
// main.rs
use starship_sdk::StarshipApp;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let app = StarshipApp::new("com.my.applet").await?;
    
    // Media Control
    let media = app.media_controller().await?;
    
    // Update state
    media.update_state(PlaybackState::Playing, meta).await?;
    
    // ... UI loop ...
}
```

## Configuration

Target display: **1280x800** (16:10 aspect ratio)

| Constant | Value | Description |
|----------|-------|-------------|
| `SCREEN_WIDTH` | 1280 | Display width in pixels |
| `SCREEN_HEIGHT` | 800 | Display height in pixels |

## License

MIT OR Apache-2.0
