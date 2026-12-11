# Starship Connectivity, iPhone Integration & Location Architecture

Starship keeps all phone connectivity, internet uplinks, Bluetooth stacks, companion handoffs, and GNSS/location feeds **strictly isolated to the Infotainment profile** (`10.42.0.2`). The **Cluster** (`10.42.0.1`) remains completely air-gapped from RF, Bluetooth, USB tethering, and WAN traffic, receiving only policy-filtered widgets and vehicle state over the private point-to-point board link.

---

## 1. Design Principles

1. **Infotainment-only boundary:** `starship-phoned` is provisioned and started exclusively on the `infotainment` machine profile (never on `cluster`).
2. **Wired-first iOS architecture (Android later):**
   - **USB (`ipheth` + `usbmuxd`):** Plugging the iPhone into the Infotainment USB port provides reliable internet tethering (`ipheth` kernel driver + DHCP) and a deterministic, zero-drop `usbmuxd` local TCP tunnel (port `49401`) to Starship's first-party Swift iOS Companion App.
   - **Bluetooth (`BlueZ` + `PipeWire` / `WirePlumber`):** Handles Apple ANCS notifications (BLE GATT `7905F431-...`), BLE Battery Service (`0x180F` / `0x2A19`), BLE Current Time Service (`0x1805` / `0x2A2B`), and A2DP audio sink + AVRCP media playback controls (`MediaPlayer1`).
3. **Zero in-daemon mocks (ProtoStar model):**
   - Just like `starship-vehicled` speaks only real ProtoStar wire frames while `protostar-sim.py` / `protostar-bench` simulate the external hardware, **`starship-phoned` contains zero mock backends and zero mock IPC commands**.
   - `starship-phoned` speaks 100% real wire protocols (NMEA 0183 serial/PTY, real `usbmuxd` v1 binary/plist + Companion JSON tunnel, real BlueZ D-Bus `org.bluez` speaking Apple ANCS binary packets / BAS / CTS / AVRCP, and Linux `/sys/class/net` + `/proc/net/route` with live carrier verification).
   - Host-side development without a physical iPhone or GNSS dongle uses the external **`iphone-sim`** crate (`crates/iphone-sim`, featuring the native Qt 6 **iPhone Bench** GUI), which is never staged into target Alpine images.
4. **UI-first boot (backgrounded network init):**
   - Infotainment never blocks display startup waiting for DHCP or WAN availability. `loopback` stays in `boot`, `networking` moves to parallel `default`, and `starship-wan-net` manages `mgmt0` (`10.0.2.15/24` static for instant SSH) and `iphone_wan` DHCP asynchronously in the background while `starshipd` renders the UI.
5. **First-party iOS-style map handoff policy:**
   - Companion app map handoffs route directly to Starship's designated first-party Maps app (`org.starship.maps`, configurable via `STARSHIP_MAPS_APP_ID`).
   - Third-party mapping apps handle their own cloud/phone sync directly. An explicit open-intent chooser may be added in a later milestone.
6. **App-scoped, broker-enforced companion auth (`companion.auth`):**
   - Sandboxed infotainment apps (e.g., music/streaming apps) never see ambient `phone.sock` or another app's credentials.
   - Apps declare `companion.auth` (with a mandatory `reason`) in `manifest.json`, request `BrokerCapability::CompanionAuth` from `starshipd`'s `AppBroker`, and `AppBroker` rewrites and binds `app_id` server-side from the verified manifest before forwarding `RequestAuthHandoff` to `starship-phoned`.
   - The iPhone completes sign-in via Face ID / `ASWebAuthenticationSession` and returns the scoped session token exclusively to the requesting app.
7. **Hardware-agnostic location feed (`location_ipc`):**
   - Infotainment apps consume `location.sock` via `BrokerCapability::Location` (`location.read` manifest capability), completely decoupled from whether NMEA 0183 sentences arrive from a u-blox M8/M10 USB dongle (`/dev/ttyACM0`) or the external `iphone-sim` PTY (`.iphone-sim/gnss.tty`).

---

## 2. System Topology

```text
+---------------------------+        +-----------------------------------------------+
|      iPhone (iOS)         |        |           Infotainment (10.42.0.2)            |
|  (or host `iphone-sim`)   |        |                                               |
|                           |        |  +-------------------+   +-----------------+  |
|  Personal Hotspot (USB) --+--USB---+->| ipheth + udhcpc   |   | PipeWire +      |  |
|                           |        |  +-------------------+   | WirePlumber     |  |
|  Swift Companion App -----+--USB---+->| usbmuxd (:49401)  |   | (A2DP audio)    |  |
|  (Maps + Face ID Auth)    |        |  +---------+---------+   +--------^--------+  |
|                           |        |            |                      |           |
|  BLE ANCS / BAS / CTS ----+--BLE---+->| BlueZ (org.bluez) +------------+           |
|  A2DP / AVRCP ------------+--BT----+->|   D-Bus           |                        |
+---------------------------+        |  +---------+---------+                        |
                                     |            |                                  |
+---------------------------+        |  +---------v-------------------------------+  |
|  USB GNSS Receiver        |        |  |            starship-phoned              |  |
|  (/dev/ttyACM0 or PTY) ---+-NMEA---+->|  (UID 10008, group starship-phone-      |  |
+---------------------------+        |  |   clients = 10009, zero mock code)      |  |
                                     |  +------+------------------------+---------+  |
                                     |         | phone.sock             | location.sock
                                     |  +------v------------------------v---------+  |
                                     |  |          starshipd AppBroker            |  |
                                     |  |  - enforces manifest capabilities       |  |
                                     |  |  - rewrites app_id on companion.auth    |  |
                                     |  |  - filters NavigationHandoff by target  |  |
                                     |  +------+------------------------+---------+  |
                                     |         | SCM_RIGHTS             | SCM_RIGHTS |
                                     |  +------v------+          +------v---------+  |
                                     |  | Starship    |          | Music / Media  |  |
                                     |  | Maps App    |          | / Examples App |  |
                                     |  +-------------+          +----------------+  |
                                     +-----------------------------------------------+
```

