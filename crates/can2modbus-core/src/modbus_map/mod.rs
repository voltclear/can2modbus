//! Modbus map: which DBC signals the Modbus server serves, and where.
//!
//! Each `dbc/<name>.dbc` file may have a map file next to it, `dbc/<name>.csv`
//! (format in README.md, "Modbus map"). One is chosen at build time
//! (BUILD.md). `build.rs` checks it against its DBC file, fails the build on
//! any mistake, and generates `generated/mod.rs` (not committed) with:
//!
//! - [`POINTS`]: one [`Point`] per row of the map file;
//! - `decode`: reads the mapped signals' raw values from a received frame with
//!   the dbc-codegen code in `can_messages`;
//! - [`TX_MESSAGES`] and `encode`: CAN messages that carry writable signals,
//!   built from the values Modbus clients wrote;
//! - [`SIM_MESSAGES`] and `simulate`: made-up traffic for the `sim` interface.
//!
//! [`ModbusMap`] keeps the Modbus tables up to date from received frames,
//! accepts client writes, and says when to send which frame.

#[rustfmt::skip]
#[allow(clippy::all, clippy::pedantic, unused, unreachable_patterns)]
mod generated;
pub(crate) use generated::simulate;
pub use generated::{POINTS, SIM_MESSAGES, TX_MESSAGES};

use crate::can::CanFrame;
use crate::modbus::{Registers, Table, WriteHandler};
use embedded_can::Frame;
use serde::Serialize;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_modbus::ExceptionCode;

/// How a signal is stored in Modbus.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DataType {
    /// One coil or input status (0/1).
    Bool,
    U16,
    I16,
    U32,
    I32,
    /// IEEE 754 single precision.
    F32,
}

impl DataType {
    /// Number of addresses (registers or bits) the value takes.
    pub const fn registers(self) -> u16 {
        match self {
            DataType::Bool | DataType::U16 | DataType::I16 => 1,
            DataType::U32 | DataType::I32 | DataType::F32 => 2,
        }
    }
}

/// Order of the two registers of a 32-bit value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WordOrder {
    /// High word at the lower address ("ABCD"), the usual Modbus order.
    HighFirst,
    /// Low word at the lower address ("CDAB").
    LowFirst,
}

/// One mapped signal: a row of a map file.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Point {
    pub table: Table,
    /// First address (0-based).
    pub address: u16,
    pub data_type: DataType,
    pub word_order: WordOrder,
    /// Register value = physical value × `scale`; `None` for the raw CAN value.
    pub scale: Option<f64>,
    /// `Source.Signal` as written in the map file.
    pub name: &'static str,
    /// Transmitting node in the DBC file (`Vector__XXX` if none).
    pub source: &'static str,
    pub message: &'static str,
    pub signal_name: &'static str,
    /// CAN ID without the extended-frame flag.
    pub can_id: u32,
    pub extended: bool,
    pub dbc_file: &'static str,
    pub map_file: &'static str,
    /// Line in the map file.
    pub line: u32,
    pub unit: &'static str,
    /// From the map file, else the DBC comment.
    pub description: &'static str,
    /// Physical value = raw × factor + offset.
    pub factor: f64,
    pub offset: f64,
    /// Physical range from the DBC; not checked if `min >= max`.
    pub min: f64,
    pub max: f64,
    /// Range of the raw value (from the signal's size and sign).
    pub raw_min: f64,
    pub raw_max: f64,
    /// `GenMsgCycleTime` of the message; 0 if not set.
    pub cycle_time_ms: u32,
    /// Multiplexor value of the signal's group, if it is multiplexed.
    pub multiplexed: Option<u64>,
    /// Value descriptions (`VAL_`).
    pub values: &'static [(i64, &'static str)],
    /// Distinct DBC signal, shared by points that map the same signal.
    #[serde(skip)]
    pub signal: usize,
    /// Index into [`TX_MESSAGES`] for writable points.
    #[serde(skip)]
    pub tx_message: Option<usize>,
}

impl Point {
    pub const fn registers(&self) -> u16 {
        self.data_type.registers()
    }

    pub const fn writable(&self) -> bool {
        self.table.writable()
    }

