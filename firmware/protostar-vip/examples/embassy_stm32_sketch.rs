//! Embassy STM32 / RP2350 async task wiring sketch for `protostar-vip`.
//!
//! Demonstrates how [`protostar_vip::VipController`] connects to real MCU peripherals
//! (GPIO, CAN-FD, UART, PWM/I2S) via the [`PowerHardware`] and [`SafetyHardware`] traits.
//! Replace the stub HAL struct below with `embassy_stm32` or `embassy_rp` drivers
//! when targeting `thumbv7em-none-eabihf` or `thumbv8m.main-none-eabihf`.

use protostar_vip::can_decoder::CanFrame;
use protostar_vip::power::{PowerHardware, PowerInputs};
use protostar_vip::protostar_types::MAX_PACKET;
use protostar_vip::safety_gate::{ChimeOutput, SafetyGate, SafetyHardware};
use protostar_vip::VipController;

/// Example HAL adapter implementing [`PowerHardware`] and [`SafetyHardware`].
///
/// On STM32U5 / STM32H7 with `embassy-stm32`:
/// - `buck_boost_en` -> `Output<'static, PA0>` (6–36 V Buck-Boost EN pin)
/// - `can_standby`   -> `Output<'static, PA1>` (TJA1042/TCAN1044 STB pin)
/// - `shutdown_req`  -> `Output<'static, PA2>` (Linux clean-shutdown GPIO)
/// - `rvc_mux_en`    -> `Output<'static, PB0>` (<200 ms Reverse Camera display mux)
/// - `chime_pwm`     -> `SimplePwm<'static, TIM2>` (<50 ms safety chime buzzer/DAC)
struct BoardHal {
    buck_boost_en: bool,
    can_standby: bool,
    shutdown_req: bool,
    rvc_mux_en: bool,
    chime: ChimeOutput,
}

impl BoardHal {
    fn new() -> Self {
        Self {
            buck_boost_en: false,
            can_standby: true,
            shutdown_req: false,
            rvc_mux_en: false,
            chime: ChimeOutput::SILENT,
        }
    }
}

impl PowerHardware for BoardHal {
    fn set_buck_boost_en(&mut self, enabled: bool) {
        self.buck_boost_en = enabled;
    }

    fn set_can_standby(&mut self, standby: bool) {
        self.can_standby = standby;
    }

    fn set_linux_shutdown_req(&mut self, requested: bool) {
        self.shutdown_req = requested;
    }

    fn enter_stop2(&mut self) {
        // On STM32U5/L4: cortex_m::asm::wfi() after configuring PWR_CR1 LPMS = STOP2
        // with EXTI wakeups on Body CAN RXD falling edge and Door-Unlock GPIO.
    }
}

impl SafetyHardware for BoardHal {
    fn set_rvc_mux_en(&mut self, enabled: bool) {
        self.rvc_mux_en = enabled;
    }

    fn set_chime(&mut self, output: ChimeOutput) {
        self.chime = output;
    }
}

/// Simulated single-iteration Embassy task loop showing the exact wiring order:
/// 1. Poll UART RX for `starship-vehicled` `HELLO` -> emit `MANIFEST` + `SOURCE_STATUS`.
/// 2. Drain CAN-FD RX FIFO -> decode into VHAL observations -> emit COBS+CRC-16 packets.
/// 3. Step `VipController::tick` every 10–20 ms -> drive power pins, `rvc_mux_en`, and chime PWM.
fn main() {
    let mut vip = VipController::default();
    let mut hal = BoardHal::new();
    let mut tx_buf = [0u8; MAX_PACKET * 8];

    // 1. Simulate Body CAN wake + Reverse gear frame while Linux is still cold-booting.
    let reverse_frame = CanFrame::standard(0x100, [0, 0, 0x20, 0x03, 1, 0, 0, 0]);
    let _ = vip.on_can_frame(&reverse_frame, &mut tx_buf);

    // 2. Step controller at t = 10 ms (well within <50 ms chime and <200 ms RVC mux budgets).
    let outputs = vip.tick(
        10,
        PowerInputs {
            can_activity: true,
            door_wake_irq: true,
            ign_on: true,
            acc_on: true,
            battery_mv: 12_600,
            linux_heartbeat: false,
            linux_shutdown_ack: false,
        },
    );

    vip.power.apply_outputs(&mut hal);
    SafetyGate::apply_outputs(outputs.safety, &mut hal);

    assert!(hal.buck_boost_en);
    assert!(!hal.can_standby);
    assert!(hal.rvc_mux_en);
    assert!(hal.chime.active);
}
