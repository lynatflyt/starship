# Starship

Starship is a Rust-based automotive Linux prototype with separate cluster and infotainment machine profiles. This stage exercises process startup, Wayland placement, failure recovery, and vehicle telemetry. Each display zone runs an independent Wayland client.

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
| Infotainment | Status bar, quick settings, and main content placeholders |

One Qt 6 Quick client supplies the placeholders so both profiles can verify placement and recovery while applets are rebuilt.

These images exercise the userspace startup architecture. The `deploy/` directory provides systemd units, udev rules, and QEMU devtooling toward embedded Linux hardware bring-up.

### Cluster layout & speedometer design

The cluster visualizer (`starship-shell`, driven by `crates/starship-shell/qml/cluster.qml` and embedded **Allo Variable**) uses a light (`#ffffff`) 50/50 split layout inside the main display zone:

- **Left 50% (Driver information)**: Houses the animated circular dial speedometer above the non-speed telemetry grid (engine RPM, driver door, driver lock, and source/feed status). Speed ticks and labels (`5` km/h steps starting from `0` at the bottom) rotate clockwise around the left-edge pivot and scroll cleanly across the clip bounds without a digital km/h readout; an acceleration/braking needle tilts upward during acceleration, downward during braking, and centers while stopped or cruising, dynamically shifting font weight (`wght`) along the arc toward the needle.
- **Right 50% (`ClusterWidget` applet slot)**: Allocated by `starship-compositor` (`AppletRole::ClusterWidget`) underneath the shell; stays opaque white when idle and fades transparent (`STARSHIP_CLUSTER_WIDGET_STATE_SOCKET`) when a widget session presents frames.

## QEMU VMs & live binary push

For testing closer to production (real `/dev/ttyUSB0`, `virtio-gpu-gl` Venus/Zink GPU acceleration with DRM Weston display, `virtio-multitouch-pci`, OpenRC/systemd service lifecycle, and isolated UIDs) without rebuilding the image on every edit:

1. Provision the Alpine Linux dev VM images (downloads and caches the Alpine cloud base image, cross-builds dynamic `x86_64-unknown-linux-musl` binaries against the Alpine Qt 6 sysroot, installs Weston DRM/Mesa/Vulkan Venus/`seatd`/`eudev`/Qt 6/SSH, OpenRC services from `deploy/openrc/`, and `deploy/udev/99-starship-protostar.rules`):

   ```sh
   make setup-dev-cluster
   make setup-dev-infotainment
   ```

2. Launch one or both QEMU instances (each profile runs in its own VM with isolated disk, monitor socket, and SSH port—`2222` for `cluster`, `2223` for `infotainment`; automatically enables VirtIO-GPU `blob=on,venus=on` when `/dev/udmabuf` is accessible):

   ```sh
   make cluster
   make infotainment
   make both
   ```

3. Attach the Qt 6 ProtoStar Bench directly to the `cluster` VM's virtual USB-serial chardev socket (`.protostar/qemu/protostar.sock` -> `/dev/ttyUSB0` inside the guest):

   ```sh
   make protostar   # or: make qemu-sim
   ```

4. Build and atomically push an updated binary over SSH (into the writable `/usr/local/bin` overlay) without rebooting:

   ```sh
   make qemu-push BIN=starship-shell
   make qemu-push BIN=starshipd PROFILE=infotainment
   make qemu-push BIN=starship-api-examples
   ```

   `starshipd` only enables its `dev-reload` Unix socket when built with `--features dev-reload` (enabled in dev VMs and when pushing `starshipd`). Production release builds omit `dev-reload`.

   API Examples is the default infotainment app. Its push installs both the radio app and the dash widget. Binary pushes go to the running guest’s development overlay. To include the binaries and board-link settings in fresh boot images, run `make setup-dev-cluster` and `make setup-dev-infotainment`.

   Each VM has a dedicated virtual point-to-point car Ethernet interface (`board0`, QEMU `-netdev dgram` on `127.0.0.1:19400` ↔ `127.0.0.1:19401`, configured by `starship-board-net` to `10.42.0.1/24` on `cluster` and `10.42.0.2/24` on `infotainment`). `starshipd` (`tcp://10.42.0.1:9401`) and `starship-vehicled` (`tcp://10.42.0.1:9402`) communicate directly over this link with no host relay scripts or SSH tunnels, so `make cluster`, `make infotainment`, and `make both` can start in any order and automatically reconnect across disconnects or VM reboots. The development vehicle policy lets the radio read the filtered cluster feed. Live readings require the ProtoStar adapter or simulator.

## Attach the host-side ProtoStar simulator

See [ProtoStar.MD](ProtoStar.MD) for the 1.0 serial protocol, `#![no_std]` MCU crate (`crates/protostar-types`), and adapter guide.

### Run the Qt 6 bench visualizer (`protostar-bench`)

On a Linux desktop with Qt 6 development libraries (`Qt6Widgets`, `Qt6Quick`, `moc`), connect `protostar-bench` to the running `cluster` VM (`make protostar` / `make qemu-sim`), or start the local desktop windows alongside the native Rust/Qt 6 ProtoStar Bench window:

```sh
make local-protostar       # Cluster window + ProtoStar Bench
make local-both-protostar  # Cluster + Infotainment windows + ProtoStar Bench
```

The bench (`crates/protostar-bench`) connects the host-side adapter built on `protostar-types` to the cluster's `starship-vehicled` through a raw PTY (or a Unix chardev socket via `--connect-socket`). The Qt 6 cluster window and the Qt 6 bench subscribe to the same vehicle IPC socket, and with `--both` (`make local-both-protostar`, shown as **Both + Bench** in the bench header) the managed `starshipd both` session also launches infotainment so live telemetry, board feed updates, and cluster widgets can be exercised together. Changes to speed, engine RPM, driver door position, and driver lock status appear in both.

