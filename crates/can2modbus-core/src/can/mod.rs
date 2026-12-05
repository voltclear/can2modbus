//! CAN bus access: one [`CanBus`] trait with a backend per kind of adapter.
//!
//! | Interface           | Backend                         | Platforms              |
//! |---------------------|---------------------------------|------------------------|
//! | `can0`, `vcan0`, …  | SocketCAN ([`socketcan`])       | Linux                  |
//! | `slcan`             | SLCAN, first CANable found      | Linux, macOS, Windows  |
//! | `slcan:<port>`      | SLCAN on that serial port       | Linux, macOS, Windows  |
//! | `sim`               | Simulated traffic, no hardware  | all                    |
//! | `bms-sim`           | Simulated SimpBMS ([`sim::bms`])| all                    |
//! | `inv-sim`           | Simulated DTI HV500 inverter    | all                    |
//!
//! `sim` sweeps every signal of the Modbus map compiled in through a range;
//! `bms-sim` and `inv-sim` model a device instead (see [`sim`]).
//!
//! SLCAN ([`slcan`]) is the text protocol of CANable-style USB adapters (e.g.
//! the MKS CANable 2.0 with its stock firmware), which show up as a serial
//! port: `COM5` on Windows, `/dev/cu.usbmodem…` on macOS, `/dev/ttyACM0` on
//! Linux. No driver is needed.
//!
//! Frames are [`CanFrame`]s, which implement [`embedded_can::Frame`], so they
//! can be passed straight to the code generated from the DBC files, e.g.
//! `can_messages::simp_bms::Messages::from_can_message(frame.id(), frame.data())`.
//!
//! Only classic CAN (up to 8 data bytes) is supported; see TODO.md for CAN FD.

pub mod sim;
pub mod slcan;
#[cfg(target_os = "linux")]
pub mod socketcan;

use embedded_can::{ExtendedId, Frame, Id, StandardId};
use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::str::FromStr;
use std::time::{Duration, Instant};

/// Default `--can-interface`, chosen at build time (`CAN_INTERFACE` in
/// `build-options.env`, see `scripts/config.sh`): SocketCAN `can0` on Linux and
/// the first CANable found over SLCAN elsewhere, unless chosen otherwise.
pub const DEFAULT_INTERFACE: &str = env!("CAN2MODBUS_DEFAULT_CAN_INTERFACE");

/// Bus bitrate used by SLCAN when none is given. SocketCAN interfaces are
/// configured outside this program (`ip link set can0 type can bitrate …`).
pub const DEFAULT_BITRATE: u32 = 500_000;

/// A classic CAN 2.0 frame (standard or extended ID, data or remote).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct CanFrame {
    id: Id,
    remote: bool,
    len: u8,
    data: [u8; 8],
}

impl CanFrame {
    /// Copies any [`embedded_can::Frame`] (e.g. a SocketCAN frame).
    pub fn from_frame(frame: &impl Frame) -> Self {
        let mut data = [0; 8];
        let len = frame.dlc().min(8);
        if !frame.is_remote_frame() {
            data[..len].copy_from_slice(&frame.data()[..len]);
        }
        Self {
            id: frame.id(),
            remote: frame.is_remote_frame(),
            len: len as u8,
            data,
        }
    }

    /// The CAN ID as a number, without the standard/extended distinction.
    pub fn raw_id(&self) -> u32 {
        match self.id {
            Id::Standard(id) => u32::from(id.as_raw()),
            Id::Extended(id) => id.as_raw(),
        }
    }
}

impl Frame for CanFrame {
    fn new(id: impl Into<Id>, data: &[u8]) -> Option<Self> {
        if data.len() > 8 {
            return None;
        }
        let mut bytes = [0; 8];
        bytes[..data.len()].copy_from_slice(data);
        Some(Self {
            id: id.into(),
            remote: false,
            len: data.len() as u8,
            data: bytes,
        })
    }

    fn new_remote(id: impl Into<Id>, dlc: usize) -> Option<Self> {
        if dlc > 8 {
            return None;
        }
        Some(Self {
            id: id.into(),
            remote: true,
            len: dlc as u8,
            data: [0; 8],
        })
    }

    fn is_extended(&self) -> bool {
        matches!(self.id, Id::Extended(_))
    }

    fn is_remote_frame(&self) -> bool {
        self.remote
    }

    fn id(&self) -> Id {
        self.id
    }

