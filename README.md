# Starship

Starship is a Rust-based automotive Linux prototype with separate cluster and infotainment machine profiles. This stage exercises process startup, Wayland placement, failure recovery, and vehicle telemetry. Each display zone runs an independent Wayland client.

## Run both machine profiles in containers

On an x86-64 Linux PC with Docker and Compose:

```sh
docker compose up --build --wait
docker compose logs -f cluster infotainment
docker compose down
```

The development build defaults to native `linux/amd64`, so QEMU is unnecessary on x86-64. Set `STARSHIP_PLATFORM=linux/arm64` to select an ARM64 build with a native ARM builder or a builder configured for emulation.

The Dockerfile builds two Debian slim runtime images. Each runs its own supervisor and nested compositor against a private headless Weston display. Both containers run without networking, host display or desktop sockets, and vehicle devices. The container startup check requires actual frames from every configured applet.

| Profile | Display clients |
| --- | --- |
| Cluster | Status bar placeholder and ProtoStar cluster visualizer |
| Infotainment | Status bar, quick settings, and main content placeholders |

One Slint test client supplies the placeholders so both profiles can verify placement and recovery while applets are rebuilt.

These images exercise the userspace startup architecture. The embedded Linux distribution and direct display and input drivers are subsequent hardware bring-up work.

## Attach the host-side ProtoStar simulator

See [ProtoStar.MD](ProtoStar.MD) for the 1.0 serial protocol and adapter guide.

### Run the bench visualizer

On a Linux desktop with Python 3.11 or later, start the cluster window and
the browser bench together. Open `http://localhost:8765/` in your browser.

```sh
make protostar
```

The launcher connects the host-side adapter to the cluster's `vehicled`
through a raw PTY. The cluster window and the browser subscribe to the
same vehicle IPC socket. Changes to speed, engine RPM, driver door position,
and driver lock status appear in both.

To run the browser bench by itself, start it with its standalone receiver.

```sh
cargo build --locked -p starship-vehicled
python3 scripts/protostar-sim.py serve --visualizer
```

Set speed and RPM with their buttons, and select the simulated driver door
and lock positions. Each change emits a binary observation immediately when
the source is ready. Speed and RPM refresh every 200 ms. Door position and
lock status send on change and when the source becomes ready. Pause periodic
speed to watch it go stale while RPM stays current. The
source and serial traffic switches exercise continuity loss and link
timeout, and fault injection exercises frame rejection and recovery.
Select a row in the wire monitor to inspect its captured COBS bytes.
`HELLO` is sent by `vehicled`. ProtoStar 1.0 reserves manifest command
metadata for future vehicle commands.

Use **Detach PTY** and **Attach PTY** to test a real terminal reopen in
managed mode. To start the cluster receiver with the adapter absent, add
`--start-detached` to the simulator command. Use `--cluster` with
`serve --visualizer` to open the cluster window with prebuilt binaries.
The visualizer uses `.protostar/visualizer` by default.
When pointing an existing cluster at this simulator, use
`serve --visualizer --vehicle-socket PATH` with an IPC socket that grants
this Unix account read access. Point the cluster at
`.protostar/visualizer/device/adapter.tty`. For a container with a fixed
device bind mount, use **Serial traffic** to test recovery on the same PTY.

### Run with the CLI

Start the simulator on the Linux host. It creates a pseudo-terminal and waits
for the cluster to open it and send a binary `HELLO`.

```sh
python3 scripts/protostar-sim.py serve --door open --speed 0
```

In a second terminal, pass that PTY into the cluster container.

```sh
docker compose -f compose.yaml -f compose.protostar.yaml up --build --wait cluster
docker compose -f compose.yaml -f compose.protostar.yaml logs -f cluster
```

The override binds the selected device inode at `/run/starship-vehicle/adapter`,
inside a directory accessible to the cluster Vehicled account. It defaults to
the simulator's `.protostar/device/adapter.tty`
symlink. For another device, set `PROTOSTAR_TTY` to its host path and
`PROTOSTAR_DEVICE_MAJOR` to its decimal device major if it differs from 136.
The cluster Vehicled UID needs read and write permission on the selected TTY.
The simulator's control socket stays on the host.

