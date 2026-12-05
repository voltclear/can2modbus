//! `inv-sim`: a DTI HV500 motor inverter (`database/inverter.dbc`) driving a motor
//! on a 380 V battery. It sends its five status messages every 100 ms and
//! obeys the command messages the bridge sends (Modbus writes to the holding
//! registers and coils of `database/inverter.csv`):
//!
//! - `CMD_DriveEnable` 1 allows driving; without it the motor only coasts.
//! - One control command is followed: AC current, brake current, speed (ERPM,
//!   with a PI speed controller), position (holds the motor still), relative
//!   current or relative brake current. The real HV500 follows the last frame
//!   received; but the bridge keeps repeating every command message a client
//!   ever wrote, so here the command whose value changed last wins and
//!   unchanged repeats of the others don't take over.
//! - Commands must keep coming: like the HV500's CAN timeout, the drive
//!   enable and the control command lapse after 1 s without one. The bridge
//!   repeats a written command every 100 ms, so that only happens when the
//!   bridge stops.
//! - The maximum AC/DC currents limit the current, and the limit flags show
//!   which limit is active. The inverter derates above 80 °C and stops with a
//!   fault code above 100 °C.
//! - Digital outputs follow `CMD_SetDigOutput1-4`; digital input 1 is on
//!   (ignition).
//!
//! The motor: 300 A accelerates it to about 30000 ERPM, and with no current it
//! coasts to a stop in a few seconds. DC current is the electrical power
//! divided by the battery voltage, which sags with the current.

use super::{approach, to_i16, to_i32, Model};
use crate::can::CanFrame;
use crate::can_messages::inverter::{
    Hv500AcDcCurrent, Hv500ErpmDutyVoltage, Hv500Foc, Hv500Misc, Hv500Temperatures, Messages,
};
use embedded_can::Frame as _;
use std::time::Duration;

const PERIOD: Duration = Duration::from_millis(100);
/// Commands lapse after this long without one.
const COMMAND_TIMEOUT: f64 = 1.0;
const BATTERY_VOLTAGE: f64 = 380.0;
/// Battery resistance in ohms (voltage sag).
const BATTERY_RESISTANCE: f64 = 0.05;
/// ERPM per second of acceleration per A of motor current.
const ACCELERATION: f64 = 40.0;
/// Fraction of the speed lost per second (drag), so 300 A settles at 30000 ERPM.
const DRAG: f64 = 0.4;
/// Phase voltage at 30000 ERPM.
const VOLTS_AT_30000_ERPM: f64 = 250.0;
const AMBIENT: f64 = 25.0;
/// Inverter temperature where derating starts, and where it stops with a fault.
const DERATE_FROM: f64 = 80.0;
const FAULT_AT: f64 = 100.0;
const FAULT_NONE: u8 = 0;
const FAULT_CONTROLLER_OVERTEMPERATURE: u8 = 5;
const CAN_MAP_VERSION: u8 = 23;

/// The control command the inverter follows (the last one received).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Control {
    None,
    /// AC current in A (negative = regenerating).
    AcCurrent(f64),
    /// Brake current in A (always opposes the motion).
    BrakeCurrent(f64),
    /// Speed in ERPM.
    Speed(f64),
    /// Position in degrees: the motor is held still.
    Position(f64),
    /// Current in % of the maximum AC current.
    RelativeCurrent(f64),
    /// Brake current in % of the maximum AC brake current.
    RelativeBrake(f64),
}

impl Control {
    const KINDS: usize = 7;

    fn kind(self) -> usize {
        match self {
            Self::None => 0,
            Self::AcCurrent(_) => 1,
            Self::BrakeCurrent(_) => 2,
            Self::Speed(_) => 3,
            Self::Position(_) => 4,
            Self::RelativeCurrent(_) => 5,
            Self::RelativeBrake(_) => 6,
        }
    }
}

pub struct Inverter {
    /// Seconds since start.
    t: f64,
    /// Time the drive enable and the control command were last received.
    enabled_at: Option<f64>,
    control_at: f64,
    drive_enable: bool,
    control: Control,
    /// The last command received of each kind, to tell a new value from a
    /// repeat.
    last_commands: [Option<Control>; Control::KINDS],
    /// Speed controller integral, in A.
    integral: f64,
    max_ac: f64,
    max_ac_brake: f64,
    max_dc: f64,
    max_dc_brake: f64,
    outputs: [bool; 4],

