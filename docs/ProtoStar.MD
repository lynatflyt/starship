# ProtoStar 1.0 Wire Specification

ProtoStar carries normalized vehicle observations from a vehicle-specific adapter to Starship's cluster computer. The adapter decodes the vehicle's messages. `starship-vehicled` owns the cluster's current view of vehicle state, including freshness and disconnect handling. The cluster UI reads that state from `vehicled`.

**ProtoStar 1.0** uses binary serial packets. The manifest is a JSON payload sent once at the start of each session.

## Scope and conformance

This is the wire contract for a v1 host and adapter. **Must** marks a requirement and **should** marks a recommendation. The host opens a raw 115200 8N1 TTY. Adapter identity, signal declarations, and capabilities are sent as a JSON manifest. Observations and link messages use binary payloads. `HELLO` is the only host-to-adapter message defined in v1. The `commands` manifest field advertises metadata for future use.

For Rust-based vehicle adapter firmware and host tools, [`crates/protostar-types`](../crates/protostar-types/README.md) provides a `#![no_std]` crate with zero external runtime dependencies containing castable canonical signal types, manifest serialization, COBS/CRC-16 framing, and `AdapterSession` glue.

## Serial protocol

### Frame layout

The protocol uses the same byte stream over a raw pseudo-terminal in the bench test and a raw USB serial device on hardware. Each packet on the wire is `COBS(kind | sequence | payload | CRC-16) | 0x00`. COBS reserves zero for the delimiter so the receiver can find the next packet boundary after a partial read or a corrupt packet. The decoded frame must contain at least the five header and CRC bytes. The delimiter supplies the packet boundary.

| Field | Size | Contents |
| --- | --- | --- |
| `kind` | 1 byte | Message type from the table below. |
| `sequence` | 2 bytes | Unsigned counter for adapter-to-host packets. |
| `payload` | By message type | At most 4,096 bytes for the manifest. All other payloads have a fixed size for their message or signal type. |
| `CRC-16` | 2 bytes | CRC-16/IBM-3740 over the decoded kind, sequence, and payload. Use polynomial `0x1021`, initial value `0xFFFF`, no reflection, and final XOR `0x0000`. Its check value for ASCII `123456789` is `0x29B1`. |

All multibyte integers, including the CRC, must be little-endian. Receivers must ignore empty records and reject packets that exceed 4,118 encoded bytes before the delimiter or 4,101 bytes after decoding. An oversize packet must be discarded through the next delimiter. The manifest uses the same COBS framing and CRC, with UTF-8 JSON as its payload.