---

## 3. Real Wire Protocols & Crates

### `crates/starship-protocol`
- [`phone_ipc.rs`](../crates/starship-protocol/src/phone_ipc.rs): Versioned, 4-byte BE length-prefixed JSON IPC for `phone.sock` (`PhoneState`, `TransportState`, `PhoneBattery`, `PhoneNotification`, `MediaState`, `NavigationHandoff`, `AuthHandoffResult`, `Request::{GetState, Subscribe, MediaControl, ActOnNotification, RequestAuthHandoff}`).
- [`location_ipc.rs`](../crates/starship-protocol/src/location_ipc.rs): Versioned, 4-byte BE length-prefixed JSON IPC for `location.sock` (`LocationState`, `LocationFix`, `LocationSourceKind`, `FixQuality`, `Request::{GetState, Subscribe}`).
- [`ancs.rs`](../crates/starship-protocol/src/ancs.rs): Real Apple ANCS GATT UUIDs (`7905f431-...`, Notification Source, Control Point, Data Source), 8-byte Notification Source codec, `GetNotificationAttributes` / `PerformNotificationAction` Control Point codecs, fragmented BLE ATT Data Source TLV reassembler, BLE BAS (`0x2A19`), and BLE CTS (`0x2A2B`) 10-byte timestamp codec.
- [`nmea.rs`](../crates/starship-protocol/src/nmea.rs): Real NMEA 0183 checksum validator, `$GPGGA`/`$GNGGA` and `$GPRMC`/`$GNRMC` parsers, `NmeaAccumulator`, and encoders.
- [`companion_proto.rs`](../crates/starship-protocol/src/companion_proto.rs): Real `usbmuxd` v1 16-byte LE binary + XML plist framing helpers (`Listen`, `Connect` with network-byte-order `PortNumber`, `Result`, `Attached`, `Detached`) and the 4-byte BE length-prefixed JSON Starship Companion protocol (`COMPANION_TCP_PORT = 49401`).
- [`app_manifest.rs`](../crates/starship-protocol/src/app_manifest.rs) & [`app_broker.rs`](../crates/starship-protocol/src/app_broker.rs):
  - Manifest capabilities: `location.read`, `phone.state`, `companion.auth`, `navigation.handoff`, `network.internet`.
  - Broker capabilities: `BrokerCapability::Location`, `BrokerCapability::Phone`, `BrokerCapability::CompanionAuth`.

### `crates/starship-phoned`
Pure-Rust daemon (musl cross-compile friendly; uses `zbus` with `default-features = false, features = ["tokio"]`, no C `libdbus` or `libimobiledevice` linkage):
- `src/gnss.rs`: Raw-mode `poll()` reader for `STARSHIP_GNSS_DEVICE` with 3s staleness detection and auto-reopen.
- `src/usbmux.rs`: `usbmuxd` v1 watcher + companion tunnel on port `49401`, first-party `STARSHIP_MAPS_APP_ID` stamping, HTTPS-only `auth_url` validation, 30s auth timeout.
- `src/bluez.rs`: `org.bluez` D-Bus `ObjectManager` + `PropertiesChanged` client implementing ANCS (Data Source subscribed before Notification Source), BAS, CTS, and AVRCP `MediaPlayer1`.
- `src/netlink.rs`: `/sys/class/net` USB tether detector (`ipheth`, `cdc_ether`, `cdc_ncm`, `rndis_host`, or configured `STARSHIP_TETHER_IFACE` / `STARSHIP_TETHER_MAC`) + `/proc/net/route` WAN status monitor with live carrier checks.
- `src/ipc.rs`: Serves `phone.sock` and `location.sock` with heartbeats, state watch pushes, and `NavigationHandoff` broadcasts.