    pub fn physical(&self, raw: f64) -> f64 {
        raw * self.factor + self.offset
    }

    /// The Modbus words for a raw CAN value.
    pub fn to_words(&self, raw: f64) -> Vec<u16> {
        let value = match self.scale {
            Some(scale) => self.physical(raw) * scale,
            None => raw,
        };
        // Float-to-int `as` casts saturate, so out-of-range values clamp.
        let bits32 = |v: u32| self.split(v);
        match self.data_type {
            DataType::Bool => vec![u16::from(raw != 0.0)],
            DataType::U16 => vec![value.round() as u16],
            DataType::I16 => vec![value.round() as i16 as u16],
            DataType::U32 => bits32(value.round() as u32),
            DataType::I32 => bits32(value.round() as i32 as u32),
            DataType::F32 => bits32((value as f32).to_bits()),
        }
    }

    fn split(&self, v: u32) -> Vec<u16> {
        let (high, low) = ((v >> 16) as u16, v as u16);
        match self.word_order {
            WordOrder::HighFirst => vec![high, low],
            WordOrder::LowFirst => vec![low, high],
        }
    }

    fn join(&self, words: &[u16]) -> u32 {
        let (high, low) = match self.word_order {
            WordOrder::HighFirst => (words[0], words[1]),
            WordOrder::LowFirst => (words[1], words[0]),
        };
        u32::from(high) << 16 | u32::from(low)
    }

    /// The raw CAN value for Modbus words written by a client. Exception 03
    /// (Illegal Data Value) if it is outside the signal's DBC range or doesn't
    /// fit the signal.
    pub fn raw_from_words(&self, words: &[u16]) -> Result<i64, ExceptionCode> {
        let value = match self.data_type {
            DataType::Bool => return Ok(i64::from(words[0] != 0)),
            DataType::U16 => f64::from(words[0]),
            DataType::I16 => f64::from(words[0] as i16),
            DataType::U32 => f64::from(self.join(words)),
            DataType::I32 => f64::from(self.join(words) as i32),
            DataType::F32 => f64::from(f32::from_bits(self.join(words))),
        };
        let raw = match self.scale {
            Some(scale) => ((value / scale - self.offset) / self.factor).round(),
            None => value.round(),
        };
        let physical = self.physical(raw);
        // Allow for rounding: half a step outside the range is still in it.
        let slack = self.factor.abs() / 2.0;
        let in_range =
            self.min >= self.max || (physical >= self.min - slack && physical <= self.max + slack);
        if !raw.is_finite() || !in_range || raw < self.raw_min || raw > self.raw_max {
            return Err(ExceptionCode::IllegalDataValue);
        }
        Ok(raw as i64)
    }

    /// Physical value for display, e.g. "350.2 V" or "Charging".
    pub fn describe(&self, raw: f64) -> String {
        let value = self.value_text(raw);
        if self.unit.is_empty() || self.values.iter().any(|(v, _)| *v as f64 == raw) {
            value
        } else {
            format!("{value} {}", self.unit)
        }
    }

    /// The value without its unit, e.g. "350.2" or "Charging".
    pub fn value_text(&self, raw: f64) -> String {
        if let Some((_, name)) = self.values.iter().find(|(v, _)| *v as f64 == raw) {
            return (*name).to_string();
        }
        // As many decimals as the DBC resolution has, e.g. 2 for 0.05.
        let decimals = if self.factor == 0.0 {
            0
        } else {
            (-self.factor.abs().log10()).ceil().clamp(0.0, 9.0) as usize
        };
        format!("{:.*}", decimals, self.physical(raw))
    }
}

/// A CAN message the bridge sends because it carries writable signals.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TxMessage {
    pub name: &'static str,
    pub can_id: u32,
    pub extended: bool,
    /// Sent every this many ms once a client has written one of its signals;
    /// 0 = only when written.
    pub cycle_time_ms: u32,
}

/// A message the `sim` interface makes up.
#[derive(Debug)]
pub struct SimMessage {
    pub name: &'static str,
    pub cycle_time_ms: u32,
}

