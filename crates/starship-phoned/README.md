# `starship-phoned`

Infotainment-only connectivity daemon owning iPhone Bluetooth info/media, wired USB companion handoffs, network/tether status, and NMEA 0183 GNSS location feeds.

`starship-phoned` contains **zero mock code** and speaks only real wire protocols. For local host development without a physical iPhone or GNSS dongle, run the external simulator [`iphone-sim`](../iphone-sim/README.md) (just like `protostar-bench` / `protostar-sim.py` for `starship-vehicled`).

See [docs/CONNECTIVITY.md](../../docs/CONNECTIVITY.md) for the full architecture and roadmap.

## Real Protocols Implemented

- **GNSS (`src/gnss.rs`)** — Opens `STARSHIP_GNSS_DEVICE` (default `/dev/ttyACM0`) in raw mode, parses real checksummed NMEA 0183 `$GPGGA`/`$GNGGA` and `$GPRMC`/`$GNRMC` sentences, auto-reopens on detach, and marks fixes stale after 3s without valid sentences.
- **USB Companion (`src/usbmux.rs`)** — Connects to `USBMUXD_SOCKET_ADDRESS` (default `/var/run/usbmuxd`), speaks the real `usbmuxd` v1 binary + XML plist protocol (`Listen` + `Connect(DeviceID, htons(49401))`), and tunnels the length-prefixed JSON Starship Companion protocol (`Hello`/`Welcome`, first-party `NavigationHandoff`, app-scoped `AuthHandoffRequest`/`AuthHandoffResponse`, `BatteryUpdate`).
- **Bluetooth (`src/bluez.rs`)** — Pure-Rust `zbus` client talking to `org.bluez` on the system bus (or `STARSHIP_BLUEZ_BUS` for isolated dev testing). Implements real Apple ANCS (`7905f431-...`: Data Source TLV reassembly across 20-byte BLE ATT MTU chunks + Control Point `GetNotificationAttributes` & `PerformNotificationAction`), BLE BAS (`0x2A19`), BLE CTS (`0x2A2B`), and AVRCP `MediaPlayer1` (`Play`/`Pause`/`Next`/`Previous`, track metadata, position).
- **Network (`src/netlink.rs`)** — Inspects `/sys/class/net` for active USB tethering interfaces (`ipheth`, `cdc_ether`, `cdc_ncm`, `rndis_host`, or configured tether iface/MAC) with live carrier checks and `/proc/net/route` for default-route WAN connectivity.

## Environment Variables

- `STARSHIP_PHONE_LOCAL_SOCKET` (default: `$XDG_RUNTIME_DIR/phone.sock`) — `starship_protocol::phone_ipc` Unix socket.
- `STARSHIP_LOCATION_LOCAL_SOCKET` (default: `$XDG_RUNTIME_DIR/location.sock`) — `starship_protocol::location_ipc` Unix socket.
- `STARSHIP_PHONE_LOCAL_GROUP_ONLY=1` — binds sockets with mode `0660` (isolated target profiles) instead of `0666` (local dev).
- `STARSHIP_MAPS_APP_ID` (default: `org.starship.maps`) — designated first-party Maps app receiving companion navigation handoffs.
- `STARSHIP_GNSS_DEVICE` (default: `/dev/ttyACM0`) — NMEA 0183 serial or PTY device.
- `USBMUXD_SOCKET_ADDRESS` (default: `/var/run/usbmuxd`) — `usbmuxd` Unix socket path (accepts optional `UNIX:` prefix).
- `STARSHIP_BLUEZ_BUS` (optional) — D-Bus address overriding the system bus for `org.bluez`.
- `STARSHIP_TETHER_IFACE` (optional) — network interface name for USB tether detection.
- `STARSHIP_TETHER_MAC` (optional) — MAC address for USB tether detection.