    fn dlc(&self) -> usize {
        usize::from(self.len)
    }

    /// Empty for remote frames.
    fn data(&self) -> &[u8] {
        if self.remote {
            &[]
        } else {
            &self.data[..usize::from(self.len)]
        }
    }
}

/// candump style: `123#DEADBEEF`, `18FEF1FE#01`, `123#R2`.
impl fmt::Display for CanFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.id {
            Id::Standard(id) => write!(f, "{:03X}#", id.as_raw())?,
            Id::Extended(id) => write!(f, "{:08X}#", id.as_raw())?,
        }
        if self.remote {
            return write!(f, "R{}", self.len);
        }
        for byte in self.data() {
            write!(f, "{byte:02X}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for CanFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CanFrame({self})")
    }
}

/// Builds a CAN ID from a raw number: standard if `extended` is false.
pub(crate) fn make_id(raw: u32, extended: bool) -> Option<Id> {
    if extended {
        ExtendedId::new(raw).map(Id::Extended)
    } else {
        u16::try_from(raw)
            .ok()
            .and_then(StandardId::new)
            .map(Id::Standard)
    }
}

/// A CAN bus connection. Blocking; meant to be owned by one worker thread.
pub trait CanBus: Send {
    /// Queues a frame for transmission.
    fn send(&mut self, frame: &CanFrame) -> io::Result<()>;

    /// Waits up to `timeout` for a frame; `Ok(None)` if none arrived.
    ///
    /// An error means the connection is broken (e.g. the USB adapter was
    /// unplugged); open the interface again to recover.
    fn recv(&mut self, timeout: Duration) -> io::Result<Option<CanFrame>>;
}

/// Which CAN backend to use, parsed from `--can-interface` (see the module docs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanInterface {
    /// A Linux SocketCAN network interface, e.g. `can0`.
    SocketCan(String),
    /// An SLCAN adapter on this serial port, or the first CANable found.
    Slcan(Option<String>),
    /// Simulated traffic, for trying things out without hardware.
    Simulated,
    /// A simulated SimpBMS ([`sim::bms`]).
    BmsSim,
    /// A simulated DTI HV500 motor inverter ([`sim::inverter`]).
    InverterSim,
}

impl CanInterface {
    /// Every `--can-interface` value that isn't a device name, for help texts.
    pub const SIMULATORS: [&str; 3] = ["sim", "bms-sim", "inv-sim"];
}

impl FromStr for CanInterface {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        match s {
            "" => Err("the CAN interface is empty".into()),
            "sim" => Ok(Self::Simulated),
            "bms-sim" => Ok(Self::BmsSim),
            "inv-sim" => Ok(Self::InverterSim),
            "slcan" => Ok(Self::Slcan(None)),
            _ => match s.strip_prefix("slcan:") {
                Some("") => Err("missing serial port after `slcan:`".into()),
                Some(port) => Ok(Self::Slcan(Some(port.into()))),
                None if cfg!(target_os = "linux") => Ok(Self::SocketCan(s.into())),
                None => Err(format!(
                    "`{s}`: SocketCAN is only available on Linux; \
                     use `slcan` or `slcan:<serial port>` for a CANable adapter"
                )),
            },
        }
    }
}

impl fmt::Display for CanInterface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SocketCan(name) => f.write_str(name),
            Self::Slcan(None) => f.write_str("slcan"),
            Self::Slcan(Some(port)) => write!(f, "slcan:{port}"),
            Self::Simulated => f.write_str("sim"),
            Self::BmsSim => f.write_str("bms-sim"),
            Self::InverterSim => f.write_str("inv-sim"),
        }
    }
}

