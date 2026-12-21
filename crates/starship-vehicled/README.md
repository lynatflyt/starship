# Vehicle service

Run `starship-vehicled` independently alongside `starshipd` (or as its own systemd
unit) in `cluster` or `infotainment` mode.
The cluster owns the vehicle source backend, the active session, and the freshness of
each reading. It serves local clients and can export a filtered state feed.
Infotainment subscribes to that feed, caches the latest view, and evaluates
permissions for its own local clients. Both roles expose the same local API.

## Configuration

The cluster selects its telemetry source via `STARSHIP_VEHICLE_SOURCE`:

- `protostar` (default): reads COBS + CRC-16 ProtoStar 1.0 frames from `STARSHIP_PROTOSTAR_DEVICE` (raw 115200 8N1 serial/PTY).
- `vhal`: connects to `STARSHIP_VHAL_ENDPOINT` (a Unix socket path or `tcp://host:port`) speaking the length-prefixed AOSP VHAL bridge wire protocol (`starship_protocol::vhal_wire`). `VhalSource` uses a cancel-safe `VhalFrameReader` that preserves partial header and payload progress across `tokio::select!` cancellations, and tracks in-flight `SetValue` commands with a bounded queue (`MAX_PENDING_SETS = 8`, returning `busy` when full) plus periodic 100 ms reaping that finishes timed-out requests as `expired` (and clears pending requests as `unavailable` on source loss, reconfigure, or disconnect).

The local endpoint defaults to `$XDG_RUNTIME_DIR/vehicle.sock`.
Set `STARSHIP_VEHICLE_LOCAL_SOCKET` to use a different path.
Set `STARSHIP_VEHICLE_LOCAL_GROUP_ONLY=1` to bind it with mode `0660`.
In isolated launches, the service runs under its dedicated UID with GID `10006`
for vehicle clients. The socket directory is owned by the daemon, and clients
still need a grant for their own UID.
Set `STARSHIP_VEHICLE_BOARD_SOCKET` on both roles to enable the board link.
Values may be either a Unix socket path (bound with mode `0660`) or a
`tcp://host:port` endpoint (for example `tcp://10.42.0.1:9402`). The cluster
listens on that endpoint and infotainment connects (with automatic reconnect
and TCP keepalive enabled on TCP links). On one Linux host the Unix socket paths
can point to the same socket, and stale Unix sockets left behind by an abrupt
termination are automatically probed and removed if inactive; live sockets or
non-socket paths cause startup to fail safely. On separate boards, either use a
dedicated point-to-point network link directly with `tcp://...` or bridge two
local Unix endpoints with an authenticated transport that presents its
dedicated service UID on each side. Keep Unix socket directories under the
control of their service owners.

Set `STARSHIP_VEHICLE_POLICY` to a deployment-controlled JSON file. With no
policy, access is denied. This example shows a cluster policy.

```json
{
  "adapter_profile": "sim.basic",
  "local": {
    "10010": {
      "read": {
        "signals": ["vehicle.speed", "doors.ajar", "engine.rpm", "doors.ajar@row1_left"],
        "adapter_details": true
      }
    }
  },
  "board": {
    "uid": 10020,
    "grant": {
      "read": { "signals": ["vehicle.speed"] },
      "commands": ["set_cabin_temperature"]
    }
  }
}
```

- Local entries are keyed by the kernel-reported UID of the connecting process.
  Use distinct UIDs for consumers with different grants. Limit the production
  TTY to the cluster daemon's account through device permissions.
- The board UID identifies the expected socket peer. On the cluster, the board
  grant controls what may leave the cluster. On infotainment, it limits what
  that instance will import or forward. Its local policy further limits each
  app. Configure a board policy and socket together.
- An omitted `read` denies reads and subscriptions, and an omitted
  `commands` denies all commands. Adapter details are available to explicitly
  granted cluster clients. Exported state includes the connection and source
  flags and allowed signal names and values. The wire manifest stays in the
  cluster daemon.
- The [shared signal catalog](../starship-protocol/src/vehicle_signals.rs)
  includes the VHAL-modeled property catalog (`vehicle.speed`, `engine.rpm`,
  `doors.ajar`, `doors.locked`, `transmission.gear`, `fuel.level`,
  `ev.battery_level`, `hvac.temperature_set`, `lights.turn_signal`,
  `lights.hazard`, `tires.pressure`, `lights.headlights`) along with legacy v1
  aliases (`doors.driver.ajar`, `doors.driver.locked`). Policy `read.signals`
  entries accept legacy names (`"doors.driver.ajar"`), exact area-scoped grants
  (`"doors.ajar@row1_left"`), and property-wide grants matching all areas
  (`"doors.ajar"`, `"tires.pressure"`). Incompatible declarations are omitted,
  and invalid readings appear as unavailable.
  The optional cluster `adapter_profile` checks the declared profile for
  compatibility. Production device trust depends on provisioning the TTY/endpoint
  and adapter.
- `STARSHIP_VEHICLE_BENCH=1` grants the cluster daemon's own UID read access to
  all properties in `VehicleProperty::ALL` plus adapter details. The local
  development launcher and simulator smoke test use this mode because the bench
  applets share a Unix account. The Compose cluster uses the installed UID policy.
  Bench mode and a policy file are mutually exclusive.

## JSON interface

Each message is a 4-byte big-endian payload length followed by a UTF-8 JSON
object, up to 65,536 payload bytes. The envelope is
`{"version":1,"message":{...}}`. The
[shared Rust types](../starship-protocol/src/vehicle_ipc.rs) define the message
fields.

- `get_state` returns one filtered state. `subscribe` returns a full initial
  state, then sends full replacements when the view changes and a heartbeat
  every second. Use a new connection for each request. Each `State` carries both
  the flat `signals` map (preserving ProtoStar 1.0 legacy wire names where
  applicable) and a structured `properties` map keyed by canonical zoned name
  (containing `property_id`, `property`, `area_type`, `area_id`, `access`,
  `change_mode`, `unit`, and `reading`).
- A missing signal is outside the view or unsupported. A present signal with
  a null value is supported but has no current observation. A stale signal
  carries an explicit status. The feed has a three-second liveness timeout.
  Loss of the vehicle source clears readings while leaving the cluster feed
  connected. Loss of the feed clears infotainment's copy until a new snapshot
  arrives. Heartbeats leave individual readings as reported by the cluster.
- A caller with a known UID and insufficient permissions receives a denial.
  Connections without a configured peer UID close before processing requests.
- `command` carries an ID and a typed action. Infotainment checks the local
  app and its board grant before forwarding. The cluster independently
  checks its grant for the authenticated peer. The result carries the same
  ID. Authorized requests enter the cluster's eight-slot FIFO while the
  adapter source is ready. A full queue returns `busy`, and requests expire
  after 500 ms. Source loss, a session reset, or a disconnect clears the
  queue and returns `unavailable` for pending requests. Requests are never
  carried over into a new session. ProtoStar 1.0 defines only `HELLO` in the
  host-to-adapter direction, so requests dispatched to `ProtoStarSource` return
  `unsupported`. On `VhalSource`, `SetCabinTemperature` is dispatched as a VHAL
  `SetValue` for `HVAC_TEMPERATURE_SET` when `write_mode` is `enabled` and a
  writable area is advertised (bounded by `MAX_PENDING_SETS = 8` and reaped on
  expiry).

Run the two-role bench test with
`cargo build --locked -p starship-vehicled` followed by
`python3 scripts/test-vehicle-permissions.py` from the repository root.
