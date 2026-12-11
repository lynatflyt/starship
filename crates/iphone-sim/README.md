# `iphone-sim` (iPhone Bench)

External host-side hardware/protocol simulator and native **Qt 6 Bench GUI** for Starship Infotainment phone connectivity, internet tethering, and GNSS.

Modeled after Starship's ProtoStar bench (`protostar-bench`), `iphone-sim` is **never deployed to target images** and instead simulates an iPhone + USB GNSS receiver over the exact real wire protocols consumed by `starship-phoned`:

| Subsystem | Simulated Endpoint | Real Wire Protocol |
|---|---|---|
| GNSS Receiver | `<dir>/gnss.tty` (Linux PTY symlink) | Checksummed NMEA 0183 `$GNGGA` + `$GNRMC` at 2 Hz |
| USB Companion (`usbmuxd`) | `<dir>/usbmuxd.sock` | `usbmuxd` v1 16-byte LE header + XML plist (`Listen`, `Attached`/`Detached`, `Connect` on port `49401`) + Starship Companion JSON tunnel |
| Bluetooth (`org.bluez`) | `<dir>/bluez.bus` (private unprivileged `dbus-daemon`) | `ObjectManager`, `Adapter1`, `Device1`, Apple ANCS (`7905f431-...`, 20-byte BLE ATT MTU chunking), BLE BAS (`0x2A19`), BLE CTS (`0x2A2B`), AVRCP `MediaPlayer1` |
| Internet / USB Tether (`NET`) | `<dir>/netns.pid` (local) & `qemu-mon.sock` (QEMU) | Real `pasta` / `slirp4netns` `tap0` default route in an unprivileged netns, or real QEMU HMP `set_link iphone_wan on\|off` |

*(Raw A2DP PCM audio streaming over PipeWire/WirePlumber is not simulated; test real A2DP audio output with a physical iPhone.)*

## Quick Start (Qt 6 iPhone Bench GUI)

`make local-infotainment` and `make local-both` automatically point `starship-phoned` at `./.iphone-sim` by default, so you can start **iPhone Bench****iPhone Bench** and Infotainment in **either order**:

```sh
# Terminal 1
make local-infotainment

# Terminal 2 — opens the Qt 6 iPhone Bench GUI and — opens the Qt 6 iPhone Bench GUI and auto-connects
make iphone-sim
```

Or launch Infotainment + **iPhone Bench**Infotainment + **iPhone Bench** together in one command:

```sh
make local-infotainment-iphone
```

To run headlessly without a window (e.g., over SSH or in scripts):

```sh
make iphone-sim-headless
```

To talk directly to your Linux host's real BlueZ / `usbmuxd` / `/dev/ttyACM0` instead of `.iphone-sim`, pass `STARSHIP_HOST_PHONE=1 make local-infotainment`.

## What the GUI Includes

- **Live Telemetry Cards** for Phone & Battery (`BAS 0x2A19`), Bluetooth Audio (`AVRCP MediaPlayer1`), ANCS Alerts (`7905F431`), and GNSS Receiver (`NMEA 0183`).
- **Interactive Simulator Controls**: plug/unplug iPhone, drag battery percentage & charging state, push ANCS alerts (including presets & a long BLE 20-byte ATT MTU fragmentation test), send Companion Map Handoffs to Starship Maps, toggle Face ID Auth Handoff (`Auto-Approve` / `Decline`), control AVRCP playback, and pause/stale/detach/jump GNSS coordinates.
- **Wire Protocol Inspector**: live filterable table (`ANCS`, `BLE`, `AVRCP`, `usbmuxd`, `NMEA`) with Freeze toggle and raw hex / NMEA / JSON payload viewer.
- **Active Notifications & Endpoints**: live ANCS notification queue (automatically updates when Starship dismisses notifications via ANCS Control Point) and exported socket/PTY paths.

## CLI Remote Control

While either the GUI (`make iphone-sim`) or headless server (`make iphone-sim-headless`) is running, you can also drive it from the terminal via `<dir>/control.sock`:
## Toggling Real Internet / USB Tether

Both local desktop and QEMU modes gate **real kernel routing and TCP/HTTPS packets** without touching your host machine's Wi-Fi/Ethernet and with zero mock code in `starship-phoned`:

1. **Local Desktop (`make local-infotainment` / `make local-both`)**:
   - Install `passt` (provides `pasta`, recommended) or `slirp4netns` (e.g., `sudo pacman -S passt`).
   - `scripts/start-starship.sh` automatically runs Starship inside an unprivileged user+network namespace (`unshare --user --map-current-user --keep-caps --net`) and writes its PID to `.iphone-sim/netns.pid`.
   - Toggling **Internet: ON / OFF** (or **Plug / Unplug**) in **iPhone Bench** starts/stops `pasta` (or `slirp4netns`), injecting or removing a real `tap0` interface + `0.0.0.0/0` default route inside Starship's namespace.
   - *(Set `STARSHIP_SIM_NETNS=0` to disable local netns isolation.)*

2. **QEMU Infotainment VM (`make infotainment` / `make both`)**:
   - `scripts/run-qemu.sh` attaches a dedicated WAN NIC (`id=iphone_wan`, MAC `52:54:00:42:00:22`) alongside the SSH management NIC (`net0`, `52:54:00:42:00:12`) and Cluster link (`board0`, `52:54:00:42:00:02`).
   - `starship-wan-net` inside the guest (provisioned by `make setup-dev-infotainment`) watches `iphone_wan` carrier state and runs DHCP on carrier-up / flushes routes & DNS on carrier-down while keeping SSH (`net0`) uninterrupted.
   - **iPhone Bench** automatically watches `.protostar/qemu/infotainment/qemu-mon.sock` (override via `--qemu-mon` or `$STARSHIP_QEMU_MON_SOCK`) and issues real `set_link iphone_wan on|off` commands.

## CLI Remote Control

While either the GUI (`make iphone-sim`) or headless server (`make iphone-sim-headless`) is running, you can also drive it from the terminal via `<dir>/control.sock`:

```sh
cargo run --locked -p iphone-sim -- status
cargo run --locked -p iphone-sim -- internet off
cargo run --locked -p iphone-sim -- internet on
cargo run --locked -p iphone-sim -- notify "Alex" "Heading out now!" --category message
cargo run --locked -p iphone-sim -- send-map 37.8199 -122.4783 "Golden Gate Bridge"
cargo run --locked -p iphone-sim -- battery 62 --charging false
cargo run --locked -p iphone-sim -- auth deny
cargo run --locked -p iphone-sim -- auth approve
cargo run --locked -p iphone-sim -- media next
cargo run --locked -p iphone-sim -- gps jump 37.8199 -122.4783
cargo run --locked -p iphone-sim -- gps stale
cargo run --locked -p iphone-sim -- gps live
cargo run --locked -p iphone-sim -- unplug
cargo run --locked -p iphone-sim -- plug
```