In a third terminal, change the readings or simulate loss and return of the link
while the same PTY remains mounted.

```sh
python3 scripts/protostar-sim.py set --door closed --speed 27 --rpm 2500 --lock locked
python3 scripts/protostar-sim.py set --pause-speed
python3 scripts/protostar-sim.py set --resume-speed
python3 scripts/protostar-sim.py set --link-down
python3 scripts/protostar-sim.py set --link-up
```

Stopping and restarting the simulator creates a new PTY. Recreate the
container to bind that new device. A local cluster follows the simulator's
symlink and reopens the new PTY automatically. To launch a visible local
cluster, run:

```sh
STARSHIP_PROTOSTAR_DEVICE="$PWD/.protostar/device/adapter.tty" ./scripts/start-starship.sh cluster
```

After building the workspace binaries, `./scripts/test-protostar.sh` verifies
startup without the adapter, partial reads, live updates, signal staleness,
source loss, packet recovery, and reattachment.

## Run locally

With Rust, Wayland and xkbcommon development libraries, use the launcher to build
the selected profiles and start them in one foreground session.

| Command | Display |
| --- | --- |
| `make cluster` or `./scripts/start-starship.sh cluster` | Cluster window |
| `make infotainment` or `./scripts/start-starship.sh infotainment` | Infotainment window |
| `make both` or `./scripts/start-starship.sh both` | Separate, movable windows for cluster and infotainment |
| `make headless` or `./scripts/start-starship.sh --headless` | Both profiles render offscreen |

Desktop modes use your desktop session. Add `--headless` after a profile to
render that selection offscreen, for example
`./scripts/start-starship.sh cluster --headless`. Offscreen modes use private
Weston displays and Mesa software rendering and require Weston's headless GL
backend and kiosk shell. Press Ctrl+C to stop the session. Closing either
window in desktop dual mode also stops the session.

In dual mode each profile gets its own runtime directory and readiness marker
under `starship-*/<profile>/ready` in the runtime root. When set,
`STARSHIP_VEHICLE_LOCAL_SOCKET` selects the cluster socket in dual mode.

Use `make build` to build the workspace without launching it. Run
`./scripts/test-startup.sh` after building to check first frames, status bar
placement after restarts, failure reporting, and cleanup on shutdown.

## Process and machine boundaries

The supervisor parents the compositor and its applets. An applet connects to the Wayland socket for its assigned zone. The compositor reports the applet PID after presenting its first frame, so a replacement has to present a frame of its own. The supervisor retries a failed applet up to three attempts, with increasing delay and a reset after 30 seconds of stable presentation. Once it exhausts the retries, the compositor highlights the affected zone in red and reports the applet and failure in its log and window title. Its other applets continue running.

Both profiles start `vehicled`. The cluster owns the ProtoStar connection and
exports a filtered state feed when a board link is configured. Infotainment
serves its own permission-checked view of that feed. The default containers
boot independently. See the [vehicle service guide](crates/starship-vehicled/README.md)
for socket setup, policies, and the two-role bench test.

The container images enable `STARSHIP_ISOLATE_USERS=1`. Compose limits the
root supervisor's capabilities to the ones needed to assign identities, manage
runtime files, and stop children. The display services and applets run without
those capabilities.

| Process | UID |
| --- | --- |
| Supervisor | `0` |
| Userland applets | `10001` |
| Cluster Vehicled | `10002` |
| Cluster visualizer | `10003` |
| Weston and Starship compositor | `10004` |
| Infotainment Vehicled | `10005` |

The visualizer and vehicle daemons use vehicle-client GID `10006`. The local
vehicle socket uses mode `0660`, and Vehicled still checks the peer UID for
each grant. The container's cluster policy grants UID `10003` speed,
driver-door status, and adapter details. Default infotainment grants no local
vehicle access. Local desktop runs use the existing single-account bench
configuration.

On Linux, run `STARSHIP_ISOLATE_USERS=1 ./scripts/test-startup.sh /path/to/bin`
as root with Weston installed to exercise mixed-UID startup and verify socket
access. The binaries and their parent directories must be accessible to the
service accounts.

## License

MIT OR Apache-2.0
