#![no_std]
#![forbid(unsafe_code)]
//! `#![no_std]` ProtoStar VIP (Vehicle Interface Processor) MCU firmware crate.
//!
//! Provides deterministic, zero-heap state machines and HAL traits for:
//! - [`power`]: Door-unlock / Body CAN wake from ~30 µA `STOP2`, cranking ride-through,
//!   false-wake cooldown, key-off flush hold-up, and Linux watchdog recovery reset.
//! - [`can_decoder`]: Raw 8-byte CAN frame decoding into VHAL [`protostar_types::VehicleProperty`]
//!   + [`protostar_types::AreaId`] observations and COBS + CRC-16 packet emission via
//!   [`protostar_types::AdapterSession`].
//! - [`safety_gate`]: `WriteMode::ListenOnly` enforcement, bounded ADAS actuation with
//!   driver-override latch, `<200 ms` OS-independent reverse camera mux (`rvc_mux_en`),
//!   and `<50 ms` safety chimes.

#[cfg(feature = "std")]
extern crate std;

pub mod can_decoder;
pub mod power;
pub mod safety_gate;

pub use protostar_types;

use can_decoder::{CanFrame, CanToProtoStarBridge, DecodedCanFrame};
use power::{PowerConfig, PowerInputs, PowerOutputs, PowerState, PowerSupervisor};
use protostar_types::{Error, WriteMode};
use safety_gate::{AdasBounds, SafetyGate, SafetyInputs, SafetyOutputs};

/// Combined output of a single [`VipController::tick`] step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VipTickOutputs {
    pub power: PowerOutputs,
    pub safety: SafetyOutputs,
}

/// Integrated VIP firmware controller composing power, CAN/ProtoStar, and safety subsystems.
#[derive(Clone, Debug)]
pub struct VipController {
    pub power: PowerSupervisor,
    pub bridge: CanToProtoStarBridge,
    pub safety: SafetyGate,
}

impl Default for VipController {
    fn default() -> Self {
        Self::new(PowerConfig::default(), WriteMode::ListenOnly, AdasBounds::default())
    }
}

impl VipController {
    pub const fn new(power_config: PowerConfig, write_mode: WriteMode, bounds: AdasBounds) -> Self {
        Self {
            power: PowerSupervisor::new(power_config),
            bridge: CanToProtoStarBridge::new(),
            safety: SafetyGate::new(write_mode, bounds),
        }
    }

    /// Feed UART/USB RX bytes from `starship-vehicled` and emit `MANIFEST` + `SOURCE_STATUS`
    /// into `tx_out` when `HELLO` completes.
    pub fn on_uart_rx(&mut self, rx: &[u8], tx_out: &mut [u8]) -> Result<Option<usize>, Error> {
        self.bridge.feed_rx(rx, tx_out)
    }

    /// Decode an incoming CAN frame, update cached vehicle state, and encode any
    /// ProtoStar `OBSERVATION` frames into `tx_out` if the session is active.
    pub fn on_can_frame(
        &mut self,
        frame: &CanFrame,
        tx_out: &mut [u8],
    ) -> Result<(DecodedCanFrame, usize), Error> {
        self.bridge.process_can_frame(frame, tx_out)
    }

    /// Advance both the power supervisor and hardware safety gate at `now_ms`.
    pub fn tick(&mut self, now_ms: u64, power_inputs: PowerInputs) -> VipTickOutputs {
        let prev_state = self.power.state();
        let power = self.power.step(now_ms, power_inputs);
        let next_state = self.power.state();

        // Drop ProtoStar session whenever Linux is powered off or reset.
        if prev_state != next_state
            && matches!(
                next_state,
                PowerState::DeepSleepStop2 | PowerState::WatchdogRecoveryReset
            )
        {
            self.bridge.reset_session();
        }

        let cache = self.bridge.cache();
        let safety = self.safety.evaluate(
            now_ms,
            SafetyInputs {
                gear: cache.gear,
                any_door_ajar: cache.any_door_ajar(),
                seatbelt_unbuckled: cache.safety_flags.seatbelt_unbuckled,
                vehicle_moving: cache.speed_kmh_x100 > 0,
                driver_brake_pressed: cache.safety_flags.driver_brake_pressed,
                driver_steering_override: cache.safety_flags.driver_steering_override,
            },
        );

        VipTickOutputs { power, safety }
    }
}
