# Starship System Daemon (`starship-systemd`)

The **Starship System Daemon** is the central nervous system of the Starship cluster. It acts as the "Source of Truth" for system-wide state, configuration, and secure storage.

## Responsibilities

1.  **Centralized Configuration:** Stores and retrieves application-specific settings (e.g., media player volume, map preferences).
2.  **Global State:** Manages system-wide properties like Theme (Dark/Light), Units (Metric/Imperial), and Language.
3.  **Secret Management:** Securely stores API keys and credentials using the system keyring (Secret Service API on Linux).
4.  **Persistence:** Ensures state is saved to disk and restored across reboots.

## Architecture

*   **Communication:** Exposes a D-Bus interface `com.starship.System1` defined in `starship-protocol`.
*   **Storage:**
    *   **Config:** JSON files stored in `$XDG_DATA_HOME/starship/storage/<app_id>/`.
    *   **Secrets:** System Keyring (via `oo7` or `keyring` crates).
*   **Debug Mode:** If `STARSHIP_DEV_ROOT` is set, all storage is redirected to that directory to prevent polluting the host system during development.

## Usage

### Running

```bash
# Normal run
cargo run -p starship-systemd

# Debug run (sandboxed storage)
STARSHIP_DEV_ROOT=./debug-data cargo run -p starship-systemd
```

### DBus Interface

Service: `com.starship.System1`
Path: `/com/starship/System1`

#### Methods
*   `SetConfig(app_id: s, key: s, value: v)`
*   `GetConfig(app_id: s, key: s) -> v`
*   `SetSecret(app_id: s, key: s, value: s)`
*   `GetSecret(app_id: s, key: s) -> s`

#### Properties
*   `Theme` (read/write)
*   `DistanceUnit` (read/write)
*   `TemperatureUnit` (read/write)