    erpm: f64,
    /// Motor (AC) current, in A peak.
    ac_current: f64,
    dc_current: f64,
    dc_voltage: f64,
    duty: f64,
    temp_controller: f64,
    temp_motor: f64,
    fault: u8,
    /// Active limits: DC current, IGBT temperature, motor temperature,
    /// maximum RPM, power (AC current).
    dc_limit: bool,
    igbt_temp_limit: bool,
    motor_temp_limit: bool,
    rpm_max_limit: bool,
    power_limit: bool,
}

impl Default for Inverter {
    fn default() -> Self {
        Self::new()
    }
}

impl Inverter {
    pub fn new() -> Self {
        Self {
            t: 0.0,
            enabled_at: None,
            control_at: f64::NEG_INFINITY,
            drive_enable: false,
            control: Control::None,
            last_commands: [None; Control::KINDS],
            integral: 0.0,
            max_ac: 300.0,
            max_ac_brake: -300.0,
            max_dc: 200.0,
            max_dc_brake: -100.0,
            outputs: [false; 4],
            erpm: 0.0,
            ac_current: 0.0,
            dc_current: 0.0,
            dc_voltage: BATTERY_VOLTAGE,
            duty: 0.0,
            temp_controller: AMBIENT,
            temp_motor: AMBIENT,
            fault: FAULT_NONE,
            dc_limit: false,
            igbt_temp_limit: false,
            motor_temp_limit: false,
            rpm_max_limit: false,
            power_limit: false,
        }
    }

    /// A control command: it takes over if it is new or changed, or if nothing
    /// (or the same kind) is in control; a repeat keeps it from timing out.
    fn set_control(&mut self, control: Control) {
        let kind = control.kind();
        let changed = self.last_commands[kind] != Some(control);
        self.last_commands[kind] = Some(control);
        let same_kind = kind == self.control.kind();
        if changed || same_kind || self.control == Control::None {
            if !same_kind {
                self.integral = 0.0;
            }
            self.control = control;
            self.control_at = self.t;
        }
    }

    fn enabled(&self) -> bool {
        self.drive_enable
            && self.fault == FAULT_NONE
            && self
                .enabled_at
                .is_some_and(|at| self.t - at <= COMMAND_TIMEOUT)
    }

    /// The motor current the control command asks for, in A.
    fn requested_current(&mut self, dt: f64) -> f64 {
        if self.t - self.control_at > COMMAND_TIMEOUT {
            self.control = Control::None;
        }
        // Brakes act against the motion, and not at standstill.
        let against_motion = |amps: f64, erpm: f64| -amps.abs() * (erpm / 200.0).clamp(-1.0, 1.0);
        match self.control {
            Control::None => 0.0,
            Control::AcCurrent(amps) => amps,
            Control::BrakeCurrent(amps) => against_motion(amps, self.erpm),
            Control::RelativeCurrent(percent) => percent / 100.0 * self.max_ac,
            Control::RelativeBrake(percent) => {
                against_motion(percent / 100.0 * self.max_ac_brake, self.erpm)
            }
            Control::Speed(target) => self.speed_controller(target, dt),
            Control::Position(_) => self.speed_controller(0.0, dt),
        }
    }

    /// PI speed controller; the integral is held within the current limits.
    fn speed_controller(&mut self, target_erpm: f64, dt: f64) -> f64 {
        let error = target_erpm - self.erpm;
        self.integral = (self.integral + 0.004 * error * dt).clamp(self.max_ac_brake, self.max_ac);
        0.01 * error + self.integral
    }

