# ProtoStar VIP (Vehicle Interface Processor) MCU Firmware

`#![no_std]` Rust firmware crate for the always-on automotive Vehicle Interface Processor (VIP) MCU (`STM32U5` / `STM32H7` / `RP2350`), separated from the host workspace `Cargo.toml` so cross-compilation to Cortex-M does not affect `x86_64` host builds.

## Architecture Overview

1. **Power & Wake Supervisor (`src/power.rs`)**
   - **`DeepSleepStop2` (~30 µA):** Main Linux SBCs are completely powered off (`buck_boost_en = false`, CAN transceiver `STB` high).
   - **`PreBootWake`:** Body CAN `RXD` or door-unlock GPIO IRQ wakes the MCU, asserts `buck_boost_en`, and starts Linux cold boot (~3–5 s) while caching initial CAN signals in RAM.
   - **`FalseWakeCooldown`:** If `IGN`/`ACC` stays LOW and CAN goes quiet (~90 s default), signals Linux clean shutdown, drops `buck_boost_en`, and returns to `STOP2`.
   - **`CrankingRideThrough`:** Rides through 6–9 V starter cranking dips (`<= 9.5 V` default) while `IGN` or `ACC` is active without tripping brownout or watchdog resets.
   - **`KeyOffHoldUp`:** Holds `buck_boost_en` high for 15–30 s (`20 s` default) after `IGN`/`ACC` drops so Linux flushes logs and unmounts cleanly. Key-off (`!ign_on && !acc_on`) takes precedence over low-voltage cranking ride-through in both `Running` and `CrankingRideThrough`, so a `<= 9.5 V` key-off always transitions `KeyOffHoldUp -> DeepSleepStop2`.
   - **`WatchdogRecoveryReset`:** Power-cycles the Linux rail (`500 ms` pulse) if the `starship-vehicled` heartbeat times out.

2. **CAN-to-VHAL Decoder & ProtoStar 1.0 Bridge (`src/can_decoder.rs`)**
   - Decodes raw 8-byte CAN frames (`vip.dbc.v1` example DBC profile: `0x100` powertrain, `0x200` body/doors) into `protostar_types::vhal::VehicleProperty` + `AreaId` observations (`PerfVehicleSpeed`, `EngineRpm`, `GearSelection`, `DoorPos`, `DoorLock`).
   - Declares all 13 manifest signal definitions (`1..=13`) in `vip_profile::SIGNALS`: speed (`1`), driver door ajar (`2`), RPM (`3`), driver door locked (`4`), transmission gear (`5`), passenger/rear-left/rear-right/hood/trunk doors ajar (`6..=10`), and passenger/rear-left/rear-right cabin locks (`11..=13`).
   - Emits COBS + CRC-16 frames via `protostar_types::AdapterSession` with zero heap allocation.

3. **Hardware Safety Gate & Instant Chimes (`src/safety_gate.rs`)**
   - Enforces `WriteMode::ListenOnly` by default.
   - If future ADAS actuation is enabled (`WriteMode::Enabled`), enforces hard physical bounds (`±3.0 Nm` steering torque, `+2.0 m/s²` accel, `-4.5 m/s²` decel) and latched driver-override disengage on brake or steering touch.
   - Asserts `rvc_mux_en` in **<200 ms** on Reverse gear and drives **<50 ms** safety chimes (`AdasDisengage`, `Reverse`, `Seatbelt`, `DoorAjar`) completely independent of Linux boot state.

## Host Verification

```bash
# Run host unit & integration tests
cargo test --manifest-path firmware/protostar-vip/Cargo.toml

# Verify pure #![no_std] compilation (no std feature)
cargo check --manifest-path firmware/protostar-vip/Cargo.toml --no-default-features

# Run the Embassy task wiring sketch
cargo run --manifest-path firmware/protostar-vip/Cargo.toml --example embassy_stm32_sketch
```

## Cortex-M Cross-Compilation Notes

When deploying to hardware with `embassy-stm32` or `embassy-rp`:

- **Target triples:**
  - STM32H7 (`Cortex-M7`): `thumbv7em-none-eabihf`
  - STM32U5 / RP2350 (`Cortex-M33`): `thumbv8m.main-none-eabihf`
- **`.cargo/config.toml` (board binary crate):**
  ```toml
  [build]
  target = "thumbv8m.main-none-eabihf"

  [target.thumbv8m.main-none-eabihf]
  runner = "probe-rs run --chip STM32U575RITx"
  rustflags = ["-C", "link-arg=-Tlink.x"]
  ```
- **`memory.x` (example STM32U575 2 MB Flash / 768 KB SRAM):**
  ```ld
  MEMORY
  {
    FLASH : ORIGIN = 0x08000000, LENGTH = 2048K
    RAM   : ORIGIN = 0x20000000, LENGTH = 768K
  }
  ```
- See `examples/embassy_stm32_sketch.rs` for the `PowerHardware` and `SafetyHardware` trait wiring.
