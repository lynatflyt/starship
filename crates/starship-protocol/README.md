# Starship Protocol (`starship-protocol`)

Shared wire types for the ProtoStar serial transport and the vehicle service.

[`vehicle_signals.rs`](src/vehicle_signals.rs) defines the canonical signal
names, manifest requirements, and typed values. `VehicleSignal` wraps
subsystem enums for chassis, engine, and security. Adapter profiles map
vehicle-specific readings to the canonical names. Subscribers can use
`State::reading` to access typed values from the existing state messages.

See [ProtoStar.MD](../../ProtoStar.MD) for the 1.0 binary packet format, manifest,
session recovery, and adapter implementation guide. The
[vehicle service](../starship-vehicled/README.md) serves filtered state through
the versioned JSON messages in [`vehicle_ipc.rs`](src/vehicle_ipc.rs).
