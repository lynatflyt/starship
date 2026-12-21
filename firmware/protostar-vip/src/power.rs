//! Power & Wake Supervisor for the ProtoStar VIP MCU.
//!
//! Keeps the main Linux compute boards completely powered off (`0 mA`) when parked
//! while the MCU rests in `STOP2` (~30 µA), waking on Body CAN `RXD` or door-unlock
//! GPIO IRQ, managing cranking ride-through, false-wake shutdowns, key-off flush
//! hold-up, and Linux watchdog recovery resets.

/// Power-supervisor operating state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerState {
    /// MCU in ~30 µA STOP2 sleep; `buck_boost_en = false`, CAN transceiver in standby.
    DeepSleepStop2,
    /// Woken by Body CAN or door-unlock IRQ; Linux is cold-booting while awaiting `IGN`/`ACC`.
    PreBootWake,
    /// `IGN` or `ACC` active; normal operation and Linux heartbeat watchdog monitoring.
    Running,
    /// Starter cranking 6–9 V dip detected; holding `buck_boost_en = true` and masking brownout.
    CrankingRideThrough,
    /// No `IGN`/`ACC` and CAN quiet for timeout; signaling Linux clean shutdown before power-off.
    FalseWakeCooldown,
    /// `IGN`/`ACC` dropped; holding `buck_boost_en = true` for 15–30 s so Linux flushes logs/unmounts.
    KeyOffHoldUp,
    /// Watchdog expired; briefly dropping `buck_boost_en` to power-cycle Linux for recovery.
    WatchdogRecoveryReset,
}

/// Configurable timing and voltage thresholds for [`PowerSupervisor`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PowerConfig {
    /// Quiet CAN duration before a pre-boot wake is treated as a false wake (default: 90 s).
    pub false_wake_can_quiet_ms: u32,
    /// Maximum time to wait for Linux shutdown ack after false-wake signal (default: 5 s).
    pub false_wake_shutdown_grace_ms: u32,
    /// Key-off power hold-up duration for Linux log flush & unmount (default: 20 s).
    pub key_off_holdup_ms: u32,
    /// Linux heartbeat watchdog timeout once armed (default: 5 s).
    pub watchdog_timeout_ms: u32,
    /// Grace window after power-on before enforcing Linux heartbeat watchdog (default: 15 s).
    pub boot_watchdog_grace_ms: u32,
    /// Battery voltage threshold (mV) to enter cranking ride-through (default: 9500 mV).
    pub cranking_voltage_mv: u16,
    /// Battery voltage threshold (mV) to exit cranking ride-through (default: 10500 mV).
    pub cranking_recovery_mv: u16,
    /// Maximum cranking ride-through duration before returning to `Running` (default: 5 s).
    pub cranking_max_ride_through_ms: u32,
    /// Duration to hold `buck_boost_en` LOW during watchdog recovery reset (default: 500 ms).
    pub recovery_reset_pulse_ms: u32,
    /// Maximum consecutive watchdog recovery attempts before latching fault.
    pub max_recovery_attempts: u8,
}

impl Default for PowerConfig {
    fn default() -> Self {
        Self {
            false_wake_can_quiet_ms: 90_000,
            false_wake_shutdown_grace_ms: 5_000,
            key_off_holdup_ms: 20_000,
            watchdog_timeout_ms: 5_000,
            boot_watchdog_grace_ms: 15_000,
            cranking_voltage_mv: 9_500,
            cranking_recovery_mv: 10_500,
            cranking_max_ride_through_ms: 5_000,
            recovery_reset_pulse_ms: 500,
            max_recovery_attempts: 3,
        }
    }
}

/// Hardware & bus inputs sampled on each supervisor tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PowerInputs {
    pub can_activity: bool,
    pub door_wake_irq: bool,
    pub ign_on: bool,
    pub acc_on: bool,
    pub battery_mv: u16,
    pub linux_heartbeat: bool,
    pub linux_shutdown_ack: bool,
}

impl Default for PowerInputs {
    fn default() -> Self {
        Self {
            can_activity: false,
            door_wake_irq: false,
            ign_on: false,
            acc_on: false,
            battery_mv: 12_600,
            linux_heartbeat: false,
            linux_shutdown_ack: false,
        }
    }
}

