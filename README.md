# Starship

Starship is a Rust-based automotive Linux prototype with separate cluster and infotainment machine profiles. This stage exercises process startup, Wayland placement, failure recovery, vehicle telemetry, sandboxed app brokering, and real-protocol iPhone / GNSS connectivity. Each display zone runs an independent Wayland client.

## Run both machine profiles in containers

On an x86-64 Linux PC with Docker and Compose:

```sh
docker compose up --build --wait
docker compose logs -f cluster infotainment
docker compose down
```

The development build defaults to native `linux/amd64`, so QEMU is unnecessary for Compose on x86-64. Set `STARSHIP_PLATFORM=linux/arm64` to select an ARM64 build with a native ARM builder or a builder configured for emulation.

The Dockerfile builds two Debian slim runtime images. Each runs `starship-vehicled` and `starshipd` as independent processes along with its nested compositor against a private headless Weston display. Both containers run without networking, host display or desktop sockets, and vehicle devices. The container startup check requires actual frames from every configured applet.

| Profile | Display clients |
| --- | --- |
| Cluster | Status bar placeholder and ProtoStar cluster visualizer |
| Infotainment | Status bar, quick settings, and main content (`starship-api-examples` / apps) |

One Qt 6 Quick client supplies the placeholders so both profiles can verify placement and recovery while applets are rebuilt.

These images exercise the userspace startup architecture. The `deploy/` directory provides systemd units, OpenRC services, udev rules, and QEMU devtooling toward embedded Linux hardware bring-up.

### Cluster layout & speedometer design

The cluster visualizer (`starship-shell`, driven by `crates/starship-shell/qml/cluster.qml` and embedded **Allo Variable**) uses a light (`#ffffff`) 50/50 split layout inside the main display zone:

- **Left 50% (Driver information)**: Houses the animated circular dial speedometer above the non-speed telemetry grid (engine RPM, driver door, driver lock, and source/feed status). Speed ticks and labels (`5` km/h steps starting from `0` at the bottom) rotate clockwise around the left-edge pivot and scroll cleanly across the clip bounds without a digital km/h readout; an acceleration/braking needle tilts upward during acceleration, downward during braking, and centers while stopped or cruising, dynamically shifting font weight (`wght`) along the arc toward the needle.
- **Right 50% (`ClusterWidget` slot)**: Rendered natively inside `starship-shell` with zero untrusted code on Cluster; stays opaque white when idle and fades smoothly (`STARSHIP_CLUSTER_WIDGET_STATE_SOCKET`) to display validated native cards (`NowPlaying`, `TurnByTurn`, `StatusCard`) or hi-res `SlotGeometry`-negotiated pixel frame streams (compressed `Jpeg`/`Png` up to `2048×1536` / `1 MiB` and `30 fps` max; raw `Rgba8888`/`Rgb888` bounded to `1024×1024` / `4 MiB`) with credit-based flow control and pre-decode dimension validation tunneled from Infotainment.

## QEMU VMs & live binary push

For testing closer to production (real `/dev/ttyUSB0`, `virtio-gpu-gl` Venus/Zink GPU acceleration with DRM Weston display, `virtio-multitouch-pci`, OpenRC service lifecycle, isolated UIDs, and toggleable WAN networking) without rebuilding the image on every edit:

