# Starship - Custom Automotive Linux Dashboard

A modular, multi-process In-Vehicle Infotainment (IVI) system built in Rust for a personal truck.

## Features

- **Process Isolation**: Each app runs as a separate process - crashes don't cascade
- **Nested Development**: Runs as a window inside your existing desktop for easy development
- **Wayland Native**: Custom Smithay-based compositor with zone-based window management
- **Declarative UI**: Slint framework for reactive, touch-friendly interfaces
- **D-Bus IPC**: Standard Linux IPC for communication between components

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
- [x] Input event routing (mouse/keyboard)
- [x] Zone layout system (status bar + main area)
- [x] Slint-based shell UI with gauges
- [x] Mock vehicle data daemon with D-Bus
- [x] Animated vehicle telemetry simulation

### Planned
- [ ] D-Bus integration between shell and daemon
- [ ] Music player app
- [ ] Vehicle diagnostics view
- [ ] DRM backend for direct hardware rendering
- [ ] Touch gesture support
- [ ] 3D truck visualization (WGPU)

## Architecture

```
┌─────────────────────────────────────────────────────────┐
│                    Compositor (Host)                     │
│  ┌─────────────────────────────────────────────────────┐│
│  │              Status Bar Zone (48px)                 ││
│  ├─────────────────────────────────────────────────────┤│
│  │                                                     ││
│  │                  Main Zone                          ││
│  │              (1280x752 pixels)                      ││
│  │                                                     ││
│  └─────────────────────────────────────────────────────┘│
└─────────────────────────────────────────────────────────┘
         │                    │                    │
    ┌────┴────┐          ┌────┴────┐          ┌────┴────┐
    │  Shell  │          │  Music  │          │ Vehicle │
    │  (Slint)│          │  (Slint)│          │ (Slint) │
    └─────────┘          └─────────┘          └─────────┘
         │                    │                    │
         └────────────────────┼────────────────────┘
                              │ D-Bus
    ┌─────────────────────────┼─────────────────────────┐
    │                         │                         │
┌───┴───┐              ┌──────┴──────┐            ┌─────┴─────┐
│audiod │              │  vehicled   │            │  systemd  │
│       │              │ (mock/OBD)  │            │           │
└───────┘              └─────────────┘            └───────────┘
```

## Project Structure

```
starship/
├── Cargo.toml                      # Workspace configuration
├── rust-toolchain.toml             # Rust version pinning
├── README.md
│
└── crates/
    ├── starship-common/            # Shared types and constants
    │   └── src/
    │       ├── lib.rs
    │       ├── types.rs            # VehicleData, MediaInfo, etc.
    │       ├── errors.rs           # Error types
    │       └── constants.rs        # Screen dimensions, D-Bus names
    │
    ├── starship-protocol/          # D-Bus interface definitions
    │   └── src/
    │       ├── lib.rs
    │       └── vehicle.rs          # Vehicle service proxy
    │
    ├── starship-compositor/        # Wayland compositor
    │   └── src/
    │       ├── main.rs             # Entry point
    │       ├── state.rs            # Compositor state & handlers
    │       └── backends/
    │           └── winit.rs        # Nested compositor backend
    │
    ├── starship-shell/             # Dashboard UI (Slint)
    │   ├── build.rs                # Slint compilation
    │   └── src/
    │       ├── main.rs             # Shell entry point
    │       └── ui/
    │           └── main_window.slint  # Dashboard layout
    │
        ├── starship-vehicled/          # Vehicle data daemon
        │   └── src/
        │       └── main.rs             # Mock data generator + D-Bus
        │
        └── starship-systemd/           # System state and configuration daemon
            └── src/
                ├── main.rs             # Entry point
                ├── service.rs          # D-Bus interface implementation
                ├── storage.rs          # Persistent JSON storage
                └── secrets.rs          # Keyring secret management
    ```
    
    ## Quick Start
    
    ### Prerequisites
    
    - Rust (stable, 1.75+)
    - Linux with Wayland support
    - Development libraries: `libwayland-dev`, `libxkbcommon-dev`
    - **For Secrets:** `libdbus-1-dev` (for Secret Service API)
    
    ### Building
    
    ```bash
    # Build all crates
    cargo build
    
    # Build specific crates
    cargo build -p starship-compositor
    cargo build -p starship-shell
    cargo build -p starship-vehicled
    cargo build -p starship-systemd
    ```

### Running

#### Option 1: Run Shell Standalone (Easiest)
```bash
# Just run the shell UI - it has built-in mock data
cargo run -p starship-shell
```

#### Option 2: Run with Compositor
```bash
# Terminal 1: Start the compositor
cargo run -p starship-compositor

# Terminal 2: Run the shell inside the compositor
WAYLAND_DISPLAY=wayland-2 cargo run -p starship-shell
```

#### Option 3: Full Stack with D-Bus
```bash
# Terminal 1: Start the compositor
cargo run -p starship-compositor

# Terminal 2: Start the vehicle data daemon
cargo run -p starship-vehicled

# Terminal 3: Run the shell
WAYLAND_DISPLAY=wayland-2 cargo run -p starship-shell
```

### Testing D-Bus Service

```bash
# Start the vehicle daemon
cargo run -p starship-vehicled

# In another terminal, query the service:
busctl --user introspect com.starship.Vehicle1 /com/starship/Vehicle1

# Get a specific property:
busctl --user get-property com.starship.Vehicle1 /com/starship/Vehicle1 com.starship.Vehicle1 Speed
```

## Configuration

Target display: **1280x800** (16:10 aspect ratio)

| Constant | Value | Description |
|----------|-------|-------------|
| `SCREEN_WIDTH` | 1280 | Display width in pixels |
| `SCREEN_HEIGHT` | 800 | Display height in pixels |
| `STATUS_BAR_HEIGHT` | 48 | Top status bar height |
| `REFRESH_RATE` | 60 | Target FPS |

## Technology Stack

| Component | Technology | Purpose |
|-----------|------------|---------|
| Language | **Rust** | Memory safety, performance |
| Compositor | **Smithay 0.7** | Wayland compositor library |
| UI Framework | **Slint 1.9** | Declarative, reactive UI |
| IPC | **D-Bus (zbus 5)** | Inter-process communication |
| Event Loop | **calloop** | Async event handling |

## Shell UI Components

The dashboard includes:

- **CircularGauge**: Round gauge for speed and RPM
- **BarGauge**: Horizontal bar for fuel level
- **StatusIndicator**: Compact status display for temp/battery
- **Theme**: Dark automotive color scheme

```slint
// Example: Custom gauge component
component CircularGauge inherits Rectangle {
    in property <float> value;
    in property <float> max-value: 100;
    in property <color> gauge-color;
    // ...
}
```

## Development

### Debug Logging

```bash
# Enable debug output
RUST_LOG=starship=debug cargo run -p starship-compositor

# Wayland protocol tracing
WAYLAND_DEBUG=1 WAYLAND_DISPLAY=wayland-2 cargo run -p starship-shell

# D-Bus monitoring
dbus-monitor --session "interface='com.starship.Vehicle1'"
```

### Running Tests

```bash
cargo test --workspace
```

### Live UI Development

Slint supports live preview - edit `.slint` files and see changes instantly:
```bash
# Install Slint VS Code extension for live preview
# Or use the Slint viewer:
cargo install slint-viewer
slint-viewer crates/starship-shell/src/ui/main_window.slint
```

## License

MIT OR Apache-2.0