### `crates/iphone-sim` *(Host Dev Only — Native Qt 6 iPhone Bench GUI + CLI)*
External simulator matching the real protocols above:
- Native **Qt 6 Widgets GUI ("iPhone Bench")** modeled after `protostar-bench`, with 4 live telemetry cards, interactive controls for USB/BLE/battery/ANCS/Companion/AVRCP/GNSS/Internet tether, a filterable **Wire Protocol Inspector** (`ANCS`, `BLE`, `AVRCP`, `usbmuxd`, `NET`, `NMEA`), and a live active ANCS notification queue.
- Creates a raw Linux PTY symlinked to `.iphone-sim/gnss.tty` emitting real checksummed `$GNGGA` + `$GNRMC` sentences at 2 Hz.
- Binds `.iphone-sim/usbmuxd.sock` speaking real `usbmuxd` v1 binary/plist + simulated Starship Swift Companion App.
- Spawns an unprivileged private `dbus-daemon` at `.iphone-sim/bluez.bus`, claims `org.bluez`, and exports `ObjectManager`, `Adapter1`, `Device1`, ANCS (with 20-byte BLE ATT MTU chunking), BAS, CTS, and AVRCP `MediaPlayer1`.
- Gates **real kernel internet / USB tethering** via:
  - **Local desktop**: attaches/detaches `pasta` (from `passt`) or `slirp4netns` into Starship's unprivileged netns (`.iphone-sim/netns.pid`) without affecting host Wi-Fi.
  - **QEMU Infotainment VM**: issues real `set_link iphone_wan on|off` commands over `.protostar/qemu/infotainment/qemu-mon.sock` while keeping SSH (`mgmt0`) and Cluster (`board0`) online.
- Controlled live via GUI (`make iphone-sim`) or CLI (`iphone-sim status|plug|unplug|internet|battery|notify|send-map|auth|media|gps`).

---

## 4. Security & Isolation

- **Service identity (`crates/starshipd/src/identity.rs`):**
  - `starship-phoned` runs as dedicated UID `10008` (`starship-phoned`) with supplementary group `10009` (`starship-phone-clients`).
  - Target sockets live in `/run/starship-phone/{phone.sock,location.sock}` with `0660` permissions; sandboxed apps never receive ambient socket paths (`STARSHIP_PHONE_LOCAL_SOCKET` and `STARSHIP_LOCATION_LOCAL_SOCKET` are stripped by `starshipd`).
- **Broker enforcement (`crates/starshipd/src/broker.rs`):**
  - `BrokerCapability::Location` requires `location.read`.
  - `BrokerCapability::Phone` requires `phone.state` or `navigation.handoff`; non-`phone.state` apps cannot read notifications/battery/media, and `NavigationHandoff` events are only delivered when `handoff.target_app_id == manifest.app_id`.
  - `BrokerCapability::CompanionAuth` requires `companion.auth`; opens an auth-only proxy that rejects all non-auth requests and overwrites `RequestAuthHandoff.app_id` with `manifest.app_id` so apps cannot spoof another app's OAuth flow.

---

## 5. Local Development & Testing

`make local-infotainment` and `make local-both` automatically point `starship-phoned` at `./.iphone-sim` by default (unless `STARSHIP_HOST_PHONE=1` or explicit env overrides are set), so `starship-phoned` auto-connects whenever `make iphone-sim` is running in another terminal — or launch both together:

```sh
make local-infotainment-iphone
```

Install `passt` (`pasta`) on your Linux host to enable isolated local internet toggling in **iPhone Bench**. You can also drive events from another terminal:

```sh
cargo run --locked -p iphone-sim -- status
cargo run --locked -p iphone-sim -- internet off
cargo run --locked -p iphone-sim -- internet on
cargo run --locked -p iphone-sim -- notify "Jordan" "Grabbing coffee near Pier 27"
cargo run --locked -p iphone-sim -- send-map 37.8199 -122.4783 "Golden Gate Bridge"
cargo run --locked -p iphone-sim -- gps jump 37.8199 -122.4783
cargo run --locked -p iphone-sim -- auth deny
```

---

## 6. Next Implementation Phases

- **Phase 2 (Mapbox First-Party Maps App & Container Networking):**
  - Build `org.starship.maps` using Mapbox + `location.read` + `navigation.handoff` over `AppBroker`, testing live online/offline degradation via iPhone Bench's Internet toggle.
  - Wire `network.internet` container networking in `crates/starshipd/src/oci.rs` so sandboxed OCI apps with `network.internet` receive managed WAN access while all other apps stay isolated.
- **Phase 3 (Physical Hardware Bring-Up on Alpine Infotainment):**
  - Enable `ipheth` kernel module, `usbmuxd`, `bluez`, `pipewire`, and `wireplumber` in the Alpine infotainment image; pair a physical iPhone and verify A2DP audio routing through PipeWire + live ANCS/BAS/CTS/AVRCP/USB-tether telemetry.
- **Phase 4 (First-Party Swift iOS Companion App):**
  - Build the Swift iOS app (Apple Developer Program) with Share Extension / Apple Maps & Google Maps URL parser -> USB `usbmuxd` port `49401` (`companion_proto`), `ASWebAuthenticationSession` + Face ID auth handoff, and optional encrypted pairing handshake.
- **Phase 5 (Physical GNSS Receiver & Android Later):**
  - Plug a u-blox M8/M10 USB receiver into `/dev/ttyACM0` (zero `starship-phoned` changes required), then add Android USB tether/companion support.