To run the Qt 6 bench by itself, start it with its standalone receiver:

```sh
cargo build --locked -p starship-vehicled -p protostar-bench
cargo run --locked -p protostar-bench
```

Set speed and RPM with their controls, and select the simulated driver door and lock positions. Each change emits a binary observation immediately when the source is ready. Speed and RPM refresh every 200 ms. Door position and lock status send on change and when the source becomes ready. Uncheck periodic speed to watch it go stale while RPM stays current. The source readiness and serial link switches exercise continuity loss and link timeout, and fault injection exercises frame rejection and recovery. Select a row in the wire monitor to inspect its captured COBS bytes. `HELLO` is sent by `starship-vehicled`. ProtoStar 1.0 reserves manifest command metadata for future vehicle commands.

Use **Detach PTY** and **Attach PTY** to test a real terminal reopen in managed mode. To start the cluster receiver with the adapter absent, add `--start-detached` when launching `protostar-bench`. Use `--cluster` with `protostar-bench` to open the cluster window with prebuilt binaries, or `--both` to open both the cluster and infotainment windows together. The bench uses `.protostar/visualizer` by default (and still launches when invoked via `python3 scripts/protostar-sim.py serve --visualizer ...`). When pointing an existing cluster at this bench, pass `--vehicle-socket PATH` with an IPC socket that grants this Unix account read access and point the cluster at `.protostar/visualizer/device/adapter.tty`. For a container with a fixed device bind mount, use **Serial link up** to test recovery on the same PTY.

### Run with the CLI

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

## Run locally

With Rust, Wayland, xkbcommon, and Qt 6 development libraries (`Qt6Quick`, `Qt6Widgets`, `moc`), use the launcher to build the selected profiles and start them in one foreground session.

| Command | Display |
| --- | --- |
| `make local-cluster` or `./scripts/start-starship.sh cluster` | Cluster window |
| `make local-infotainment` or `./scripts/start-starship.sh infotainment` | Infotainment window |
| `make local-both` or `./scripts/start-starship.sh both` | Separate, movable windows for cluster and infotainment |
| `make local-protostar` | Local cluster window + Qt 6 ProtoStar Bench |
| `make local-both-protostar` | Local cluster + infotainment windows + Qt 6 ProtoStar Bench |
| `make headless` or `./scripts/start-starship.sh --headless` | Both profiles render offscreen |

Desktop modes use your desktop session (for local non-isolated infotainment runs, `start-starship.sh` also sets `STARSHIP_API_EXAMPLES_QML` so `crates/starship-api-examples/qml/api_examples.qml` hot-reloads on save). Add `--headless` after a profile to render that selection offscreen, for example `./scripts/start-starship.sh cluster --headless`. Offscreen modes use private Weston displays and Mesa software rendering and require Weston's headless GL backend and kiosk shell. Press Ctrl+C to stop the session. Closing either window in desktop dual mode also stops the session.

In dual mode each profile gets its own runtime directory and readiness marker under `starship-*/<profile>/ready` in the runtime root. When set, `STARSHIP_VEHICLE_LOCAL_SOCKET` selects the cluster socket in dual mode.

Use `make build` to build the workspace without launching it. Run `./scripts/test-startup.sh` after building to check first frames, status bar placement after restarts, failure reporting, and cleanup on shutdown.

## Process and machine boundaries

`starshipd` parents the compositor and its applets. An applet connects to the Wayland socket for its assigned zone. The compositor reports the applet PID after presenting its first frame, so a replacement has to present a frame of its own. `starshipd` retries a failed applet up to three attempts, with increasing delay and a reset after 30 seconds of stable presentation. Once it exhausts the retries, the compositor highlights the affected zone in red and reports the applet and failure in its log and window title. Its other applets continue running.

`starship-vehicled` runs independently of `starshipd` (managed by systemd on the target or alongside `starshipd` by the local/container launcher). `starshipd` optionally monitors `STARSHIP_VEHICLE_SYSTEMD_UNIT` status via `systemctl`, without spawning or restarting it. Both profiles run their own `starship-vehicled` role: the cluster owns the ProtoStar connection and exports a filtered state feed when a board link is configured; infotainment serves its own permission-checked view of that feed. The default containers boot independently. See the [vehicle service guide](crates/starship-vehicled/README.md) for socket setup, policies, and the two-role bench test.

Isolated launches enable `STARSHIP_ISOLATE_USERS=1`. Compose limits the root processes' capabilities to the ones needed to assign identities, manage runtime files, and stop children. The display services and applets run without those capabilities.

| Process | UID |
| --- | --- |
| `starshipd` | `0` |
| Userland applets | `10001` |
| Cluster Vehicled | `10002` |
| Cluster visualizer | `10003` |
| Weston and Starship compositor | `10004` |
| Infotainment Vehicled | `10005` |

The cluster UI, infotainment UI, and vehicle daemons use vehicle-client GID `10006`. The local vehicle socket uses mode `0660`, and `starship-vehicled` checks the peer UID for each grant. The container's cluster policy grants UID `10003` speed, driver-door status, and adapter details. The QEMU infotainment policy grants UID `10007` read access to the filtered board feed. The default infotainment container grants no local vehicle access. Local desktop runs use the existing single-account bench configuration.

On Linux, run `STARSHIP_ISOLATE_USERS=1 ./scripts/test-startup.sh /path/to/bin` as root with Weston installed to exercise mixed-UID startup and verify socket access. The binaries and their parent directories must be accessible to the service accounts.

## License

MIT OR Apache-2.0
