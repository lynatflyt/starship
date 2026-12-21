# ProtoStar Types (`protostar-types`)

`#![no_std]` ProtoStar 1.0 wire types, canonical vehicle signals, and adapter session glue.

Designed for microcontroller adapters translating vehicle bus messages (CAN, LIN, etc.) into ProtoStar 1.0 frames without heap allocation.

## Features

- Zero default dependencies (`core` only, `#![no_std]`, `#![forbid(unsafe_code)]`)
- Typed canonical signals (`VehicleSpeed`, `EngineRpm`, `DriverDoorAjar`, `DriverDoorLocked`) with `From` / `TryFrom` conversions, `SignalBinding<T>` compile-time signal bindings, and the built-in `sim_basic` manifest profile
- `#![no_std]` Android VHAL-inspired `vhal` module (`VehicleProperty`, `VehicleAreaType`, `area`, `AccessMode`, `ChangeMode`, `PropertySpec`, `PropertyKey`, `PropertySelector`, `AreaId`, `VehicleGear`, `VehicleTurnSignal`, `VehicleLightState`) with zero Binder/AIDL coupling and bidirectional mapping to ProtoStar 1.0 canonical signals
- `AdapterSession` state machine (`HELLO` detection, sequence tracking, zero-alloc `ManifestDef` serialization, COBS + CRC-16/IBM-3740 framing)
- Optional `alloc` and `std` features (`std` enables `PropertyKey::zoned_name` / `wire_name` and `std::error::Error`)

## Microcontroller usage example

```rust,no_run
use protostar_types::{
    adapter::AdapterSession,
    signals::{sim_basic, DriverDoorAjar, EngineRpm, SourceStatus, VehicleSpeed},
    MAX_PACKET,
};

let mut session = AdapterSession::new();
let mut tx = [0u8; MAX_PACKET];

// Inside UART / USB-CDC RX handler:
if session.feed_rx(&[0x00, 0x02, 0x01, 0x01, 0x03, 0xAC, 0xFB, 0x00]) {
    let n = session
        .begin_session_from_def(&sim_basic::MANIFEST, SourceStatus::READY, &mut tx)
        .unwrap();
    // write &tx[..n] to UART/USB TX
    let _ = n;
}

// Convert car telemetry into canonical ProtoStar types and send:
let speed = VehicleSpeed::try_from(42.5_f32).unwrap();
let n = session.encode_signal(&sim_basic::SPEED, speed, &mut tx).unwrap();
let _ = n;

let rpm = EngineRpm::from(2400_u16);
let _ = session.encode_signal(&sim_basic::RPM, rpm, &mut tx).unwrap();
let _ = session.encode_signal(&sim_basic::DOOR, DriverDoorAjar::CLOSED, &mut tx).unwrap();
```