[COBS framing](https://www.stuartcheshire.org/papers/COBSforSIGCOMM/) ·
[CRC parameters](https://specification.opencyphal.org/Cyphal_Specification.pdf)

| Kind | Sender | Payload |
| --- | --- | --- |
| `0x01 HELLO` | `vehicled` | Empty. Sequence is zero. Requests a new session and a manifest. |
| `0x02 MANIFEST` | Adapter | JSON manifest. Sequence is zero. |
| `0x03 OBSERVATION` | Adapter | A `u16` signal ID and one value in the encoding declared for that ID. |
| `0x04 HEARTBEAT` | Adapter | Empty. Keeps the session alive during idle periods. |
| `0x05 SOURCE_STATUS` | Adapter | One byte. `0` means source continuity unavailable. `1` means ready to send valid observations. |

### Session and continuity

1. When opening the TTY, `vehicled` sends a delimiter followed by a
   `HELLO` packet. This gives firmware an explicit start signal and lets the
   same adapter serve a host that joins late or restarts. `HELLO` affects
   only the adapter session. It never transmits onto vehicle CAN.
2. The adapter discards queued observations from the previous session and
   sends a delimiter followed by `MANIFEST` with sequence zero. The leading
   delimiter lets the host discard an unfinished packet from the previous
   session. The adapter must send `SOURCE_STATUS` with sequence one next.
   Each subsequent adapter packet increments the sequence modulo 65,536,
   including heartbeats and source status changes. When the source is ready,
   send initial observations for values that are known and still valid.
3. Periodic signals send fresh observations even when their values are
   unchanged. Change-only signals send their known initial observation and
   later changes. A heartbeat every second during idle periods is sufficient
   for a 3-second link timeout. Heartbeats never refresh individual signals.
4. If the adapter detects a CAN receive overrun or another break in source
   continuity, send `SOURCE_STATUS = 0`. `vehicled` keeps the manifest and
   clears the readings. Once the source is usable again, send
   `SOURCE_STATUS = 1` and publish fresh observations. A ready source
   may still have individual signals awaiting their first valid observation.

### Receiver validation and recovery

In an active session, the host must reject invalid COBS or CRC, oversized packets, unexpected sequence numbers, unknown message kinds, invalid payload lengths or values, undeclared signal IDs, and observations received while the vehicle source is unavailable. The packet must not modify telemetry. The host must clear the active manifest and readings, send a new `HELLO`, and accept fresh state only after a valid sequence-zero manifest and initial source status. The host may keep the TTY open during this process.

While waiting for a manifest, the host ignores residual traffic and invalid manifests. It retries `HELLO` after three seconds without accepting a manifest. In an active session, three seconds without a valid adapter packet triggers recovery. A timeout does not supply a framing boundary. If a partial or oversized record remains, discard through the next delimiter. If the TTY closes or returns an I/O error, the host must clear session state and reopen the device before sending another `HELLO`. Starship retries opening it every 250 ms.

The host's initial delimiter and complete `HELLO` are `00 02 01 01 03 AC FB 00`.

The MCU only needs to recognize a fixed-size `HELLO` on receive. Firmware can generate the manifest from the vehicle profile at build time and store the complete sequence-zero packet in flash. The steady-state sender uses small, bounded buffers and never parses or generates JSON.

### Signal dictionary and example packets

Set `protocol_version` to the exact string `"1.0"`. The manifest also requires `adapter.name`, `adapter.profile`, `adapter.firmware_version`, and a `write_mode` of `listen_only` or `enabled`. Use `listen_only` for telemetry-only firmware. `commands` is optional metadata and defaults to an empty object. Each entry in `signals` requires a nonzero numeric `id`, a logical `type`, and a wire `encoding`. IDs are unique within the manifest and stable within a vehicle profile. For integer encodings, `scale` defaults to 1 and maps wire integers to engineering units as `value = raw × scale`. The `boolean` type uses `bool` (one byte, exactly `0` or `1`) and omits `scale`. The `integer` and `number` types use `u16`, `i16`, `u32`, or `i32` (two's complement for signed values). The `integer` type uses scale 1. A `number` scale must be finite and positive. `unit` is optional metadata. If present, `stale_after_ms` must be a positive `u32` in milliseconds. Set it for periodic readings and omit it for change-only signals. The manifest determines the exact value width, so each observation carries only the ID and value. The decoded and scaled number must be finite.

The Rust receiver in [`protostar.rs`](../crates/starship-protocol/src/protostar.rs) checks the frame and CRC, then decodes each value from the manifest's encoding using explicit little-endian reads. `vehicled` validates the message in its session before updating the cluster snapshot.

### Canonical vehicle signals and VHAL property/area taxonomy

Starship adopts an Android VHAL-inspired **Property + Area + Access + ChangeMode** data model in pure `#![no_std]` Rust ([`protostar-types::vhal`](../crates/protostar-types/src/vhal.rs)) with zero Binder/AIDL coupling, while preserving 100% wire backward compatibility with ProtoStar 1.0 dot names.

Every canonical reading is addressed by a `PropertyKey { property: VehicleProperty, area_id: u32 }` paired with static `PropertySpec` metadata (`area_type`, `access`, `change_mode`, `unit`, `requires_freshness`) and standard AOSP numeric property IDs and area bitmasks (`VehicleAreaDoor`, `VehicleAreaSeat` — also shared by `Hvac` zones — `VehicleAreaWindow`, `VehicleAreaWheel`, `VehicleAreaMirror`).

| Property (`VehicleProperty`) | AOSP ID | Canonical name | Legacy v1 alias | Area type | Value / Unit | Access | Change mode |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `PerfVehicleSpeed` | `0x11600207` | `vehicle.speed` | `vehicle.speed` | `global` (`0`) | Nonnegative number (`km/h`), freshness required | `read` | `continuous` |
| `EngineRpm` | `0x11600305` | `engine.rpm` | `engine.rpm` | `global` (`0`) | Nonnegative integer (`rpm`), freshness required | `read` | `continuous` |
| `DoorPos` | `0x16400B00` | `doors.ajar@<area>` | `doors.driver.ajar` (`row1_left`) | `door` (`0x1`, `0x4`, `0x10`, `0x40`, `0x10000000` hood, `0x20000000` rear) | Boolean (`true` = ajar), no unit | `read` | `on_change` |
| `DoorLock` | `0x16200B02` | `doors.locked@<area>` | `doors.driver.locked` (`row1_left`) | `door` | Boolean (`true` = locked), no unit | `read_write` | `on_change` |
| `GearSelection` | `0x11400400` | `transmission.gear` | — | `global` | Integer (`VehicleGear` bitmask: Park `0x4`, Reverse `0x2`, Neutral `0x1`, Drive `0x8`, ...) | `read` | `on_change` |
| `FuelLevel` | `0x11600307` | `fuel.level` | — | `global` | Number `0..=100` (`%`), freshness required | `read` | `continuous` |
| `EvBatteryLevel` | `0x11600309` | `ev.battery_level` | — | `global` | Number `0..=100` (`%`), freshness required | `read` | `continuous` |
| `HvacTemperatureSet` | `0x15600503` | `hvac.temperature_set@<area>` | — | `hvac` (`Seat` bitmasks e.g. `row1_left`, `row1_right`) | Number (`°C`) | `read_write` | `on_change` |
| `TurnSignalState` | `0x11400408` | `lights.turn_signal` | — | `global` | Integer (`0` none, `1` right, `2` left, `3` both) | `read` | `on_change` |
| `HazardLightsState` | `0x11400E03` | `lights.hazard` | — | `global` | Boolean, no unit | `read` | `on_change` |
| `TirePressure` | `0x17600309` | `tires.pressure@<area>` | — | `wheel` (`front_left` `0x1`, `front_right` `0x2`, `rear_left` `0x4`, `rear_right` `0x8`) | Nonnegative number (`kPa`), freshness required | `read` | `continuous` |
| `HeadlightsState` | `0x11400E00` | `lights.headlights` | — | `global` | Integer (`0` off, `1` on, `2` DRL) | `read` | `on_change` |

Bidirectional mapping ensures existing ProtoStar 1.0 firmware and UIs require zero changes:

- `doors.driver.ajar` ↔ `(VehicleProperty::DoorPos, area::DOOR_ROW_1_LEFT)` (`doors.ajar@row1_left`)
- `doors.driver.locked` ↔ `(VehicleProperty::DoorLock, area::DOOR_ROW_1_LEFT)` (`doors.locked@row1_left`)
- Zoned readings use `<property>@<area>` syntax (e.g. `doors.ajar@row1_right`, `tires.pressure@front_left`, `hvac.temperature_set@row1_left`, or hex bitmasks like `doors.locked@0x5`).
- Local IPC `vehicle_ipc::State` preserves the flat `signals` map (using v1 legacy names where applicable) and also populates a structured `properties` map containing `property_id`, `property`, `area_type`, `area_id`, `access`, `change_mode`, `unit`, and `reading`.
- `starship-vehicled` policy grants (`policy.rs`) accept both legacy names (`"doors.driver.ajar"`), exact area grants (`"doors.ajar@row1_left"`), and property-wide grants matching all areas (`"doors.ajar"`, `"tires.pressure"`).

Starship checks both the manifest declaration and the decoded reading against the [shared signal catalog](../crates/starship-protocol/src/vehicle_signals.rs) before publishing it to subscribers. A declaration with incompatible semantics is omitted from the vehicle state view. An invalid reading for a compatible declaration is shown as unavailable. Freshness is tracked from valid observations only.

Example manifest payload, expanded for readability:

```json
{
  "protocol_version": "1.0",
  "adapter": {
    "name": "ProtoStar Bench Simulator",
    "profile": "sim.basic",
    "firmware_version": "0.1.0"
  },
  "write_mode": "listen_only",
  "signals": {
    "vehicle.speed": {
      "id": 1,
      "type": "number",
      "encoding": "u16",
      "scale": 0.01,
      "unit": "km/h",
      "stale_after_ms": 750
    },
    "doors.driver.ajar": {
      "id": 2,
      "type": "boolean",
      "encoding": "bool"
    },
    "engine.rpm": {
      "id": 3,
      "type": "integer",
      "encoding": "u16",
      "unit": "rpm",
      "stale_after_ms": 750
    },
    "doors.driver.locked": {
      "id": 4,
      "type": "boolean",
      "encoding": "bool"
    }
  },
  "commands": {}
}
```

| Observation | Decoded bytes including CRC | Wire bytes including delimiter |
| --- | --- | --- |
| Speed 27.00 km/h, sequence 2 | `03 02 00 01 00 8C 0A 07 2B` | `03 03 02 02 01 05 8C 0A 07 2B 00` |
| Driver door open, sequence 3 | `03 03 00 02 00 01 63 50` | `03 03 03 02 02 04 01 63 50 00` |

Use one signal per packet initially. Decode only the CAN traffic the vehicle profile cares about, and publish normalized signals at the cadence `vehicled` needs. Measure record rates and queue depth on representative bursts before introducing batching.

### Simulator acceptance

The bench (`crates/protostar-bench`) and headless simulator (`scripts/protostar-sim.py`) provide a raw PTY endpoint (or `--connect-socket` for QEMU), wait for `HELLO`, and emit these same bytes. Point the same `vehicled` serial receiver at the PTY in the bench test and at the USB TTY on hardware. Exercise initial state, unchanged periodic samples, change-only updates, partial reads, CRC errors, invalid typed payloads, oversized packets, sequence gaps, source loss, and reconnect. Raw CAN replay into the vehicle decoder is a separate test of MCU headroom.

## Implementing an adapter

1. **Translate your source.** Keep vehicle-specific bus selection, message IDs, bit layouts, scaling, and validity checks in the vehicle profile. With [`protostar-types`](../crates/protostar-types/README.md), decode your CAN frames and cast/construct `VehicleSpeed`, `EngineRpm`, `DriverDoorAjar`, or `DriverDoorLocked` directly into `AdapterSession` using your manifest signal IDs. For bench development, use controlled synthetic inputs or recorded observations.
2. **Declare what you can observe.** Build the manifest from supported signals, assign the correct freshness rules, and start in `listen_only`. Avoid default values for measurements you have yet to observe.
3. **Start each session with a manifest.** Once connected, send initial observations that you can stand behind. For an already-open door, send `true` if the source provides that state. If the source only reports changes and you have no valid initial observation, wait for one.
4. **Keep the session and the observations fresh.** Publish periodic measurements at their intended cadence and forward changes to event-driven signals. Send heartbeats while there is no telemetry. Report source continuity loss with `SOURCE_STATUS = 0` so the host invalidates readings.
5. **Test through the cluster.** Start Starship before the adapter exists. Then connect, confirm the manifest and initial readings, change the door and speed, pause speed while keeping the link alive, and detach and reconnect. The cluster should remain running throughout.

The interactive Qt 6 bench is [`protostar-bench`](../crates/protostar-bench/src/main.rs), which emits the `sim.vhal` profile (24 VHAL signals: wire IDs `1..=4` identical to `sim.basic` for backward compatibility, plus `5..=24` for the extended property + area catalog) organized across 5 control tabs (**Drive**, **Doors**, **Warnings**, **Climate & Tires**, and **Link & Faults**). The headless/scripted simulator is [the host simulator](../scripts/protostar-sim.py). Its control socket stays on the host. Its `set` commands change simulated inputs and are separate from the ProtoStar wire protocol.

For an always-on `#![no_std]` Cortex-M reference adapter with CAN-to-VHAL decoding, power/wake supervision, and hardware safety gating, see [`firmware/protostar-vip/README.md`](../firmware/protostar-vip/README.md).

After building the workspace binaries with `cargo build --locked --workspace`, run `./scripts/test-protostar.sh` on Linux with Python 3, Weston, and the headless GL backend and kiosk shell. For the container test path, see [Attach the host-side ProtoStar simulator](../README.md#attach-the-host-side-protostar-simulator).

## Pluggable `VehicleSource` backends in `starship-vehicled`

`starship-vehicled` decouples transport ingestion from state tracking, freshness expiration, and policy projection via the [`VehicleSource`](../crates/starship-vehicled/src/source.rs) trait. Each backend emits normalized `SourceEvent`s (`Connected`, `SourceStatus`, `Observation`, `ClearObservation`, `Disconnected`) into the shared cluster state tracker:

- **`ProtoStarSource`** (`STARSHIP_VEHICLE_SOURCE=protostar`, default): reads COBS + CRC-16 frames from `STARSHIP_PROTOSTAR_DEVICE` (raw 115200 8N1 serial/PTY), enforces sequence continuity and `HELLO` resync recovery, and supports both ProtoStar 1.0 legacy signal names and zoned VHAL property names.
- **`VhalSource`** (`STARSHIP_VEHICLE_SOURCE=vhal`): connects to `STARSHIP_VHAL_ENDPOINT` (Unix socket path or `tcp://<addr>:<port>`) speaking the length-prefixed AOSP VHAL bridge wire protocol ([`vhal_wire.rs`](../crates/starship-protocol/src/vhal_wire.rs), modeled on [`proto/vhal_vehicle.proto`](../crates/starship-protocol/proto/vhal_vehicle.proto)). It uses a cancel-safe `VhalFrameReader` (preserving partial header/payload progress across `tokio::select!` cancellations), ingests AOSP `VehiclePropConfig` and `VehiclePropValue` events (including automatic `m/s` → `km/h` conversion for `PERF_VEHICLE_SPEED` when advertised in `m/s`), preserves `SOURCE_STATUS` continuity and `stale_after_ms` freshness tracking, and dispatches writable property commands such as `HVAC_TEMPERATURE_SET` when `write_mode` is `enabled`, with bounded in-flight tracking (`MAX_PENDING_SETS = 8`) and periodic expiry reaping.

## What Starship does with the data

Cluster `vehicled` maintains an in-memory snapshot. The cluster UI reads an authorized view over a local Unix socket. Infotainment `vehicled` can subscribe to a separately authorized export from the cluster and serve views of that export to its own local clients. See the [Starship vehicle service](../crates/starship-vehicled/README.md) for the host-side service and permissions.

- **Unsupported** means the connected manifest omits the signal.
- **Unknown** means the signal is declared and has no valid initial observation in this session.
- **Current** means a value has been observed and is still valid. A repeated observation renews its timestamp even if the value stays the same.
- **Stale** means the last observation exceeded its declared timeout. `vehicled` measures elapsed time from receipt on the cluster.
- **Disconnected** means there is no accepted manifest and the receiver has cleared all session readings.

The cluster UI displays adapter identity, version, write mode, supported signals, vehicle speed, engine RPM, and the driver's door and lock status. Restarting the UI while `vehicled` remains up preserves its view of current readings. Restarting `vehicled` clears them and starts again from the next adapter session.

## Production expectations

- **Keep the adapter thin.** The adapter owns vehicle-specific decoding and any short-lived state needed for that decoding. The cluster's `vehicled` process owns the current normalized view and provides snapshots and updates to consumers. Infotainment receives only the state the cluster chooses to publish. The Starship JSON interface supports a Unix socket for same-host testing and can sit behind a separately authenticated board-to-board transport.
- **Keep the message contract independent of attachment.** The bench adapter is an external host process connected through a PTY. `vehicled` opens `STARSHIP_PROTOSTAR_DEVICE` as raw 115200 8N1 serial. A physical USB serial adapter must carry the same packets. USB discovery and hardware hot-plug still need testing.
- **Default to listen-only.** Future active diagnostic reads and vehicle-setting changes need separate permissions. Declare each supported action in the manifest, have the adapter firmware enforce its permissions, and let Starship explain when a control is unavailable. In listen-only mode the firmware remains passive on the vehicle bus.
- **Confirm changes from observations.** A future command response should say whether the adapter accepted a request. The UI should show the new state only after a fresh observation confirms it. Request IDs, results, and confirmation timeouts still need to be specified.
- **Preserve uncertainty.** A live adapter connection and a valid vehicle reading are separate facts. Production firmware must detect vehicle-source continuity loss and report it promptly with `SOURCE_STATUS`.

The `#![no_std]` wire and signal crate is [`protostar-types`](../crates/protostar-types/src/lib.rs). The Starship-side decoder lives in [`protostar.rs`](../crates/starship-protocol/src/protostar.rs), and the receiver is [`starship-vehicled`](../crates/starship-vehicled/src/main.rs).