/// Pin and transceiver outputs driven by [`PowerSupervisor`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PowerOutputs {
    pub buck_boost_en: bool,
    pub can_standby: bool,
    pub linux_shutdown_req: bool,
    pub in_stop2_sleep: bool,
}

/// Hardware abstraction for MCU power-rail GPIO and STOP2 sleep entry.
pub trait PowerHardware {
    fn set_buck_boost_en(&mut self, enabled: bool);
    fn set_can_standby(&mut self, standby: bool);
    fn set_linux_shutdown_req(&mut self, requested: bool);
    fn enter_stop2(&mut self);
}

/// Deterministic `#![no_std]` power & wake supervisor state machine.
#[derive(Clone, Debug)]
pub struct PowerSupervisor {
    config: PowerConfig,
    state: PowerState,
    state_entered_at_ms: u64,
    last_can_activity_ms: u64,
    boot_started_at_ms: u64,
    last_heartbeat_ms: Option<u64>,
    recovery_attempts: u8,
    total_watchdog_resets: u32,
}

impl Default for PowerSupervisor {
    fn default() -> Self {
        Self::new(PowerConfig::default())
    }
}

impl PowerSupervisor {
    /// Create a new supervisor starting in [`PowerState::DeepSleepStop2`].
    pub const fn new(config: PowerConfig) -> Self {
        Self {
            config,
            state: PowerState::DeepSleepStop2,
            state_entered_at_ms: 0,
            last_can_activity_ms: 0,
            boot_started_at_ms: 0,
            last_heartbeat_ms: None,
            recovery_attempts: 0,
            total_watchdog_resets: 0,
        }
    }

    pub const fn state(&self) -> PowerState {
        self.state
    }

    pub const fn config(&self) -> &PowerConfig {
        &self.config
    }

    pub const fn recovery_attempts(&self) -> u8 {
        self.recovery_attempts
    }

    pub const fn total_watchdog_resets(&self) -> u32 {
        self.total_watchdog_resets
    }

    /// Compute the current pin outputs for the active state.
    pub const fn outputs(&self) -> PowerOutputs {
        match self.state {
            PowerState::DeepSleepStop2 => PowerOutputs {
                buck_boost_en: false,
                can_standby: true,
                linux_shutdown_req: false,
                in_stop2_sleep: true,
            },
            PowerState::PreBootWake
            | PowerState::Running
            | PowerState::CrankingRideThrough => PowerOutputs {
                buck_boost_en: true,
                can_standby: false,
                linux_shutdown_req: false,
                in_stop2_sleep: false,
            },
            PowerState::FalseWakeCooldown | PowerState::KeyOffHoldUp => PowerOutputs {
                buck_boost_en: true,
                can_standby: false,
                linux_shutdown_req: true,
                in_stop2_sleep: false,
            },
            PowerState::WatchdogRecoveryReset => PowerOutputs {
                buck_boost_en: false,
                can_standby: false,
                linux_shutdown_req: false,
                in_stop2_sleep: false,
            },
        }
    }