/// Raw value that sweeps up and down between `lo` and `hi` (period 100 steps),
/// for simulated traffic. `phase` shifts it so signals don't move in step.
pub(crate) fn sim_sweep(lo: i64, hi: i64, step: u64, phase: u64) -> i64 {
    let t = ((step + phase) % 100) as i64;
    let up = if t < 50 { t } else { 100 - t };
    lo + ((hi as i128 - lo as i128) * i128::from(up) / 50) as i64
}

/// Cycles through the values of a value table, a few steps each.
pub(crate) fn sim_pick(values: &[i64], step: u64, phase: u64) -> i64 {
    values[((step / 10 + phase) % values.len() as u64) as usize]
}

/// Live statistics of one point, for the UI.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PointLive {
    /// Received CAN frames that updated it.
    pub rx: u64,
    /// CAN frames sent with it (writable points).
    pub tx: u64,
    /// Modbus client writes to it.
    pub writes: u64,
    /// Current value without the unit, e.g. "350.2"; `null` until known.
    pub value: Option<String>,
    /// What set the current value last: a received CAN frame or a Modbus
    /// client write; `null` until known.
    pub updated_by: Option<UpdatedBy>,
    /// Current Modbus words.
    pub words: Vec<u16>,
    /// Milliseconds since the last received update.
    pub rx_age_ms: Option<u64>,
}

/// See [`PointLive::updated_by`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdatedBy {
    Can,
    Modbus,
}

#[derive(Default)]
struct PointState {
    rx: u64,
    tx: u64,
    writes: u64,
    raw: Option<f64>,
    updated_by: Option<UpdatedBy>,
    last_rx: Option<Instant>,
}

/// Locked after the registers (`Registers::lock`) where both are needed.
struct State {
    points: Vec<PointState>,
    /// Raw value per signal, as last written by a client.
    tx_raw: Vec<Option<i64>>,
    /// When each TX message is sent next; `None` = not sending.
    tx_next: Vec<Option<Instant>>,
}

/// Keeps the Modbus tables in sync with the CAN bus according to [`POINTS`].
pub struct ModbusMap {
    registers: Arc<Registers>,
    /// Points per signal id.
    by_signal: Vec<Vec<usize>>,
    state: Mutex<State>,
}

impl ModbusMap {
    pub fn new(registers: Arc<Registers>) -> Self {
        let signals = POINTS.iter().map(|p| p.signal + 1).max().unwrap_or(0);
        let mut by_signal = vec![Vec::new(); signals];
        for (i, point) in POINTS.iter().enumerate() {
            by_signal[point.signal].push(i);
        }
        Self {
            registers,
            by_signal,
            state: Mutex::new(State {
                points: POINTS.iter().map(|_| PointState::default()).collect(),
                tx_raw: vec![None; signals],
                tx_next: vec![None; TX_MESSAGES.len()],
            }),
        }
    }

    pub fn registers(&self) -> &Arc<Registers> {
        &self.registers
    }

    /// Updates the points mapped from a received frame. Returns how many.
    pub fn on_frame(&self, frame: &CanFrame) -> usize {
        if frame.is_remote_frame() {
            return 0;
        }
        let mut decoded = Vec::new();
        generated::decode(frame.id(), frame.data(), &mut |signal, raw| {
            decoded.push((signal, raw));
        });
        if decoded.is_empty() {
            return 0;
        }
        let now = Instant::now();
        let mut registers = self.registers.lock();
        let mut state = self.state.lock().unwrap();
        let mut updated = 0;
        for (signal, raw) in decoded {
            for &i in &self.by_signal[signal] {
                let point = &POINTS[i];
                registers.set(point.table, point.address, &point.to_words(raw));
                let s = &mut state.points[i];
                s.rx += 1;
                // A frame repeating the value a client wrote (e.g. our own
                // frame looped back) doesn't change who set it.
                if s.raw != Some(raw) || s.updated_by.is_none() {
                    s.updated_by = Some(UpdatedBy::Can);
                }
                s.raw = Some(raw);
                s.last_rx = Some(now);
                updated += 1;
            }
        }
        updated
    }