    /// Advances the drive by `dt` seconds.
    fn step(&mut self, dt: f64) {
        self.t += dt;
        let requested = if self.enabled() {
            self.requested_current(dt)
        } else {
            self.integral = 0.0;
            0.0
        };

        // Current limits: AC maximum, temperature derating, then DC current.
        let derate =
            (1.0 - (self.temp_controller - DERATE_FROM) / (FAULT_AT - DERATE_FROM)).clamp(0.0, 1.0);
        let (lo, hi) = (self.max_ac_brake * derate, self.max_ac * derate);
        let mut current = requested.clamp(lo.min(hi), hi.max(lo));
        self.power_limit = current != requested && derate == 1.0;
        self.igbt_temp_limit = derate < 1.0;
        let phase_voltage = self.erpm / 30000.0 * VOLTS_AT_30000_ERPM;
        let dc_for =
            |amps: f64, volts: f64| (phase_voltage * amps * 1.2 + amps * amps * 0.002) / volts;
        let dc = dc_for(current, self.dc_voltage);
        self.dc_limit = dc > self.max_dc || dc < self.max_dc_brake;
        if self.dc_limit {
            let limit = if dc > 0.0 {
                self.max_dc
            } else {
                self.max_dc_brake
            };
            current *= limit / dc;
        }

        self.ac_current = approach(self.ac_current, current, 0.5);
        self.erpm += (ACCELERATION * self.ac_current - DRAG * self.erpm) * dt;
        self.rpm_max_limit = self.erpm.abs() > 100_000.0;
        self.erpm = self.erpm.clamp(-100_000.0, 100_000.0);
        if self.ac_current.abs() < 0.5 && self.erpm.abs() < 20.0 {
            self.erpm = 0.0;
        }
        self.dc_current = approach(
            self.dc_current,
            dc_for(self.ac_current, self.dc_voltage),
            0.5,
        );
        self.dc_voltage = BATTERY_VOLTAGE - self.dc_current * BATTERY_RESISTANCE;
        // Duty: phase voltage over what the DC link allows; negative = regenerating.
        let power_sign = if self.erpm * self.ac_current < 0.0 {
            -1.0
        } else {
            1.0
        };
        let phase_voltage = self.erpm.abs() / 30000.0 * VOLTS_AT_30000_ERPM;
        self.duty =
            (power_sign * phase_voltage / (self.dc_voltage * 0.65) * 100.0).clamp(-100.0, 100.0);

        // Heating with the current squared, cooling towards ambient: 300 A
        // continuously settles near 95 °C (inverter) and 140 °C (motor).
        let i2 = self.ac_current * self.ac_current;
        self.temp_controller += (i2 * 1.55e-5 - (self.temp_controller - AMBIENT) * 0.02) * dt;
        self.temp_motor += (i2 * 1.3e-5 - (self.temp_motor - AMBIENT) * 0.01) * dt;
        self.motor_temp_limit = self.temp_motor > 120.0;
        if self.temp_controller > FAULT_AT {
            self.fault = FAULT_CONTROLLER_OVERTEMPERATURE;
        } else if self.fault != FAULT_NONE && self.temp_controller < DERATE_FROM {
            // Cooled down: the fault clears (the real one needs a power cycle).
            self.fault = FAULT_NONE;
        }
    }

