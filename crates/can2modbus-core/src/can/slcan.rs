//! SLCAN backend: CAN over a serial port, for CANable-style USB adapters
//! (e.g. the MKS CANable 2.0 with its stock firmware) on Linux, macOS and
//! Windows.
//!
//! SLCAN (also called the LAWICEL protocol) is plain text, one command per
//! line, each ending in `\r`:
//!
//! | Command                 | Meaning                                         |
//! |-------------------------|-------------------------------------------------|
//! | `S0`…`S8`               | bitrate 10k, 20k, 50k, 100k, 125k, 250k, 500k, 750k, 1M |
//! | `O` / `C`               | open / close the channel                        |
//! | `tIIILDD…`              | data frame, 11-bit ID `III`, length `L`, data   |
//! | `TIIIIIIIILDD…`         | data frame, 29-bit ID                           |
//! | `rIIIL` / `RIIIIIIIIL`  | remote frames                                   |
//!
//! Received frames arrive in the same format. The adapter answers commands
//! with `\r` (OK) or BEL (error), and some firmware with `z`/`Z` after a
//! transmit; those are skipped. The serial port's baud rate is ignored by USB
//! adapters: the speed is that of USB. See TODO.md for the throughput limit of
//! the text format and for CAN FD.

use super::{make_id, CanBus, CanFrame};
use embedded_can::{Frame, Id};
use serialport::{SerialPort, SerialPortType};
use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

/// USB vendor/product ID of CANable adapters running the slcan firmware.
pub const CANABLE_VID: u16 = 0x16D0;
/// USB vendor/product ID of CANable adapters running the slcan firmware.
pub const CANABLE_PID: u16 = 0x117E;

/// Ignored by USB adapters, but must be set to something.
const BAUD_RATE: u32 = 115_200;
const WRITE_TIMEOUT: Duration = Duration::from_millis(500);
/// A line longer than this is garbage (the longest frame line is 27 bytes).
const MAX_LINE: usize = 64;

/// The `Sn` command for a bus bitrate in bit/s.
pub fn bitrate_command(bitrate: u32) -> io::Result<&'static str> {
    Ok(match bitrate {
        10_000 => "S0",
        20_000 => "S1",
        50_000 => "S2",
        100_000 => "S3",
        125_000 => "S4",
        250_000 => "S5",
        500_000 => "S6",
        750_000 => "S7",
        1_000_000 => "S8",
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "unsupported SLCAN bitrate {bitrate}; use 10000, 20000, 50000, 100000, \
                     125000, 250000, 500000, 750000 or 1000000"
                ),
            ))
        }
    })
}

/// Encodes a frame as an SLCAN line, including the trailing `\r`.
pub fn encode(frame: &CanFrame) -> String {
    let mut line = match (frame.id(), frame.is_remote_frame()) {
        (Id::Standard(id), false) => format!("t{:03X}", id.as_raw()),
        (Id::Standard(id), true) => format!("r{:03X}", id.as_raw()),
        (Id::Extended(id), false) => format!("T{:08X}", id.as_raw()),
        (Id::Extended(id), true) => format!("R{:08X}", id.as_raw()),
    };
    line.push(char::from(b'0' + frame.dlc() as u8));
    for byte in frame.data() {
        line.push_str(&format!("{byte:02X}"));
    }
    line.push('\r');
    line
}

/// Decodes one received line (without the `\r`).
///
/// `Ok(None)` for lines that aren't frames (command replies). Errors are
/// malformed lines and CAN FD frames, which aren't supported yet.
pub fn decode(line: &[u8]) -> Result<Option<CanFrame>, String> {
    let Some(&kind) = line.first() else {
        return Ok(None);
    };
    let (extended, remote) = match kind {
        b't' => (false, false),
        b'T' => (true, false),
        b'r' => (false, true),
        b'R' => (true, true),
        b'd' | b'D' | b'b' | b'B' => return Err("CAN FD frames are not supported yet".into()),
        // `z`/`Z` (transmit acknowledged), version replies, etc.
        _ => return Ok(None),
    };
    let text = std::str::from_utf8(&line[1..]).map_err(|_| "not ASCII".to_string())?;
    let id_len = if extended { 8 } else { 3 };
    let hex = |s: &str| u32::from_str_radix(s, 16).map_err(|_| format!("bad hex `{s}`"));

    let id_text = text.get(..id_len).ok_or("line too short")?;
    let id = make_id(hex(id_text)?, extended).ok_or(format!("bad CAN ID `{id_text}`"))?;
    let dlc = text
        .get(id_len..=id_len)
        .and_then(|d| d.parse::<usize>().ok())
        .filter(|&d| d <= 8)
        .ok_or("bad length")?;

    let rest = &text[id_len + 1..];
    let data_len = if remote { 0 } else { dlc * 2 };
    // Optional 4-digit timestamp (enabled with `Z1`) after the data.
    if rest.len() != data_len && rest.len() != data_len + 4 {
        return Err(format!("expected {dlc} data bytes"));
    }
    let frame = if remote {
        CanFrame::new_remote(id, dlc)
    } else {
        let mut data = [0u8; 8];
        for (i, byte) in data[..dlc].iter_mut().enumerate() {
            *byte = hex(&rest[i * 2..i * 2 + 2])? as u8;
        }
        CanFrame::new(id, &data[..dlc])
    };
    Ok(frame)
}