    /// Advance the state machine at `now_ms` with `inputs` and return the resulting [`PowerOutputs`].
    pub fn step(&mut self, now_ms: u64, inputs: PowerInputs) -> PowerOutputs {
        let key_active = inputs.ign_on || inputs.acc_on;

        match self.state {
            PowerState::DeepSleepStop2 => {
                if inputs.can_activity || inputs.door_wake_irq || key_active {
                    self.boot_started_at_ms = now_ms;
                    self.last_heartbeat_ms = None;
                    self.last_can_activity_ms = now_ms;
                    if key_active {
                        self.transition(PowerState::Running, now_ms);
                    } else {
                        self.transition(PowerState::PreBootWake, now_ms);
                    }
                }
            }
            PowerState::PreBootWake => {
                if inputs.can_activity {
                    self.last_can_activity_ms = now_ms;
                }
                if key_active {
                    self.boot_started_at_ms = now_ms;
                    self.transition(PowerState::Running, now_ms);
                } else if now_ms.saturating_sub(self.last_can_activity_ms)
                    >= u64::from(self.config.false_wake_can_quiet_ms)
                {
                    self.transition(PowerState::FalseWakeCooldown, now_ms);
                }
            }
            PowerState::FalseWakeCooldown => {
                if key_active {
                    self.boot_started_at_ms = now_ms;
                    self.transition(PowerState::Running, now_ms);
                } else if inputs.linux_shutdown_ack
                    || now_ms.saturating_sub(self.state_entered_at_ms)
                        >= u64::from(self.config.false_wake_shutdown_grace_ms)
                {
                    self.transition(PowerState::DeepSleepStop2, now_ms);
                }
            }
            PowerState::Running => {
                if inputs.linux_heartbeat {
                    self.last_heartbeat_ms = Some(now_ms);
                    self.recovery_attempts = 0;
                }
                if !key_active {
                    self.transition(PowerState::KeyOffHoldUp, now_ms);
                } else if inputs.battery_mv <= self.config.cranking_voltage_mv {
                    self.transition(PowerState::CrankingRideThrough, now_ms);
                } else if self.watchdog_expired(now_ms)
                    && self.recovery_attempts < self.config.max_recovery_attempts
                {
                    self.recovery_attempts = self.recovery_attempts.saturating_add(1);
                    self.total_watchdog_resets = self.total_watchdog_resets.saturating_add(1);
                    self.transition(PowerState::WatchdogRecoveryReset, now_ms);
                }
            }
            PowerState::CrankingRideThrough => {
                if inputs.linux_heartbeat {
                    self.last_heartbeat_ms = Some(now_ms);
                }
                if !key_active {
                    self.transition(PowerState::KeyOffHoldUp, now_ms);
                } else if inputs.battery_mv >= self.config.cranking_recovery_mv
                    || now_ms.saturating_sub(self.state_entered_at_ms)
                        >= u64::from(self.config.cranking_max_ride_through_ms)
                {
                    // Refresh heartbeat reference so a cranking dip never trips the watchdog.
                    self.last_heartbeat_ms = Some(now_ms);
                    self.transition(PowerState::Running, now_ms);
                }
            }
            PowerState::KeyOffHoldUp => {
                if key_active {
                    self.last_heartbeat_ms = Some(now_ms);
                    self.transition(PowerState::Running, now_ms);
                } else if inputs.linux_shutdown_ack
                    || now_ms.saturating_sub(self.state_entered_at_ms)
                        >= u64::from(self.config.key_off_holdup_ms)
                {
                    self.transition(PowerState::DeepSleepStop2, now_ms);
                }
            }
            PowerState::WatchdogRecoveryReset => {
                if now_ms.saturating_sub(self.state_entered_at_ms)
                    >= u64::from(self.config.recovery_reset_pulse_ms)
                {
                    self.boot_started_at_ms = now_ms;
                    self.last_heartbeat_ms = None;
                    self.last_can_activity_ms = now_ms;
                    if key_active {
                        self.transition(PowerState::Running, now_ms);
                    } else {
                        self.transition(PowerState::PreBootWake, now_ms);
                    }
                }
            }
        }

        self.outputs()
    }

    /// Apply current [`PowerOutputs`] to a [`PowerHardware`] implementation.
    pub fn apply_outputs(&self, hw: &mut impl PowerHardware) {
        let out = self.outputs();
        hw.set_buck_boost_en(out.buck_boost_en);
        hw.set_can_standby(out.can_standby);
        hw.set_linux_shutdown_req(out.linux_shutdown_req);
        if out.in_stop2_sleep {
            hw.enter_stop2();
        }
    }

    fn watchdog_expired(&self, now_ms: u64) -> bool {
        let armed = self.last_heartbeat_ms.is_some()
            || now_ms.saturating_sub(self.boot_started_at_ms)
                >= u64::from(self.config.boot_watchdog_grace_ms);
        if !armed {
            return false;
        }
        let ref_ms = self.last_heartbeat_ms.unwrap_or(self.boot_started_at_ms);
        now_ms.saturating_sub(ref_ms) >= u64::from(self.config.watchdog_timeout_ms)
    }

    fn transition(&mut self, next: PowerState, now_ms: u64) {
        self.state = next;
        self.state_entered_at_ms = now_ms;
    }
}
