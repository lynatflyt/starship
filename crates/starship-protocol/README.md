# Starship Protocol (`starship-protocol`)

Shared wire types for Starship's vehicle, app broker, cluster widget, phone connectivity, and location services.

- **Vehicle (`protostar.rs`, `vehicle_signals.rs`, `vehicle_ipc.rs`)** — ProtoStar 1.0 serial transport, canonical vehicle signal catalog, and versioned JSON IPC served by [`starship-vehicled`](../starship-vehicled/README.md). See [docs/ProtoStar.MD](../../docs/ProtoStar.MD).
- **App Sandbox & Widgets (`app_manifest.rs`, `app_broker.rs`, `widget_ipc.rs`)** — Containerized app capability manifests, `AppBroker` negotiation over `SOCK_SEQPACKET`, and sandboxed cluster widget relay frames.
- **Phone, Companion & Location (`phone_ipc.rs`, `location_ipc.rs`, `ancs.rs`, `nmea.rs`, `companion_proto.rs`)** — Local IPC for [`starship-phoned`](../starship-phoned/README.md) plus real Apple ANCS / BLE BAS / BLE CTS binary codecs, NMEA 0183 (`GGA`/`RMC`) parsers & encoders, and `usbmuxd` v1 binary/plist + Starship iOS Companion framing. See [docs/CONNECTIVITY.md](../../docs/CONNECTIVITY.md).