/// Splits the received byte stream into lines and decodes them.
#[derive(Default)]
pub struct Decoder {
    buffer: Vec<u8>,
}

impl Decoder {
    pub fn push(&mut self, bytes: &[u8]) {
        self.buffer.extend_from_slice(bytes);
    }

    /// Next complete frame in the buffer, if any. Lines that can't be decoded
    /// are logged at debug level and skipped.
    pub fn next_frame(&mut self) -> Option<CanFrame> {
        // `\r` ends a line; BEL is the adapter's "error" reply.
        while let Some(end) = self.buffer.iter().position(|&b| b == b'\r' || b == 0x07) {
            let line: Vec<u8> = self.buffer.drain(..=end).collect();
            match decode(&line[..end]) {
                Ok(Some(frame)) => return Some(frame),
                Ok(None) if line[end] == 0x07 => crate::debug!("SLCAN adapter replied: error"),
                Ok(None) => {}
                Err(e) => crate::debug!(
                    "SLCAN: skipped `{}`: {e}",
                    String::from_utf8_lossy(&line[..end])
                ),
            }
        }
        if self.buffer.len() > MAX_LINE {
            crate::debug!(
                "SLCAN: dropped {} bytes without line end",
                self.buffer.len()
            );
            self.buffer.clear();
        }
        None
    }
}

/// A serial port found by [`list_ports`].
#[derive(Debug, Clone)]
pub struct PortInfo {
    /// Name to use in `slcan:<name>`.
    pub name: String,
    /// USB product/manufacturer, if known.
    pub description: String,
    /// USB VID:PID matches a CANable with slcan firmware.
    pub is_canable: bool,
}

/// Lists the serial ports, CANable adapters first.
pub fn list_ports() -> io::Result<Vec<PortInfo>> {
    let mut ports: Vec<PortInfo> = serialport::available_ports()?
        .into_iter()
        // macOS lists each device twice; `/dev/cu.*` is the one to open.
        .filter(|p| !(cfg!(target_os = "macos") && p.port_name.starts_with("/dev/tty.")))
        .map(|p| {
            let (description, is_canable) = match &p.port_type {
                SerialPortType::UsbPort(usb) => (
                    format!(
                        "USB {:04x}:{:04x} {} {}",
                        usb.vid,
                        usb.pid,
                        usb.manufacturer.as_deref().unwrap_or(""),
                        usb.product.as_deref().unwrap_or("")
                    )
                    .trim_end()
                    .to_string(),
                    usb.vid == CANABLE_VID && usb.pid == CANABLE_PID,
                ),
                SerialPortType::PciPort => ("PCI".into(), false),
                SerialPortType::BluetoothPort => ("Bluetooth".into(), false),
                SerialPortType::Unknown => (String::new(), false),
            };
            PortInfo {
                name: p.port_name,
                description,
                is_canable,
            }
        })
        .collect();
    ports.sort_by_key(|p| !p.is_canable);
    Ok(ports)
}

/// The port of the only CANable plugged in.
fn find_canable() -> io::Result<String> {
    let ports = list_ports()?;
    let canables: Vec<&PortInfo> = ports.iter().filter(|p| p.is_canable).collect();
    match canables.as_slice() {
        [only] => Ok(only.name.clone()),
        [] => {
            let names: Vec<&str> = ports.iter().map(|p| p.name.as_str()).collect();
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "no CANable adapter (USB {CANABLE_VID:04x}:{CANABLE_PID:04x}) found; \
                     name the port with slcan:<port> (serial ports: {})",
                    if names.is_empty() {
                        "none".to_string()
                    } else {
                        names.join(", ")
                    }
                ),
            ))
        }
        several => {
            let names: Vec<&str> = several.iter().map(|p| p.name.as_str()).collect();
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "several CANable adapters found ({}); choose one with slcan:<port>",
                    names.join(", ")
                ),
            ))
        }
    }
}

pub struct SlcanBus {
    port: Box<dyn SerialPort>,
    decoder: Decoder,
}

impl SlcanBus {
    /// Opens the adapter on `port` (or the only CANable found) and starts the
    /// bus at `bitrate`.
    pub fn open(port: Option<&str>, bitrate: u32) -> io::Result<Self> {
        let speed = bitrate_command(bitrate)?;
        let name = match port {
            Some(name) => name.to_string(),
            None => find_canable()?,
        };
        let port = serialport::new(&name, BAUD_RATE)
            .timeout(WRITE_TIMEOUT)
            .open()
            .map_err(|e| {
                let e = io::Error::from(e);
                if port.is_some() {
                    e
                } else {
                    // Auto-detected: say which port failed.
                    io::Error::new(e.kind(), format!("{name}: {e}"))
                }
            })?;
        let mut bus = Self {
            port,
            decoder: Decoder::default(),
        };
        // Close first, in case a previous run left the channel open; the
        // bitrate can only be changed while it is closed.
        bus.command("C")?;
        bus.command(speed)?;
        bus.command("O")?;
        crate::notice!("SLCAN adapter on {name} open at {bitrate} bit/s");
        Ok(bus)
    }