    fn frames(&self) -> Vec<CanFrame> {
        let empty = [0u8; 8];
        let mut speed = Hv500ErpmDutyVoltage::try_from(&empty[..]).expect("8 bytes");
        speed.set_actual_erpm_raw_val(to_i32(self.erpm));
        speed.set_actual_duty_raw_val(to_i16(self.duty * 10.0));
        speed.set_actual_input_voltage_raw_val(to_i16(self.dc_voltage));

        let mut currents = Hv500AcDcCurrent::try_from(&empty[..]).expect("8 bytes");
        currents.set_actual_ac_current_raw_val(to_i16(self.ac_current * 10.0));
        currents.set_actual_dc_current_raw_val(to_i16(self.dc_current * 10.0));

        let mut temps = Hv500Temperatures::try_from(&empty[..]).expect("8 bytes");
        temps.set_actual_temp_controller_raw_val(to_i16(self.temp_controller * 10.0));
        temps.set_actual_temp_motor_raw_val(to_i16(self.temp_motor * 10.0));
        temps.set_actual_fault_code_raw_val(self.fault);

        // Field weakening above 20000 ERPM: negative Id.
        let id = -((self.erpm.abs() - 20_000.0).max(0.0) / 100.0).min(100.0);
        let mut foc = Hv500Foc::try_from(&empty[..]).expect("8 bytes");
        foc.set_actual_foc_id_raw_val(to_i32(id * 100.0));
        foc.set_actual_foc_iq_raw_val(to_i32(self.ac_current * 100.0));

        let mut misc = Hv500Misc::try_from(&empty[..]).expect("8 bytes");
        let (throttle, brake) = match self.control {
            Control::RelativeCurrent(p) if p > 0.0 => (p, 0.0),
            Control::RelativeCurrent(p) => (0.0, -p),
            Control::RelativeBrake(p) => (0.0, p),
            _ => (0.0, 0.0),
        };
        misc.set_actual_throttle_raw_val(throttle.round().clamp(0.0, 100.0) as i8);
        misc.set_actual_brake_raw_val(brake.round().clamp(0.0, 100.0) as i8);
        misc.set_digital_input_1_raw_val(1);
        let [o1, o2, o3, o4] = self.outputs.map(u8::from);
        misc.set_digital_output_1_raw_val(o1);
        misc.set_digital_output_2_raw_val(o2);
        misc.set_digital_output_3_raw_val(o3);
        misc.set_digital_output_4_raw_val(o4);
        misc.set_drive_enable_raw_val(u8::from(self.enabled()));
        misc.set_drive_enable_limit_raw_val(u8::from(!self.enabled()));
        misc.set_dc_current_limit_raw_val(u8::from(self.dc_limit));
        misc.set_igbt_temp_limit_raw_val(u8::from(self.igbt_temp_limit));
        misc.set_motor_temp_limit_raw_val(u8::from(self.motor_temp_limit));
        misc.set_rpm_max_limit_raw_val(u8::from(self.rpm_max_limit));
        misc.set_power_limit_raw_val(u8::from(self.power_limit));
        misc.set_can_map_version_raw_val(CAN_MAP_VERSION);

        [
            CanFrame::new(Hv500ErpmDutyVoltage::MESSAGE_ID, speed.raw()),
            CanFrame::new(Hv500AcDcCurrent::MESSAGE_ID, currents.raw()),
            CanFrame::new(Hv500Temperatures::MESSAGE_ID, temps.raw()),
            CanFrame::new(Hv500Foc::MESSAGE_ID, foc.raw()),
            CanFrame::new(Hv500Misc::MESSAGE_ID, misc.raw()),
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

impl Model for Inverter {
    fn period(&self) -> Duration {
        PERIOD
    }

    fn receive(&mut self, frame: &CanFrame) {
        let Ok(message) = Messages::from_can_message(frame.id(), frame.data()) else {
            return;
        };
        // Currents in 0.1 A, percentages in 0.1 %, the position in 0.1°.
        let tenths = |raw: i16| f64::from(raw) / 10.0;
        match message {
            Messages::Hv500SetDriveEnable(m) => {
                self.drive_enable = m.cmd_drive_enable_raw_val() != 0;
                self.enabled_at = Some(self.t);
            }
            Messages::Hv500SetAcCurrent(m) => {
                self.set_control(Control::AcCurrent(tenths(
                    m.cmd_target_ac_current_raw_val(),
                )));
            }
            Messages::Hv500SetBrakeCurrent(m) => {
                self.set_control(Control::BrakeCurrent(tenths(
                    m.cmd_target_brake_current_raw_val(),
                )));
            }
            Messages::Hv500SetErpm(m) => {
                self.set_control(Control::Speed(f64::from(m.cmd_target_speed_raw_val())));
            }
            Messages::Hv500SetPosition(m) => {
                self.set_control(Control::Position(tenths(m.cmd_target_position_raw_val())));
            }
            Messages::Hv500SetRelCurrent(m) => {
                let percent = tenths(m.cmd_target_relative_current_raw_val());
                self.set_control(Control::RelativeCurrent(percent));
            }
            Messages::Hv500SetRelBrakeCurrent(m) => {
                let percent = tenths(m.cmd_targe_relative_brake_current_raw_val());
                self.set_control(Control::RelativeBrake(percent));
            }
            Messages::Hv500SetMaxAcCurrent(m) => {
                self.max_ac = tenths(m.cmd_max_ac_current_raw_val())
            }
            Messages::Hv500SetMaxAcBrakeCurrent(m) => {
                self.max_ac_brake = -tenths(m.cmd_max_ac_brake_current_raw_val()).abs();
            }
            Messages::Hv500SetMaxDcCurrent(m) => {
                self.max_dc = tenths(m.cmd_max_dc_current_raw_val())
            }
            Messages::Hv500SetMaxDcBrakeCurrent(m) => {
                self.max_dc_brake = -tenths(m.cmd_max_dc_brake_current_raw_val()).abs();
            }
            Messages::Hv500SetDigOutput(m) => {
                self.outputs = [
                    m.cmd_set_dig_output1_raw_val() != 0,
                    m.cmd_set_dig_output2_raw_val() != 0,
                    m.cmd_set_dig_output3_raw_val() != 0,
                    m.cmd_set_dig_output4_raw_val() != 0,
                ];
            }
            // Status messages (our own, looped back).
            _ => {}
        }
    }

    fn tick(&mut self) -> Vec<CanFrame> {
        self.step(PERIOD.as_secs_f64());
        self.frames()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::can_messages::inverter::{
        Hv500SetAcCurrent, Hv500SetDigOutput, Hv500SetDriveEnable, Hv500SetErpm,
        Hv500SetMaxDcCurrent,
    };

    fn send(inv: &mut Inverter, id: embedded_can::Id, raw: &[u8]) {
        inv.receive(&CanFrame::new(id, raw).unwrap());
    }

    fn enable(inv: &mut Inverter) {
        let mut m = Hv500SetDriveEnable::try_from(&[0u8; 2][..]).unwrap();
        m.set_cmd_drive_enable_raw_val(1);
        send(inv, Hv500SetDriveEnable::MESSAGE_ID, m.raw());
    }

    fn ac_current(inv: &mut Inverter, amps: f64) {
        let m = Hv500SetAcCurrent::new(amps as f32).unwrap();
        send(inv, Hv500SetAcCurrent::MESSAGE_ID, m.raw());
    }

    /// Runs `seconds`, repeating `command` every tick as the bridge does.
    fn run(inv: &mut Inverter, seconds: f64, command: &dyn Fn(&mut Inverter)) {
        for _ in 0..(seconds * 10.0) as usize {
            command(inv);
            inv.tick();
        }
    }

    fn status(inv: &Inverter) -> Vec<Messages> {
        inv.frames()
            .iter()
            .map(|f| Messages::from_can_message(f.id(), f.data()).expect("decodes"))
            .collect()
    }

    #[test]
    fn idle_until_enabled() {
        let mut inv = Inverter::new();
        run(&mut inv, 2.0, &|inv| ac_current(inv, 100.0));
        assert_eq!(inv.erpm, 0.0, "a current without drive enable does nothing");
        let messages = status(&inv);
        assert_eq!(messages.len(), 5);
        for m in messages {
            match m {
                Messages::Hv500ErpmDutyVoltage(m) => {
                    assert_eq!(m.actual_erpm(), 0);
                    assert_eq!(m.actual_input_voltage(), 380);
                }
                Messages::Hv500Misc(m) => {
                    assert_eq!(m.drive_enable_raw_val(), 0);
                    assert_eq!(m.drive_enable_limit_raw_val(), 1);
                    assert_eq!(m.can_map_version_raw_val(), 23);
                }
                _ => {}
            }
        }
    }

    #[test]
    fn current_accelerates_and_draws_power() {
        let mut inv = Inverter::new();
        run(&mut inv, 3.0, &|inv| {
            enable(inv);
            ac_current(inv, 100.0);
        });
        assert!(inv.erpm > 4000.0, "{}", inv.erpm);
        assert!(
            (95.0..=100.0).contains(&inv.ac_current),
            "{}",
            inv.ac_current
        );
        assert!(inv.dc_current > 5.0, "{}", inv.dc_current);
        assert!(inv.dc_voltage < BATTERY_VOLTAGE);
        assert!(inv.duty > 0.0);
        assert!(inv.temp_controller > AMBIENT);

        // Commands stop: after the 1 s timeout the motor coasts down.
        run(&mut inv, 10.0, &|_| {});
        assert!(!inv.enabled());
        assert!(inv.ac_current.abs() < 1.0, "{}", inv.ac_current);
        assert!(inv.erpm < 500.0, "{}", inv.erpm);
    }

    #[test]
    fn speed_control_reaches_the_target() {
        let mut inv = Inverter::new();
        let command = |inv: &mut Inverter| {
            enable(inv);
            let m = Hv500SetErpm::new(12_000).unwrap();
            send(inv, Hv500SetErpm::MESSAGE_ID, m.raw());
        };
        run(&mut inv, 20.0, &command);
        assert!((inv.erpm - 12_000.0).abs() < 300.0, "{}", inv.erpm);
    }

    /// The bridge repeats every command a client wrote; the one changed last
    /// is followed.
    #[test]
    fn changed_command_wins_over_repeats() {
        let mut inv = Inverter::new();
        let speed = |inv: &mut Inverter| {
            let m = Hv500SetErpm::new(12_000).unwrap();
            send(inv, Hv500SetErpm::MESSAGE_ID, m.raw());
        };
        run(&mut inv, 2.0, &|inv| {
            enable(inv);
            ac_current(inv, 50.0);
        });
        run(&mut inv, 20.0, &|inv| {
            enable(inv);
            ac_current(inv, 50.0);
            speed(inv);
            ac_current(inv, 50.0);
        });
        assert!(
            matches!(inv.control, Control::Speed(_)),
            "{:?}",
            inv.control
        );
        assert!((inv.erpm - 12_000.0).abs() < 300.0, "{}", inv.erpm);
        // A new current value takes over again.
        run(&mut inv, 1.0, &|inv| {
            enable(inv);
            speed(inv);
            ac_current(inv, 20.0);
        });
        assert_eq!(inv.control, Control::AcCurrent(20.0));
    }

    #[test]
    fn regenerating_brake_and_limits() {
        let mut inv = Inverter::new();
        run(&mut inv, 5.0, &|inv| {
            enable(inv);
            ac_current(inv, 200.0);
        });
        let fast = inv.erpm;
        // Negative AC current: regenerating, negative DC current and duty.
        run(&mut inv, 1.0, &|inv| {
            enable(inv);
            ac_current(inv, -150.0);
        });
        assert!(inv.erpm < fast);
        assert!(inv.dc_current < 0.0, "{}", inv.dc_current);
        assert!(inv.duty < 0.0, "{}", inv.duty);

        // A low DC limit caps the current and raises the flag.
        let m = Hv500SetMaxDcCurrent::new(20.0).unwrap();
        send(&mut inv, Hv500SetMaxDcCurrent::MESSAGE_ID, m.raw());
        run(&mut inv, 3.0, &|inv| {
            enable(inv);
            ac_current(inv, 300.0);
        });
        assert!(inv.dc_limit);
        assert!(inv.dc_current <= 21.0, "{}", inv.dc_current);
    }

    #[test]
    fn overheating_derates_then_faults() {
        let mut inv = Inverter::new();
        inv.temp_controller = 90.0;
        run(&mut inv, 0.5, &|inv| {
            enable(inv);
            ac_current(inv, 300.0);
        });
        assert!(inv.igbt_temp_limit);
        assert!(inv.ac_current < 200.0, "derated: {}", inv.ac_current);
        inv.temp_controller = 101.0;
        inv.tick();
        assert_eq!(inv.fault, FAULT_CONTROLLER_OVERTEMPERATURE);
        assert!(!inv.enabled());
    }

    #[test]
    fn digital_outputs_follow_the_command() {
        let mut inv = Inverter::new();
        let mut m = Hv500SetDigOutput::try_from(&[0u8; 1][..]).unwrap();
        m.set_cmd_set_dig_output1_raw_val(1);
        m.set_cmd_set_dig_output3_raw_val(1);
        send(&mut inv, Hv500SetDigOutput::MESSAGE_ID, m.raw());
        inv.tick();
        let Some(Messages::Hv500Misc(misc)) = status(&inv)
            .into_iter()
            .find(|m| matches!(m, Messages::Hv500Misc(_)))
        else {
            panic!("no HV500_MISC");
        };
        assert_eq!(misc.digital_input_1_raw_val(), 1);
        assert_eq!(
            [
                misc.digital_output_1_raw_val(),
                misc.digital_output_2_raw_val(),
                misc.digital_output_3_raw_val(),
                misc.digital_output_4_raw_val()
            ],
            [1, 0, 1, 0]
        );
    }
}
