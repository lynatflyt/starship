# Starship API Examples (`starship-api-examples`)

Infotainment (`MainContent`) developer showcase demonstrating Starship's containerized app model, mandatory-reason capability manifests, broker-mediated userland APIs, and **zero-untrusted-code Cluster Widgets** (Native Cards & Bounded Frame Streams).

## App Manifest (`manifest.json`)

Every containerized Starship app ships a `manifest.json` validated by `starshipd` before launch. Each entry under `capabilities` MUST declare a non-empty `reason` string explaining why the app needs that resource; `starshipd` surfaces these approved capability reasons to the app in `BrokerEvent::Welcome` and displays them on the **Sandbox & Audio** page.

`org.starship.examples` declares only the capabilities it uses (`ui.main`, `gpu.render`, `cluster.widget`, `vehicle.read:*`, `vehicle.command:set_cabin_temperature`, `audio.playback:media`, `audio.playback:navigation`, `phone.state`, `location.read`, `companion.auth`, `navigation.handoff`) and intentionally omits `drm.widevine` so developers can verify fail-closed `NotDeclaredInManifest` broker enforcement live.

## Included API Modules

1. **Sandbox & Audio Focus (`app_sandbox` / `app_broker`)**
   - Uses `WAYLAND_SOCKET` (FD `3`) for compositor isolation and `STARSHIP_BROKER_FD` (FD `4`, `SOCK_SEQPACKET`) for capability negotiation with `starshipd`'s `AppBroker` (no ambient host sockets).
   - Displays the app identity, active `RuntimeBackend` (`libcontainer` or `host-sandbox` fallback), lifecycle state, and declared capabilities + mandatory `reason` strings.
   - Demonstrates exclusive `AudioPlayback` lease acquisition (`media` and `navigation`), coordinated `FocusRevoking` checkpoint flushes (`AckRevoke` toggle + 500ms deadline behavior), `CapabilityRevoked`, and probing an undeclared `MediaCdm` (`drm.widevine`) capability.

2. **Cluster Widget API (`cluster_widget` / `widget_ipc`) — Zero Untrusted Code**
   - Cluster never receives or executes ELF binaries from Infotainment.
   - When running under `starshipd`, requests `BrokerCapability::ClusterWidget` over `STARSHIP_BROKER_FD` and receives the host relay socket via `SCM_RIGHTS` (falling back to `STARSHIP_WIDGET_HOST_SOCKET` only in standalone preview mode).
   - **Mode A (`StructuredCard`)**: Negotiates `WidgetPayloadMode::StructuredCard` and pushes validated `TurnByTurn`, `NowPlaying`, and `StatusCard` payloads rendered by trusted QML templates (`textFormat: Text.PlainText`) inside `starship-shell`.
   - **Mode B (`FrameStream`)**: Requests `FrameFormat::Jpeg` up to `MAX_FRAME_WIDTH×MAX_FRAME_HEIGHT` (`2048×1536`) / `MAX_FRAME_FPS` (`30`), which Cluster negotiates down to its authoritative `SlotGeometry` (physical/DPR-scaled dimensions, format, `max_fps`, and credit window). Adapts dynamically to `HostEvent::Reconfigure` and respects `FrameAck` credit backpressure, skipping stale frames when credits are full.
   - Includes the live **Mode B · Stream Content & Framerate Test** panel with selectable scenes (`FPS Sweep`, `Radar`, `Highway`, `Color Wave`), target framerates (`5`/`15`/`24`/`30 fps`), accent palette (`Cyan`, `Green`, `Amber`, `Rose`), JPEG quality (`Q60`/`Q82`/`Q92`), and live rolling `Ack FPS`, frame size (`KiB`), and backpressure `drop` counters.
   - Includes heartbeat lease controls (`Auto-HB` toggle) to demonstrate automatic fade-to-idle when a lease expires.

3. **Vehicle Data API (`vehicle_data` / `vehicle_ipc`)**
   - When running under `starshipd`, requests `BrokerCapability::Vehicle` per query/subscription/command over `STARSHIP_BROKER_FD` and receives a broker-proxied socket via `SCM_RIGHTS` (filtered by the manifest's `vehicle.read:*` / `vehicle.command:*` grants; falling back to `STARSHIP_VEHICLE_LOCAL_SOCKET` in standalone mode).
   - Demonstrates `Request::GetState`, `Request::Subscribe`, and `Request::Command` (`Action::SetCabinTemperature`), displaying policy-projected signals, freshness (`current` / `stale` / `null` / omitted), and authorization errors.

4. **Phone & Location API (`phone_connectivity` / `phone_ipc` + `location_ipc`)**
   - Requests `BrokerCapability::Phone`, `BrokerCapability::CompanionAuth`, and `BrokerCapability::Location` over `STARSHIP_BROKER_FD` (falling back to `STARSHIP_PHONE_LOCAL_SOCKET` / `STARSHIP_LOCATION_LOCAL_SOCKET` in standalone preview mode).
   - Displays live wired + Bluetooth iPhone transport status, BLE BAS battery & CTS clock, Apple ANCS notifications with positive/dismiss actions, AVRCP media playback controls, first-party Starship Maps navigation handoffs (`org.starship.maps`), app-scoped `companion.auth` OAuth token handoffs, and NMEA 0183 GNSS telemetry.
   - Drive live simulated events externally during local desktop development with `make local-infotainment-iphone` and the [`iphone-sim`](../iphone-sim/README.md) CLI.

## Expanding with New APIs

1. Declare any required capability and its `reason` in `manifest.json`.
2. Add a new module under `src/examples/<api_name>.rs` using `AppSandboxModule::request_capability(...)` when `STARSHIP_BROKER_FD` is active.
3. Add its state struct to `ApiExamplesSnapshot` and its command variant to `ExampleCommand` in `src/examples/mod.rs`.
4. Register its metadata entry in `ExamplesEngine::snapshot_json()` and add its page view in `qml/api_examples.qml`.
