//! Hardware Safety Gate, <200 ms Reverse Camera Mux, and <50 ms Safety Chimes.
//!
//! Enforces [`WriteMode::ListenOnly`] by default. When ADAS actuation is explicitly
//! enabled, enforces hard physical torque/accel/decel bounds and instant latched
//! driver-override disengage on brake or steering-wheel touch.

use protostar_types::{VehicleGear, WriteMode};

/// Hard physical bounds for future ADAS actuation commands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AdasBounds {
    pub max_steering_torque_nm: f32,
    pub max_accel_mps2: f32,
    pub max_decel_mps2: f32,
}

impl Default for AdasBounds {
    fn default() -> Self {
        Self {
            max_steering_torque_nm: 3.0,
            max_accel_mps2: 2.0,
            max_decel_mps2: 4.5,
        }
    }
}

/// Requested ADAS longitudinal/lateral actuation command.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AdasActuationRequest {
    pub steering_torque_nm: f32,
    pub accel_mps2: f32,
}

/// Vehicle & driver inputs evaluated by [`SafetyGate`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SafetyInputs {
    pub gear: i32,
    pub any_door_ajar: bool,
    pub seatbelt_unbuckled: bool,
    pub vehicle_moving: bool,
    pub driver_brake_pressed: bool,
    pub driver_steering_override: bool,
}

impl Default for SafetyInputs {
    fn default() -> Self {
        Self {
            gear: VehicleGear::PARK,
            any_door_ajar: false,
            seatbelt_unbuckled: false,
            vehicle_moving: false,
            driver_brake_pressed: false,
            driver_steering_override: false,
        }
    }
}

/// Prioritized safety chime types driven by the MCU buzzer/DAC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChimeKind {
    AdasDisengage,
    Reverse,
    Seatbelt,
    DoorAjar,
}

/// Instantaneous PWM/DAC output for the safety chime transducer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChimeOutput {
    pub active: bool,
    pub kind: Option<ChimeKind>,
    pub freq_hz: u16,
    pub duty_pct: u8,
}

impl ChimeOutput {
    pub const SILENT: Self = Self {
        active: false,
        kind: None,
        freq_hz: 0,
        duty_pct: 0,
    };
}

/// Reason an ADAS actuation request was rejected by [`SafetyGate`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SafetyRejection {
    ListenOnlyMode,
    AdasDisengagedLatched,
    DriverOverride,
    InvalidGear,
    OutOfBoundsTorque,
    OutOfBoundsAccel,
    NonFiniteValue,
}

/// Hardware safety outputs computed deterministically on every tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SafetyOutputs {
    /// Hardware display mux pin (`rvc_mux_en`), asserted in <200 ms on Reverse gear
    /// completely independent of Linux boot state.
    pub rvc_mux_en: bool,
    /// Instant (<50 ms) safety chime PWM/DAC output.
    pub chime: ChimeOutput,
    /// Whether ADAS actuation is currently permitted.
    pub adas_armed: bool,
    /// Whether driver override has latched ADAS off until explicit re-arm.
    pub adas_disengaged_latched: bool,
}

/// Hardware abstraction for safety-critical MCU pins and chime PWM/DAC.
pub trait SafetyHardware {
    fn set_rvc_mux_en(&mut self, enabled: bool);
    fn set_chime(&mut self, output: ChimeOutput);
}

/// Deterministic `#![no_std]` safety gate and chime pattern generator.
#[derive(Clone, Debug)]
pub struct SafetyGate {
    write_mode: WriteMode,
    bounds: AdasBounds,
    adas_disengaged_latched: bool,
    disengage_chime_until_ms: Option<u64>,
    chime_started_at_ms: Option<u64>,
    active_chime: Option<ChimeKind>,
}

impl Default for SafetyGate {
    fn default() -> Self {
        Self::new(WriteMode::ListenOnly, AdasBounds::default())
    }
}

impl SafetyGate {
    /// Create a new safety gate. Automotive deployments default to [`WriteMode::ListenOnly`].
    pub const fn new(write_mode: WriteMode, bounds: AdasBounds) -> Self {
        Self {
            write_mode,
            bounds,
            adas_disengaged_latched: false,
            disengage_chime_until_ms: None,
            chime_started_at_ms: None,
            active_chime: None,
        }
    }

    pub const fn write_mode(&self) -> WriteMode {
        self.write_mode
    }

    pub const fn bounds(&self) -> &AdasBounds {
        &self.bounds
    }

    pub const fn is_adas_disengaged_latched(&self) -> bool {
        self.adas_disengaged_latched
    }

    /// Evaluate safety pins (`rvc_mux_en`) and instant (<50 ms) chime state at `now_ms`.
    ///
    /// Completely independent of Linux boot or ProtoStar session state.
    pub fn evaluate(&mut self, now_ms: u64, inputs: SafetyInputs) -> SafetyOutputs {
        let rvc_mux_en = inputs.gear == VehicleGear::REVERSE;

        if self.write_mode == WriteMode::Enabled
            && !self.adas_disengaged_latched
            && (inputs.driver_brake_pressed || inputs.driver_steering_override)
        {
            self.trigger_disengage_latch(now_ms);
        }

        let desired_chime = self.select_chime(now_ms, inputs);
        let chime = self.step_chime(now_ms, desired_chime);

        SafetyOutputs {
            rvc_mux_en,
            chime,
            adas_armed: self.write_mode == WriteMode::Enabled
                && !self.adas_disengaged_latched
                && inputs.gear == VehicleGear::DRIVE
                && !inputs.driver_brake_pressed
                && !inputs.driver_steering_override,
            adas_disengaged_latched: self.adas_disengaged_latched,
        }
    }

