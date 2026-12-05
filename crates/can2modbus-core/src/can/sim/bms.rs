//! `bms-sim`: a SimpBMS on a 16-cell LFP pack (51.2 V, 100 Ah), sending the
//! five messages of `database/SimpBMS.dbc` every 500 ms.
//!
//! It drives (discharges with a varying load) down to 20 % state of charge,
//! then charges (constant current, tapering above 90 %) up to 95 %, and again.
//! Time runs 60 times faster for the charge, so a cycle takes a few minutes.
//! Cell voltages follow an LFP open-circuit curve, minus the voltage drop of
//! the current; temperatures rise with the current. SimpBMS sends the current
//! without a sign (the DBC signal is unsigned): the status says Drive or
//! Charge.

use super::{approach, to_u16, Model};
use crate::can::CanFrame;
use crate::can_messages::simp_bms::{
    SimpBmsHighLow, SimpBmsLimits, SimpBmsSoc, SimpBmsSocStatus, SimpBmsStatus, SimpBmsWarnings,
};
use embedded_can::Frame as _;
use std::time::Duration;

const CELLS: f64 = 16.0;
const CAPACITY_AH: f64 = 100.0;
/// Battery seconds per simulated second.
const TIME_SCALE: f64 = 60.0;
/// Internal resistance of a cell, in ohms.
const CELL_RESISTANCE: f64 = 0.0015;
const PERIOD: Duration = Duration::from_millis(500);
/// State of charge (0-1) where driving turns into charging and back.
const EMPTY: f64 = 0.20;
const FULL: f64 = 0.95;

pub struct Bms {
    /// Seconds since start.
    t: f64,
    /// State of charge, 0-1.
    soc: f64,
    charging: bool,
    /// Current in A (always positive; `charging` gives the direction).
    current: f64,
    /// Pack temperature in °C.
    temp: f64,
}

impl Default for Bms {
    fn default() -> Self {
        Self::new()
    }
}

impl Bms {
    pub fn new() -> Self {
        Self {
            t: 0.0,
            soc: 0.80,
            charging: false,
            current: 0.0,
            temp: 22.0,
        }
    }

    /// Open-circuit voltage of an LFP cell: steep at the ends, flat between.
    fn cell_ocv(soc: f64) -> f64 {
        if soc < 0.1 {
            3.0 + 2.0 * soc
        } else if soc < 0.9 {
            3.2 + 0.125 * (soc - 0.1)
        } else {
            3.3 + (soc - 0.9)
        }
    }

    /// Charge current limit in A: 50 A, tapering to 5 A above 90 %.
    fn charge_current_limit(&self) -> f64 {
        if self.soc < 0.9 {
            50.0
        } else {
            (50.0 - (self.soc - 0.9) / 0.1 * 45.0).max(5.0)
        }
    }

    /// Discharge current limit in A: 100 A, reduced below 25 %.
    fn discharge_current_limit(&self) -> f64 {
        if self.soc > 0.25 {
            100.0
        } else {
            (100.0 * self.soc / 0.25).max(10.0)
        }
    }

    /// Cell voltage under load, in V.
    fn cell_voltage(&self) -> f64 {
        let drop = self.current * CELL_RESISTANCE;
        Self::cell_ocv(self.soc) + if self.charging { drop } else { -drop }
    }

    fn step(&mut self) {
        let dt = PERIOD.as_secs_f64();
        self.t += dt;
        let target = if self.charging {
            self.charge_current_limit() * (0.95 + 0.05 * (self.t / 5.0).sin())
        } else {
            let load = 30.0 + 25.0 * (self.t / 6.0).sin() + 8.0 * (self.t * 1.7).sin();
            load.clamp(0.0, self.discharge_current_limit())
        };
        self.current = approach(self.current, target, 0.3);
        let charge_ah = self.current * dt * TIME_SCALE / 3600.0;
        let sign = if self.charging { 1.0 } else { -1.0 };
        self.soc = (self.soc + sign * charge_ah / CAPACITY_AH).clamp(0.0, 1.0);
        if self.charging && self.soc >= FULL {
            self.charging = false;
        } else if !self.charging && self.soc <= EMPTY {
            self.charging = true;
        }
        self.temp = approach(self.temp, 22.0 + self.current * 0.2, 0.01);
    }

