//! Simulated devices on a fake bus, for trying the bridge without hardware:
//!
//! | Interface | Device                                   | DBC file            |
//! |-----------|------------------------------------------|---------------------|
//! | `bms-sim` | SimpBMS: a 16-cell LFP pack ([`bms`])    | `database/SimpBMS.dbc`   |
//! | `inv-sim` | DTI HV500 motor inverter ([`inverter`])  | `database/inverter.dbc`  |
//!
//! Unlike `sim`, which sweeps every mapped signal through a range, these model
//! the device: values that belong together move together, and the inverter
//! obeys the commands the bridge sends (Modbus writes to its holding registers
//! and coils). Each one sends the frames of its own DBC file, so pick the
//! matching Modbus map at build time (`SimpBMS.csv`, `inverter.csv`).

#[cfg(can2modbus_dbc = "simp_bms")]
pub mod bms;
#[cfg(can2modbus_dbc = "inverter")]
pub mod inverter;

use super::{CanBus, CanFrame};
use std::collections::VecDeque;
use std::io;
use std::time::{Duration, Instant};

/// A simulated device.
pub trait Model: Send {
    /// Time between two [`Model::tick`]s.
    fn period(&self) -> Duration;

    /// A frame another node (the bridge) sent on the bus.
    fn receive(&mut self, frame: &CanFrame);

    /// Advances the model by one period; returns the frames it sends.
    fn tick(&mut self) -> Vec<CanFrame>;
}

/// A bus with one simulated device on it. Frames the bridge sends go to the
/// device and also come back (loopback), as on a real bus with an echo.
pub struct ModelBus<M> {
    model: M,
    next_tick: Instant,
    queue: VecDeque<CanFrame>,
}

impl<M: Model> ModelBus<M> {
    pub fn new(model: M) -> Self {
        Self {
            next_tick: Instant::now() + model.period(),
            model,
            queue: VecDeque::new(),
        }
    }
}

impl<M: Model> CanBus for ModelBus<M> {
    fn send(&mut self, frame: &CanFrame) -> io::Result<()> {
        self.model.receive(frame);
        self.queue.push_back(*frame);
        Ok(())
    }

    fn recv(&mut self, timeout: Duration) -> io::Result<Option<CanFrame>> {
        if let Some(frame) = self.queue.pop_front() {
            return Ok(Some(frame));
        }
        let now = Instant::now();
        if self.next_tick > now + timeout {
            std::thread::sleep(timeout);
            return Ok(None);
        }
        std::thread::sleep(self.next_tick.saturating_duration_since(now));
        let period = self.model.period();
        self.next_tick += period;
        // Far behind (e.g. the machine slept): don't catch up tick by tick.
        if self.next_tick + period < Instant::now() {
            self.next_tick = Instant::now() + period;
        }
        self.queue.extend(self.model.tick());
        Ok(self.queue.pop_front())
    }
}

/// Moves `value` a fraction `rate` (0-1) of the way to `target`: a first-order
/// lag, for currents and temperatures that don't jump.
fn approach(value: f64, target: f64, rate: f64) -> f64 {
    value + (target - value) * rate.clamp(0.0, 1.0)
}

/// Rounds and clamps to an integer type's range.
fn to_i16(v: f64) -> i16 {
    v.round().clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
}

fn to_u16(v: f64) -> u16 {
    v.round().clamp(0.0, f64::from(u16::MAX)) as u16
}

fn to_i32(v: f64) -> i32 {
    v.round().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use embedded_can::{Frame, StandardId};

    /// Counts ticks; echoes nothing.
    struct Counter {
        ticks: u32,
        received: u32,
    }

    impl Model for Counter {
        fn period(&self) -> Duration {
            Duration::from_millis(10)
        }
        fn receive(&mut self, _: &CanFrame) {
            self.received += 1;
        }
        fn tick(&mut self) -> Vec<CanFrame> {
            self.ticks += 1;
            let id = StandardId::new(0x10).unwrap();
            vec![CanFrame::new(id, &[self.ticks as u8]).unwrap(); 2]
        }
    }

    #[test]
    fn bus_ticks_the_model_and_loops_back() {
        let mut bus = ModelBus::new(Counter {
            ticks: 0,
            received: 0,
        });
        assert_eq!(bus.recv(Duration::ZERO).unwrap(), None, "not due yet");
        let first = bus.recv(Duration::from_millis(100)).unwrap().unwrap();
        let second = bus.recv(Duration::ZERO).unwrap().unwrap();
        assert_eq!((first.data(), second.data()), (&[1][..], &[1][..]));

        let sent = CanFrame::new(StandardId::new(0x20).unwrap(), &[9]).unwrap();
        bus.send(&sent).unwrap();
        assert_eq!(bus.model.received, 1);
        assert_eq!(bus.recv(Duration::ZERO).unwrap(), Some(sent));
    }

    #[test]
    fn helpers() {
        assert_eq!(approach(0.0, 10.0, 0.5), 5.0);
        assert_eq!(approach(0.0, 10.0, 2.0), 10.0);
        assert_eq!(to_i16(1e9), i16::MAX);
        assert_eq!(to_u16(-3.0), 0);
        assert_eq!(to_i32(-2.6), -3);
    }
}