    /// Frames due at `now`: each TX message once a client wrote one of its
    /// signals, then every cycle time.
    pub fn due_frames(&self, now: Instant) -> Vec<CanFrame> {
        let mut state = self.state.lock().unwrap();
        let mut frames = Vec::new();
        for (k, message) in TX_MESSAGES.iter().enumerate() {
            let Some(at) = state.tx_next[k] else {
                continue;
            };
            if at > now {
                continue;
            }
            match generated::encode(k, &state.tx_raw) {
                Some(frame) => frames.push(frame),
                None => crate::warning!("cannot encode CAN message {}", message.name),
            }
            for (i, point) in POINTS.iter().enumerate() {
                if point.tx_message == Some(k) {
                    state.points[i].tx += 1;
                }
            }
            state.tx_next[k] = (message.cycle_time_ms > 0).then(|| {
                let next = at + Duration::from_millis(u64::from(message.cycle_time_ms));
                // After a stall, carry on from now instead of catching up.
                next.max(now)
            });
        }
        frames
    }

    /// Time until the next frame is due, if any is scheduled.
    pub fn next_due(&self, now: Instant) -> Option<Duration> {
        let state = self.state.lock().unwrap();
        state
            .tx_next
            .iter()
            .flatten()
            .map(|at| at.saturating_duration_since(now))
            .min()
    }

    /// Live statistics, in the order of [`POINTS`].
    pub fn live(&self) -> Vec<PointLive> {
        let now = Instant::now();
        // Registers first, then state: the same order as on_frame() and
        // write(), or they deadlock.
        let registers = self.registers.lock();
        let state = self.state.lock().unwrap();
        POINTS
            .iter()
            .zip(&state.points)
            .map(|(point, s)| PointLive {
                rx: s.rx,
                tx: s.tx,
                writes: s.writes,
                value: s.raw.map(|raw| point.value_text(raw)),
                updated_by: s.updated_by,
                words: registers.get(point.table, point.address, point.registers()),
                rx_age_ms: s
                    .last_rx
                    .map(|t| now.saturating_duration_since(t).as_millis() as u64),
            })
            .collect()
    }
}

impl WriteHandler for ModbusMap {
    fn write(&self, table: Table, address: u16, values: &[u16]) -> Result<(), ExceptionCode> {
        let start = u32::from(address);
        let end = start + values.len() as u32;
        let span = |p: &Point| {
            (
                u32::from(p.address),
                u32::from(p.address) + u32::from(p.registers()),
            )
        };
        let hits: Vec<usize> = (0..POINTS.len())
            .filter(|&i| {
                let (a, b) = span(&POINTS[i]);
                POINTS[i].table == table && POINTS[i].writable() && a < end && b > start
            })
            .collect();
        let covered = |addr: u32| {
            hits.iter().any(|&i| {
                let (a, b) = span(&POINTS[i]);
                (a..b).contains(&addr)
            })
        };
        if !(start..end).all(covered) {
            return Err(ExceptionCode::IllegalDataAddress);
        }

        let mut registers = self.registers.lock();
        // Check every point before changing anything.
        let mut raws = Vec::with_capacity(hits.len());
        for &i in &hits {
            let point = &POINTS[i];
            let mut words = registers.get(table, point.address, point.registers());
            for (k, word) in words.iter_mut().enumerate() {
                let addr = u32::from(point.address) + k as u32;
                if (start..end).contains(&addr) {
                    *word = values[(addr - start) as usize];
                }
            }
            raws.push((i, point.raw_from_words(&words)?));
        }

        let now = Instant::now();
        let mut state = self.state.lock().unwrap();
        for (i, raw) in raws {
            let point = &POINTS[i];
            crate::debug!(
                "Modbus write {} = {}",
                point.name,
                point.describe(raw as f64)
            );
            state.points[i].writes += 1;
            state.tx_raw[point.signal] = Some(raw);
            if let Some(k) = point.tx_message {
                state.tx_next[k] = Some(now);
            }
            // Every point of this signal shows the new value.
            for &j in &self.by_signal[point.signal] {
                let other = &POINTS[j];
                registers.set(other.table, other.address, &other.to_words(raw as f64));
                state.points[j].raw = Some(raw as f64);
                state.points[j].updated_by = Some(UpdatedBy::Modbus);
            }
        }
        Ok(())
    }
}

/// Written for the map in `dbc/example.csv`: run when it is the one compiled
/// in (see build.rs).
#[cfg(all(test, can2modbus_example_map))]
mod tests;