/// Opens a CAN bus. `bitrate` is used by SLCAN ([`DEFAULT_BITRATE`] if
/// `None`); SocketCAN interfaces keep the bitrate the system configured.
pub fn open(interface: &CanInterface, bitrate: Option<u32>) -> io::Result<Box<dyn CanBus>> {
    let with_context = |e: io::Error| io::Error::new(e.kind(), format!("{interface}: {e}"));
    match interface {
        #[cfg(target_os = "linux")]
        CanInterface::SocketCan(name) => {
            if let Some(bitrate) = bitrate {
                crate::warning!(
                    "--can-bitrate {bitrate} is ignored for SocketCAN; set it with \
                     `ip link set {name} type can bitrate {bitrate}`"
                );
            }
            Ok(Box::new(
                socketcan::SocketCanBus::open(name).map_err(with_context)?,
            ))
        }
        #[cfg(not(target_os = "linux"))]
        CanInterface::SocketCan(_) => Err(with_context(io::Error::new(
            io::ErrorKind::Unsupported,
            "SocketCAN is only available on Linux",
        ))),
        CanInterface::Slcan(port) => Ok(Box::new(
            slcan::SlcanBus::open(port.as_deref(), bitrate.unwrap_or(DEFAULT_BITRATE))
                .map_err(with_context)?,
        )),
        CanInterface::Simulated => Ok(Box::new(SimulatedBus::new())),
        CanInterface::BmsSim => {
            check_map_for_simulator(interface, "database/SimpBMS.csv");
            #[cfg(can2modbus_dbc = "simp_bms")]
            return Ok(Box::new(sim::ModelBus::new(sim::bms::Bms::new())));
            #[cfg(not(can2modbus_dbc = "simp_bms"))]
            return Err(missing_dbc(interface, "SimpBMS.dbc"));
        }
        CanInterface::InverterSim => {
            check_map_for_simulator(interface, "database/inverter.csv");
            #[cfg(can2modbus_dbc = "inverter")]
            return Ok(Box::new(sim::ModelBus::new(sim::inverter::Inverter::new())));
            #[cfg(not(can2modbus_dbc = "inverter"))]
            return Err(missing_dbc(interface, "inverter.dbc"));
        }
    }
}

/// A simulator sends the frames of one DBC file; with another map compiled in
/// they show up nowhere, so say so.
fn check_map_for_simulator(interface: &CanInterface, map: &str) {
    if crate::MODBUS_MAP_FILE != map {
        crate::warning!(
            "{interface} simulates the device of {map}, but this build's Modbus map is {}: \
             its frames won't show in the map (choose {map} at build time)",
            crate::MODBUS_MAP_FILE
        );
    }
}

#[allow(dead_code)] // only when a simulator's DBC file is missing
fn missing_dbc(interface: &CanInterface, dbc: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!("{interface}: this build has no database/{dbc} to simulate"),
    )
}

/// Fake bus for `sim`. Receives:
/// - a counter frame (ID 0x7FF, u32 little-endian) every 50 ms;
/// - the messages of the Modbus map that the bridge doesn't send
///   ([`crate::modbus_map::SIM_MESSAGES`]) at their cycle time (1 s if not
///   set), with every signal sweeping through its range;
/// - every frame sent to it (loopback), so Modbus writes show up as received.
pub struct SimulatedBus {
    sources: Vec<SimSource>,
    loopback: VecDeque<CanFrame>,
}

struct SimSource {
    next_at: Instant,
    period: Duration,
    step: u64,
    /// Index into `SIM_MESSAGES`; `None` for the counter frame.
    message: Option<usize>,
}

impl SimulatedBus {
    pub const ID: u16 = 0x7FF;
    pub const PERIOD: Duration = Duration::from_millis(50);

    pub fn new() -> Self {
        let now = Instant::now();
        let counter = SimSource {
            next_at: now + Self::PERIOD,
            period: Self::PERIOD,
            step: 0,
            message: None,
        };
        let messages = crate::modbus_map::SIM_MESSAGES
            .iter()
            .enumerate()
            .map(|(i, message)| {
                let ms = if message.cycle_time_ms == 0 {
                    1000
                } else {
                    message.cycle_time_ms
                };
                let period = Duration::from_millis(u64::from(ms));
                SimSource {
                    // Staggered, so frames don't all arrive at once.
                    next_at: now + period + Duration::from_millis(7 * (i as u64 + 1)),
                    period,
                    step: 0,
                    message: Some(i),
                }
            });
        Self {
            sources: std::iter::once(counter).chain(messages).collect(),
            loopback: VecDeque::new(),
        }
    }
}

impl Default for SimulatedBus {
    fn default() -> Self {
        Self::new()
    }
}

impl CanBus for SimulatedBus {
    fn send(&mut self, frame: &CanFrame) -> io::Result<()> {
        self.loopback.push_back(*frame);
        Ok(())
    }