1. Provision the Alpine Linux dev VM images (downloads and caches the Alpine cloud base image, cross-builds dynamic `x86_64-unknown-linux-musl` binaries against the Alpine Qt 6 sysroot, installs Weston DRM/Mesa/Vulkan Venus/`seatd`/`eudev`/Qt 6/SSH, OpenRC services from `deploy/openrc/`, and `deploy/udev/99-starship-protostar.rules`):

   ```sh
   make setup-dev-cluster
   make setup-dev-infotainment
   ```

   Network initialization is backgrounded (`loopback` stays in `boot`, `networking` runs in parallel `default`, and `starship-wan-net` manages Infotainment's SSH `mgmt0` static IP and `iphone_wan` DHCP asynchronously) so the UI boots first in under 5 seconds without waiting for DHCP.

2. Launch one or both QEMU instances (each profile runs in its own VM with isolated disk, monitor socket, and SSH port—`2222` for `cluster`, `2223` for `infotainment`, GTK display `gtk,gl=on,show-cursor=on`). Defaults mirror Starship's asymmetric target hardware:
   - **`cluster`** (Radxa Zero 3E-class profile): `1024 MB` RAM, `2` vCPUs, VirtIO-GPU Venus (`virtio-gpu-gl,blob=on,venus=on,hostmem=256M` when `/dev/udmabuf` is accessible; fallback `virtio-gpu-gl`).
   - **`infotainment`** (Main Compute Unit profile): `4096 MB` RAM, `4` vCPUs, VirtIO-GPU Venus (`virtio-gpu-gl,blob=on,venus=on,hostmem=256M` when `/dev/udmabuf` is accessible; fallback `virtio-gpu-gl`).
   - Override per profile (`STARSHIP_QEMU_CLUSTER_{MEMORY,CPUS,GPU_DEVICE}`, `STARSHIP_QEMU_INFOTAINMENT_{MEMORY,CPUS,GPU_DEVICE}`), display (`STARSHIP_QEMU_DISPLAY`), or globally (`STARSHIP_QEMU_{MEMORY,CPUS,GPU_DEVICE}`). When launching `both`, `scripts/run-qemu.sh` waits on both VMs and shuts them down cleanly with bounded `SIGTERM` → 3 s grace → `SIGKILL` cleanup:

   ```sh
   make cluster
   make infotainment
   make both
   ```

3. Attach the host simulators to the running VMs:

   ```sh
   make protostar   # Qt 6 ProtoStar Bench -> Cluster VM (.protostar/qemu/protostar.sock)
   make iphone-sim  # Qt 6 iPhone Bench -> toggles Infotainment VM WAN via qemu-mon.sock
   ```

4. Build and atomically push an updated binary over SSH (into the writable `/usr/local/bin` overlay) without rebooting:

   ```sh
   make qemu-push BIN=starship-shell
   make qemu-push BIN=starshipd PROFILE=infotainment
   make qemu-push BIN=starship-phoned PROFILE=infotainment
   make qemu-push BIN=starship-api-examples
   ```

   `starshipd` only enables its `dev-reload` Unix socket when built with `--features dev-reload` (enabled in dev VMs and when pushing `starshipd`). Production release builds omit `dev-reload`.

   API Examples is the default infotainment app. Binary pushes go to the running guest’s development overlay. To include the binaries, OpenRC services, and board-link settings in fresh boot images, run `make setup-dev-cluster` and `make setup-dev-infotainment`.

   Each VM has a dedicated virtual point-to-point car Ethernet interface (`board0`, QEMU `-netdev dgram` on `127.0.0.1:19400` ↔ `127.0.0.1:19401`, configured by `starship-board-net` to `10.42.0.1/24` on `cluster` and `10.42.0.2/24` on `infotainment`). `starshipd` (`tcp://10.42.0.1:9401`) and `starship-vehicled` (`tcp://10.42.0.1:9402`) communicate directly over this link with no host relay scripts or SSH tunnels, so `make cluster`, `make infotainment`, and `make both` can start in any order and automatically reconnect across disconnects or VM reboots. Infotainment also gets a dedicated toggleable WAN NIC (`iphone_wan`, MAC `52:54:00:42:00:22`, `10.0.3.0/24`) separate from SSH (`mgmt0`, `52:54:00:42:00:12`) and `board0`.

## Architecture & protocol docs

- [docs/ISOLATION_ARCHITECTURE.md](docs/ISOLATION_ARCHITECTURE.md) — 4-tier defense-in-depth & Freedom From Interference (FFI) architecture (ProtoStar VIP MCU, physically isolated Radxa Zero 3E Cluster SBC, Xen Type-1 hypervisor on the Main Compute Unit, blast-radius matrix, and ISO 26262 / Snapdragon Ride Flex alignment).
- [docs/XEN_HYPERVISOR.md](docs/XEN_HYPERVISOR.md) — Main Compute Unit Xen Type-1 ARM64 EL2 static partitioning (`sched=null`, disjoint vCPU/RAM pinning, isolated read-only ADAS stub, and `test-xen-isolation.sh`).
- [docs/CLUSTER_HARDENING.md](docs/CLUSTER_HARDENING.md) — Immutable read-only Cluster OS profile (`erofs`/`squashfs` + `dm-verity`), `prod-strip.list`, `starship-watchdog` bounded IPC probes, stripped ARM64 kernel, and `meta-starship` Yocto path.
- [docs/CONNECTIVITY.md](docs/CONNECTIVITY.md) — Infotainment-only iPhone connectivity (wired USB tethering + `usbmuxd` companion app, BLE ANCS/BAS/CTS, A2DP/AVRCP via PipeWire/WirePlumber, unified GNSS/location, and `iphone-sim` / iPhone Bench).
- [docs/APP_MODEL.md](docs/APP_MODEL.md) — App containerization (`libcontainer` + `starship-spawner`), capability manifests, unified broker, audio focus handoff, and Widevine roadmap.
- [docs/STARTUP_ARCHITECTURE.md](docs/STARTUP_ARCHITECTURE.md) — Embedded automotive hardware targets, power/wake supervisor, backup camera, and fast-boot checklist.
- [docs/ProtoStar.MD](docs/ProtoStar.MD) — ProtoStar 1.0 serial protocol, `#![no_std]` MCU crate (`crates/protostar-types`), and adapter guide.
- [firmware/protostar-vip/README.md](firmware/protostar-vip/README.md) — `#![no_std]` ProtoStar VIP MCU firmware crate (power/wake supervisor, CAN-to-VHAL decoder, hardware safety gate, and Cortex-M notes).

## Attach the host-side ProtoStar simulator

See [docs/ProtoStar.MD](docs/ProtoStar.MD) for the 1.0 serial protocol, `#![no_std]` MCU crate (`crates/protostar-types`), and adapter guide.

### Run the Qt 6 bench visualizer (`protostar-bench`)

On a Linux desktop with Qt 6 development libraries (`Qt6Widgets`, `Qt6Quick`, `moc`), connect `protostar-bench` to the running `cluster` VM (`make protostar` / `make qemu-sim`), or start the local desktop windows alongside the native Rust/Qt 6 ProtoStar Bench window:

```sh
make local-protostar       # Cluster window + ProtoStar Bench
make local-both-protostar  # Cluster + Infotainment windows + ProtoStar Bench
```

The bench (`crates/protostar-bench`) connects the host-side adapter built on `protostar-types` to the cluster's `starship-vehicled` through a raw PTY (or a Unix chardev socket via `--connect-socket`). It advertises the upgraded 24-signal `sim.vhal` profile (preserving wire IDs `1..=4` from `sim_basic` and adding IDs `5..=24` for the VHAL property/area catalog) across 5 category tabs: **Drive** (speed, RPM, gear, fuel/EV battery), **Doors** (driver/passenger/rear doors, hood/trunk, locks), **Warnings** (turn signals, hazard, headlights), **Climate & Tires** (dual-zone HVAC setpoints, 4-corner tire pressures), and **Link & Faults** (periodic pause, source readiness, serial link, PTY attach/detach, frame fault injection). The Qt 6 cluster window and the Qt 6 bench subscribe to the same vehicle IPC socket, and with `--both` (`make local-both-protostar`, shown as **Both + Bench** in the bench header) the managed `starshipd both` session also launches infotainment so live telemetry, board feed updates, and cluster widgets can be exercised together.

To run the Qt 6 bench by itself, start it with its standalone receiver:

```sh
cargo build --locked -p starship-vehicled -p protostar-bench
cargo run --locked -p protostar-bench
```

Use the 5 category tabs to adjust vehicle state. Each change emits a binary observation immediately when the source is ready; periodic telemetry refreshes every 200 ms, while event-driven signals (doors, locks, lights, gear, HVAC) send on change and when the source becomes ready. On **Link & Faults**, uncheck periodic speed to watch it go stale while RPM stays current, toggle source readiness and serial link to exercise continuity loss and link timeout, and inject faults to exercise frame rejection and recovery. Select a row in the wire monitor to inspect its captured COBS bytes, and view the live `sim.vhal` catalog in the **Adapter Manifest (sim.vhal)** tab. `HELLO` is sent by `starship-vehicled`. ProtoStar 1.0 reserves manifest command metadata for future vehicle commands.

Use **Detach PTY** and **Attach PTY** to test a real terminal reopen in managed mode. To start the cluster receiver with the adapter absent, add `--start-detached` when launching `protostar-bench`. Use `--cluster` with `protostar-bench` to open the cluster window with prebuilt binaries, or `--both` to open both the cluster and infotainment windows together. The bench uses `.protostar/visualizer` by default (and still launches when invoked via `python3 scripts/protostar-sim.py serve --visualizer ...`). When pointing an existing cluster at this bench, pass `--vehicle-socket PATH` with an IPC socket that grants this Unix account read access and point the cluster at `.protostar/visualizer/device/adapter.tty`. For a container with a fixed device bind mount, use **Serial link up** to test recovery on the same PTY.

### Run ProtoStar with the CLI

Start the headless simulator on the Linux host. It creates a pseudo-terminal and waits for the cluster to open it and send a binary `HELLO`.

```sh
python3 scripts/protostar-sim.py serve --door open --speed 0
```

In a second terminal, pass that PTY into the cluster container.

```sh
docker compose -f compose.yaml -f compose.protostar.yaml up --build --wait cluster
docker compose -f compose.yaml -f compose.protostar.yaml logs -f cluster
```

The override binds the selected device inode at `/run/starship-vehicle/adapter`, inside a directory accessible to the cluster Vehicled account. It defaults to the simulator's `.protostar/device/adapter.tty` symlink. For another device, set `PROTOSTAR_TTY` to its host path and `PROTOSTAR_DEVICE_MAJOR` to its decimal device major if it differs from 136. The cluster Vehicled UID needs read and write permission on the selected TTY. The simulator's control socket stays on the host.

In a third terminal, change the readings or simulate loss and return of the link while the same PTY remains mounted.

```sh
python3 scripts/protostar-sim.py set --door closed --speed 27 --rpm 2500 --lock locked
python3 scripts/protostar-sim.py set --pause-speed
python3 scripts/protostar-sim.py set --resume-speed
python3 scripts/protostar-sim.py set --link-down
python3 scripts/protostar-sim.py set --link-up
```

Stopping and restarting the simulator creates a new PTY. Recreate the container to bind that new device. A local cluster follows the simulator's symlink and reopens the new PTY automatically. To launch a visible local cluster, run:

```sh
STARSHIP_PROTOSTAR_DEVICE="$PWD/.protostar/device/adapter.tty" ./scripts/start-starship.sh cluster
```

After building the workspace binaries, `./scripts/test-protostar.sh` verifies startup without the adapter, partial reads, live updates, signal staleness, source loss, packet recovery, and reattach.

## Attach the host-side iPhone & GNSS simulator (`iphone-sim` / iPhone Bench)

Following the same zero-in-daemon-mocks philosophy as ProtoStar, `starship-phoned` speaks **100% real wire protocols** while the external host-only `crates/iphone-sim` crate simulates an iPhone and USB GNSS receiver over real kernel/IPC interfaces:

- **NMEA 0183 GNSS PTY** (`.iphone-sim/gnss.tty`) emitting checksummed `$GNGGA` + `$GNRMC` fixes at 2 Hz
- **`usbmuxd` v1 binary/plist + Starship iOS Companion TCP tunnel** (`.iphone-sim/usbmuxd.sock`, port `49401`) for map destination handoffs and Face ID auth handoffs
- **BlueZ `org.bluez` D-Bus** over a private unprivileged `dbus-daemon` (`.iphone-sim/bluez.bus`) implementing Apple ANCS (with 20-byte BLE ATT MTU fragmentation), BLE BAS (`0x2A19`), BLE CTS (`0x2A2B`), and AVRCP `MediaPlayer1`
- **Real Internet / USB Tether gating (`NET`)**:
  - **Local desktop**: install `passt` (`pasta`, recommended) or `slirp4netns`; `scripts/start-starship.sh` automatically isolates local Infotainment in an unprivileged user+net namespace (`unshare --user --map-current-user --keep-caps --net`) and `iphone-sim` attaches/detaches `tap0` + `0.0.0.0/0` without touching your host Wi-Fi.
  - **QEMU Infotainment VM**: `iphone-sim` watches `.protostar/qemu/infotainment/qemu-mon.sock` and issues real `set_link iphone_wan on|off` HMP commands while keeping SSH (`mgmt0`) and Cluster (`board0`) online.

`make local-infotainment` and `make local-both` automatically point `starship-phoned` at `./.iphone-sim` by default (pass `STARSHIP_HOST_PHONE=1` to bind to your Linux host's real BlueZ/`usbmuxd`/`/dev/ttyACM0` instead):

```sh
make iphone-sim                 # Launch the native Qt 6 iPhone Bench GUI
make local-infotainment-iphone  # Launch local Infotainment + iPhone Bench together
make local-both-iphone          # Launch Cluster + Infotainment + iPhone Bench together
make iphone-sim-headless        # Run iphone-sim headlessly (for SSH / scripts)
```

See [crates/iphone-sim/README.md](crates/iphone-sim/README.md) and [docs/CONNECTIVITY.md](docs/CONNECTIVITY.md) for CLI controls (`status`, `plug`, `unplug`, `internet on|off`, `notify`, `send-map`, `battery`, `auth`, `media`, `gps`) and wire inspector details.

## Run locally

With Rust, Wayland, xkbcommon, and Qt 6 development libraries (`Qt6Quick`, `Qt6Widgets`, `moc`), use the launcher to build the selected profiles and start them in one foreground session.

| Command | Display |
| --- | --- |
| `make local-cluster` or `./scripts/start-starship.sh cluster` | Cluster window |
| `make local-infotainment` or `./scripts/start-starship.sh infotainment` | Infotainment window (auto-binds to `./.iphone-sim` when running) |
| `make local-infotainment-iphone` | Infotainment window + Qt 6 iPhone Bench GUI |
| `make local-both` or `./scripts/start-starship.sh both` | Separate, movable windows for cluster and infotainment |
| `make local-both-iphone` | Cluster + infotainment windows + Qt 6 iPhone Bench GUI |
| `make local-protostar` | Local cluster window + Qt 6 ProtoStar Bench |
| `make local-both-protostar` | Local cluster + infotainment windows + Qt 6 ProtoStar Bench |
| `make iphone-sim` / `make iphone-sim-headless` | Standalone Qt 6 iPhone Bench GUI / headless server |
| `make headless` or `./scripts/start-starship.sh --headless` | Both profiles render offscreen |

Desktop modes use your desktop session (for local non-isolated infotainment runs, `start-starship.sh` also sets `STARSHIP_API_EXAMPLES_QML` so `crates/starship-api-examples/qml/api_examples.qml` hot-reloads on save). Add `--headless` after a profile to render that selection offscreen, for example `./scripts/start-starship.sh cluster --headless`. Offscreen modes use private Weston displays and Mesa software rendering and require Weston's headless GL backend and kiosk shell. Press Ctrl+C to stop the session. Closing either window in desktop dual mode also stops the session.

In dual mode each profile gets its own runtime directory and readiness marker under `starship-*/<profile>/ready` in the runtime root. When set, `STARSHIP_VEHICLE_LOCAL_SOCKET` selects the cluster socket in dual mode.

Use `make build` to build the workspace without launching it. Run `./scripts/test-startup.sh` after building to check first frames, status bar placement after restarts, failure reporting, and cleanup on shutdown.

## Process and machine boundaries

`starshipd` parents the compositor and its applets. An applet connects to the Wayland socket for its assigned zone. The compositor reports the applet PID after presenting its first frame, so a replacement has to present a frame of its own. `starshipd` retries a failed applet up to three attempts, with increasing delay and a reset after 30 seconds of stable presentation. Once it exhausts the retries, the compositor highlights the affected zone in red and reports the applet and failure in its log and window title. Its other applets continue running.

`starship-vehicled` runs independently of `starshipd` (managed by OpenRC/systemd on the target or alongside `starshipd` by the local/container launcher). `starshipd` optionally monitors `STARSHIP_VEHICLE_SYSTEMD_UNIT` / `STARSHIP_VEHICLE_OPENRC_SERVICE` status without spawning or restarting it. Both profiles run their own `starship-vehicled` role: the cluster owns the ProtoStar connection and exports a filtered state feed when a board link is configured; infotainment serves its own permission-checked view of that feed. `starship-phoned` runs **exclusively on infotainment**, serving `phone.sock` and `location.sock` to `starshipd`'s capability-enforcing `AppBroker` (sandboxed apps never see ambient phone/location sockets). See the [vehicle service guide](crates/starship-vehicled/README.md) and [connectivity guide](docs/CONNECTIVITY.md) for details.

Isolated launches enable `STARSHIP_ISOLATE_USERS=1`. Compose limits the root processes' capabilities to the ones needed to assign identities, manage runtime files, and stop children. The display services and applets run without those capabilities.

| Process | UID |
| --- | --- |
| `starshipd` | `0` |
| Userland applets | `10001` |
| Cluster Vehicled | `10002` |
| Cluster visualizer | `10003` |
| Weston and Starship compositor | `10004` |
| Infotainment Vehicled | `10005` |
| Infotainment UI | `10007` |
| Infotainment Phoned (`starship-phoned`) | `10008` |

The cluster UI, infotainment UI, and vehicle daemons use vehicle-client GID `10006`; `starship-phoned` uses `starship-phone-clients` GID `10009`. The local vehicle and phone sockets use mode `0660`, and daemons/brokers enforce per-UID and per-manifest capability grants.

On Linux, run `STARSHIP_ISOLATE_USERS=1 ./scripts/test-startup.sh /path/to/bin` as root with Weston installed to exercise mixed-UID startup and verify socket access. The binaries and their parent directories must be accessible to the service accounts.

## Roadmap / What's Next

- **Maps & Navigation (`org.starship.maps` + Mapbox):** Build the first-party Mapbox-backed Starship Maps infotainment app consuming `location.read` + `navigation.handoff` over `AppBroker` (and live offline/online handling via iPhone Bench's Internet toggle), plus wire `network.internet` container networking in `starshipd`'s OCI runtime (`crates/starshipd/src/oci.rs`).
- **Physical iPhone & Audio Hardware Bring-Up:** Enable `ipheth`, `usbmuxd`, `bluez`, `pipewire`, and `wireplumber` in the Alpine infotainment image to validate live A2DP audio playback, ANCS, BAS/CTS, AVRCP, and USB tethering against a physical iPhone.
- **First-Party Swift iOS Companion App:** Build the Swift companion app (Share Extension / map URL handoff over `usbmuxd` port `49401`, `ASWebAuthenticationSession` + Face ID auth handoff, and pairing/encryption).
- **Physical USB GNSS Receiver:** Plug in a u-blox M8/M10 USB dongle on `/dev/ttyACM0` (zero `starship-phoned` changes required).
- **Android Connectivity (Later):** Extend `starship-phoned` for Android USB tethering (`rndis_host` / `cdc_ncm`) and companion handoffs once iOS bring-up is complete.

## License

MIT OR Apache-2.0