    /// Validate a proposed ADAS actuation command against write-mode, driver override,
    /// gear state, and physical torque/acceleration bounds.
    pub fn validate_adas_command(
        &mut self,
        cmd: AdasActuationRequest,
        inputs: SafetyInputs,
        now_ms: u64,
    ) -> Result<AdasActuationRequest, SafetyRejection> {
        if self.write_mode != WriteMode::Enabled {
            return Err(SafetyRejection::ListenOnlyMode);
        }
        if !cmd.steering_torque_nm.is_finite() || !cmd.accel_mps2.is_finite() {
            return Err(SafetyRejection::NonFiniteValue);
        }
        if inputs.driver_brake_pressed || inputs.driver_steering_override {
            self.trigger_disengage_latch(now_ms);
            return Err(SafetyRejection::DriverOverride);
        }
        if self.adas_disengaged_latched {
            return Err(SafetyRejection::AdasDisengagedLatched);
        }
        if inputs.gear != VehicleGear::DRIVE {
            return Err(SafetyRejection::InvalidGear);
        }
        if cmd.steering_torque_nm.abs() > self.bounds.max_steering_torque_nm {
            return Err(SafetyRejection::OutOfBoundsTorque);
        }
        if cmd.accel_mps2 > self.bounds.max_accel_mps2 || cmd.accel_mps2 < -self.bounds.max_decel_mps2
        {
            return Err(SafetyRejection::OutOfBoundsAccel);
        }
        Ok(cmd)
    }

    /// Explicitly re-arm ADAS after a driver-override disengage once override clears.
    pub fn rearm_adas(&mut self, inputs: SafetyInputs) -> Result<(), SafetyRejection> {
        if self.write_mode != WriteMode::Enabled {
            return Err(SafetyRejection::ListenOnlyMode);
        }
        if inputs.driver_brake_pressed || inputs.driver_steering_override {
            return Err(SafetyRejection::DriverOverride);
        }
        if inputs.gear != VehicleGear::DRIVE {
            return Err(SafetyRejection::InvalidGear);
        }
        self.adas_disengaged_latched = false;
        Ok(())
    }

    /// Apply [`SafetyOutputs`] to a [`SafetyHardware`] implementation.
    pub fn apply_outputs(outputs: SafetyOutputs, hw: &mut impl SafetyHardware) {
        hw.set_rvc_mux_en(outputs.rvc_mux_en);
        hw.set_chime(outputs.chime);
    }

    fn trigger_disengage_latch(&mut self, now_ms: u64) {
        self.adas_disengaged_latched = true;
        self.disengage_chime_until_ms = Some(now_ms.saturating_add(1_500));
    }

    fn select_chime(&mut self, now_ms: u64, inputs: SafetyInputs) -> Option<ChimeKind> {
        if let Some(until_ms) = self.disengage_chime_until_ms {
            if now_ms < until_ms {
                return Some(ChimeKind::AdasDisengage);
            }
            self.disengage_chime_until_ms = None;
        }
        if inputs.gear == VehicleGear::REVERSE {
            return Some(ChimeKind::Reverse);
        }
        if inputs.seatbelt_unbuckled && inputs.vehicle_moving {
            return Some(ChimeKind::Seatbelt);
        }
        if inputs.any_door_ajar && (inputs.vehicle_moving || inputs.gear == VehicleGear::DRIVE) {
            return Some(ChimeKind::DoorAjar);
        }
        None
    }

    fn step_chime(&mut self, now_ms: u64, desired: Option<ChimeKind>) -> ChimeOutput {
        let Some(kind) = desired else {
            self.active_chime = None;
            self.chime_started_at_ms = None;
            return ChimeOutput::SILENT;
        };

        if self.active_chime != Some(kind) {
            self.active_chime = Some(kind);
            self.chime_started_at_ms = Some(now_ms);
        }
        let elapsed = now_ms.saturating_sub(self.chime_started_at_ms.unwrap_or(now_ms));

        // Cadence patterns: immediate ON at elapsed == 0 (<50 ms reaction latency).
        let (freq_hz, on_ms, period_ms) = match kind {
            ChimeKind::AdasDisengage => (1_200, 150, 250),
            ChimeKind::Reverse => (800, 200, 600),
            ChimeKind::Seatbelt => (950, 250, 1_000),
            ChimeKind::DoorAjar => (700, 150, 800),
        };
        let active = (elapsed % period_ms) < on_ms;

        ChimeOutput {
            active,
            kind: Some(kind),
            freq_hz: if active { freq_hz } else { 0 },
            duty_pct: if active { 50 } else { 0 },
        }
    }
}