    fn recv(&mut self, timeout: Duration) -> io::Result<Option<CanFrame>> {
        if let Some(frame) = self.loopback.pop_front() {
            return Ok(Some(frame));
        }
        let now = Instant::now();
        // The earliest source; on a tie the first (the counter).
        let source = self
            .sources
            .iter_mut()
            .min_by_key(|s| s.next_at)
            .expect("the counter source always exists");
        if source.next_at > now + timeout {
            std::thread::sleep(timeout);
            return Ok(None);
        }
        std::thread::sleep(source.next_at.saturating_duration_since(now));
        source.next_at += source.period;
        source.step += 1;
        Ok(match source.message {
            None => {
                let id = StandardId::new(Self::ID).expect("valid standard ID");
                CanFrame::new(id, &(source.step as u32).to_le_bytes())
            }
            Some(i) => crate::modbus_map::simulate(i, source.step),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn std_frame(id: u16, data: &[u8]) -> CanFrame {
        CanFrame::new(StandardId::new(id).unwrap(), data).unwrap()
    }

    #[test]
    fn frame_accessors_and_display() {
        let frame = std_frame(0x123, &[0xDE, 0xAD]);
        assert_eq!(frame.raw_id(), 0x123);
        assert_eq!(frame.dlc(), 2);
        assert_eq!(frame.data(), &[0xDE, 0xAD]);
        assert!(!frame.is_extended());
        assert_eq!(frame.to_string(), "123#DEAD");

        let ext = CanFrame::new(ExtendedId::new(0x18FE_F1FE).unwrap(), &[1]).unwrap();
        assert!(ext.is_extended());
        assert_eq!(ext.to_string(), "18FEF1FE#01");

        let remote = CanFrame::new_remote(StandardId::new(0x10).unwrap(), 4).unwrap();
        assert!(remote.is_remote_frame());
        assert!(remote.data().is_empty());
        assert_eq!(remote.to_string(), "010#R4");

        assert!(CanFrame::new(StandardId::ZERO, &[0; 9]).is_none());
        assert_eq!(CanFrame::from_frame(&ext), ext);
    }

    #[test]
    fn parse_interface() {
        assert_eq!("sim".parse(), Ok(CanInterface::Simulated));
        assert_eq!("bms-sim".parse(), Ok(CanInterface::BmsSim));
        assert_eq!("inv-sim".parse(), Ok(CanInterface::InverterSim));
        for name in CanInterface::SIMULATORS {
            assert_eq!(name.parse::<CanInterface>().unwrap().to_string(), name);
        }
        assert_eq!("slcan".parse(), Ok(CanInterface::Slcan(None)));
        assert_eq!(
            "slcan:COM5".parse(),
            Ok(CanInterface::Slcan(Some("COM5".into())))
        );
        assert_eq!(
            "slcan:/dev/ttyACM0"
                .parse::<CanInterface>()
                .unwrap()
                .to_string(),
            "slcan:/dev/ttyACM0"
        );
        assert!("slcan:".parse::<CanInterface>().is_err());
        assert!("".parse::<CanInterface>().is_err());
        let can0 = "can0".parse::<CanInterface>();
        if cfg!(target_os = "linux") {
            assert_eq!(can0, Ok(CanInterface::SocketCan("can0".into())));
        } else {
            assert!(can0.is_err());
        }
        assert!(DEFAULT_INTERFACE.parse::<CanInterface>().is_ok());
    }

    #[test]
    fn simulated_bus_counts_and_loops_back() {
        let mut bus = open(&CanInterface::Simulated, None).unwrap();
        let first = bus.recv(Duration::from_millis(200)).unwrap().unwrap();
        let second = bus.recv(Duration::from_millis(200)).unwrap().unwrap();
        assert_eq!(first.raw_id(), u32::from(SimulatedBus::ID));
        assert_eq!(first.data(), &1u32.to_le_bytes());
        assert_eq!(second.data(), &2u32.to_le_bytes());

        let sent = std_frame(0x42, &[7]);
        bus.send(&sent).unwrap();
        assert_eq!(bus.recv(Duration::ZERO).unwrap(), Some(sent));
    }

    /// The generated DBC code accepts our frames.
    #[test]
    #[cfg(can2modbus_dbc = "simp_bms")]
    fn decodes_with_generated_dbc_code() {
        use crate::can_messages::simp_bms::{Messages, SimpBmsLimits};
        let frame = CanFrame::new(
            SimpBmsLimits::MESSAGE_ID,
            &[0x38, 0x02, 0xF4, 0x01, 0, 0, 0, 0],
        )
        .unwrap();
        let decoded = Messages::from_can_message(frame.id(), frame.data()).unwrap();
        assert!(matches!(decoded, Messages::SimpBmsLimits(_)));
    }
}