    fn frames(&self) -> Vec<CanFrame> {
        let empty = [0u8; 8];
        let cell = self.cell_voltage();
        let (t, kelvin) = (self.t, 273.15);

        let mut soc = SimpBmsSoc::try_from(&empty[..]).expect("8 bytes");
        soc.set_soc_raw_val(to_u16(self.soc * 100.0));
        soc.set_soh_raw_val(99);
        let status = if self.charging {
            SimpBmsSocStatus::Charge
        } else {
            SimpBmsSocStatus::Drive
        };
        soc.set_status_raw_val(status.into());

        let mut pack = SimpBmsStatus::try_from(&empty[..]).expect("8 bytes");
        pack.set_voltage_raw_val(to_u16(cell * CELLS * 100.0));
        pack.set_current_raw_val(to_u16(self.current * 10.0));
        pack.set_temp_raw_val(to_u16(self.temp * 10.0));

        let mut high_low = SimpBmsHighLow::try_from(&empty[..]).expect("8 bytes");
        let spread_low = 0.006 + 0.002 * ((t / 9.0).sin() + 1.0);
        let spread_high = 0.008 + 0.0015 * ((t / 11.0).sin() + 1.0);
        high_low.set_min_cell_voltage_raw_val(to_u16((cell - spread_low) * 1000.0));
        high_low.set_max_cell_voltage_raw_val(to_u16((cell + spread_high) * 1000.0));
        high_low.set_min_temp_raw_val(to_u16(self.temp - 1.5 + kelvin));
        high_low.set_max_temp_raw_val(to_u16(self.temp + 2.5 + kelvin));

        let mut limits = SimpBmsLimits::try_from(&empty[..]).expect("8 bytes");
        limits.set_charge_voltage_raw_val(to_u16(3.55 * CELLS * 10.0));
        limits.set_charge_current_raw_val(to_u16(self.charge_current_limit() * 10.0));
        limits.set_discharge_voltage_raw_val(to_u16(2.8 * CELLS * 10.0));
        limits.set_discharge_current_raw_val(to_u16(self.discharge_current_limit() * 10.0));

        // No alarms or warnings.
        let warnings = SimpBmsWarnings::try_from(&empty[..]).expect("8 bytes");

        [
            CanFrame::new(SimpBmsLimits::MESSAGE_ID, limits.raw()),
            CanFrame::new(SimpBmsSoc::MESSAGE_ID, soc.raw()),
            CanFrame::new(SimpBmsStatus::MESSAGE_ID, pack.raw()),
            CanFrame::new(SimpBmsWarnings::MESSAGE_ID, warnings.raw()),
            CanFrame::new(SimpBmsHighLow::MESSAGE_ID, high_low.raw()),
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

impl Model for Bms {
    fn period(&self) -> Duration {
        PERIOD
    }

    /// The BMS doesn't listen.
    fn receive(&mut self, _: &CanFrame) {}

    fn tick(&mut self) -> Vec<CanFrame> {
        self.step();
        self.frames()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::can_messages::simp_bms::Messages;

    fn decode(frames: &[CanFrame]) -> Vec<Messages> {
        frames
            .iter()
            .map(|f| Messages::from_can_message(f.id(), f.data()).expect("decodes"))
            .collect()
    }

    #[test]
    fn sends_every_message_with_consistent_values() {
        let mut bms = Bms::new();
        for _ in 0..20 {
            bms.tick();
        }
        let messages = decode(&bms.tick());
        assert_eq!(messages.len(), 5);
        let mut cells = (0, 0);
        let mut pack_mv = 0.0;
        for m in &messages {
            match m {
                Messages::SimpBmsSoc(m) => {
                    assert!((20..=95).contains(&m.soc()), "{}", m.soc());
                    assert_eq!(m.status(), SimpBmsSocStatus::Drive);
                }
                Messages::SimpBmsStatus(m) => {
                    pack_mv = f64::from(m.voltage_raw_val()) * 10.0;
                    assert!((5..=600).contains(&m.current_raw_val()));
                }
                Messages::SimpBmsHighLow(m) => {
                    cells = (m.min_cell_voltage(), m.max_cell_voltage());
                    assert!((290..=320).contains(&m.min_temp()), "{} K", m.min_temp());
                }
                _ => {}
            }
        }
        let (min, max) = cells;
        assert!(3000 < min && min < max && max < 3500, "{min}..{max} mV");
        let average = pack_mv / CELLS;
        assert!(f64::from(min) < average && average < f64::from(max));
    }

    #[test]
    fn drives_down_then_charges_up() {
        let mut bms = Bms::new();
        let mut charged = false;
        // 20 simulated minutes: 80 % -> 20 % -> 95 % and back.
        for _ in 0..2400 {
            bms.tick();
            assert!((0.19..=0.96).contains(&bms.soc), "{}", bms.soc);
            charged |= bms.charging;
            if charged && !bms.charging {
                return;
            }
        }
        panic!("no full cycle; soc {} charging {}", bms.soc, bms.charging);
    }
}