    fn command(&mut self, command: &str) -> io::Result<()> {
        self.port.set_timeout(WRITE_TIMEOUT)?;
        self.port.write_all(command.as_bytes())?;
        self.port.write_all(b"\r")?;
        self.port.flush()
    }
}

impl CanBus for SlcanBus {
    fn send(&mut self, frame: &CanFrame) -> io::Result<()> {
        self.port.set_timeout(WRITE_TIMEOUT)?;
        self.port.write_all(encode(frame).as_bytes())?;
        self.port.flush()
    }

    fn recv(&mut self, timeout: Duration) -> io::Result<Option<CanFrame>> {
        let deadline = Instant::now() + timeout;
        let mut chunk = [0u8; 256];
        loop {
            if let Some(frame) = self.decoder.next_frame() {
                return Ok(Some(frame));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            self.port.set_timeout(left)?;
            match self.port.read(&mut chunk) {
                // serialport reports "no data" as TimedOut, so 0 bytes is the end.
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "serial port closed (adapter unplugged?)",
                    ))
                }
                Ok(n) => self.decoder.push(&chunk[..n]),
                Err(e) if e.kind() == io::ErrorKind::TimedOut => return Ok(None),
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for SlcanBus {
    fn drop(&mut self) {
        let _ = self.command("C");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use embedded_can::{ExtendedId, StandardId};

    fn std_frame(id: u16, data: &[u8]) -> CanFrame {
        CanFrame::new(StandardId::new(id).unwrap(), data).unwrap()
    }

    #[test]
    fn bitrates() {
        assert_eq!(bitrate_command(500_000).unwrap(), "S6");
        assert_eq!(bitrate_command(1_000_000).unwrap(), "S8");
        assert!(bitrate_command(123).is_err());
    }

    #[test]
    fn encode_frames() {
        assert_eq!(encode(&std_frame(0x123, &[0xDE, 0xAD])), "t1232DEAD\r");
        assert_eq!(encode(&std_frame(0x7FF, &[])), "t7FF0\r");
        let ext = CanFrame::new(ExtendedId::new(0x18FE_F1FE).unwrap(), &[1, 2]).unwrap();
        assert_eq!(encode(&ext), "T18FEF1FE20102\r");
        let remote = CanFrame::new_remote(StandardId::new(0x10).unwrap(), 8).unwrap();
        assert_eq!(encode(&remote), "r0108\r");
    }

    #[test]
    fn decode_round_trips() {
        let frames = [
            std_frame(0x123, &[0xDE, 0xAD, 0xBE, 0xEF, 0, 1, 2, 3]),
            std_frame(0, &[]),
            CanFrame::new(ExtendedId::MAX, &[0xFF]).unwrap(),
            CanFrame::new_remote(ExtendedId::new(0x1234).unwrap(), 3).unwrap(),
        ];
        for frame in frames {
            let line = encode(&frame);
            let line = line.trim_end_matches('\r');
            assert_eq!(decode(line.as_bytes()), Ok(Some(frame)), "{line}");
        }
    }

    #[test]
    fn decode_accepts_lowercase_and_timestamps() {
        let frame = std_frame(0x1AB, &[0xCD]);
        assert_eq!(decode(b"t1ab1cd"), Ok(Some(frame)));
        assert_eq!(decode(b"t1AB1CD1F2E"), Ok(Some(frame)));
    }

    #[test]
    fn decode_rejects_bad_lines() {
        for line in [
            &b"t12"[..],     // too short
            b"t8001AA",      // ID above 0x7FF
            b"t1239",        // length above 8
            b"t1232AA",      // data missing
            b"t12G1AA",      // not hex
            b"T200000001AA", // ID above 0x1FFFFFFF
            b"d1231AA",      // CAN FD
        ] {
            assert!(decode(line).is_err(), "{}", String::from_utf8_lossy(line));
        }
        // Replies are not frames.
        assert_eq!(decode(b""), Ok(None));
        assert_eq!(decode(b"z"), Ok(None));
        assert_eq!(decode(b"V1013"), Ok(None));
    }

    #[test]
    fn decoder_splits_stream() {
        let mut decoder = Decoder::default();
        decoder.push(b"\r\x07t1231");
        assert_eq!(decoder.next_frame(), None); // incomplete
        decoder.push(b"AA\rgarbage\rt4560\r");
        assert_eq!(decoder.next_frame(), Some(std_frame(0x123, &[0xAA])));
        assert_eq!(decoder.next_frame(), Some(std_frame(0x456, &[])));
        assert_eq!(decoder.next_frame(), None);

        decoder.push(&[b'x'; MAX_LINE + 1]);
        assert_eq!(decoder.next_frame(), None);
        decoder.push(b"t1110\r");
        assert_eq!(decoder.next_frame(), Some(std_frame(0x111, &[])));
    }
}
