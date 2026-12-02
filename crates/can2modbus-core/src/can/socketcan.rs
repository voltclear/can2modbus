//! Linux SocketCAN backend (`can0`, `vcan0`, …).
//!
//! The interface must already exist and be up, with its bitrate configured by
//! the system, e.g.:
//!
//! ```text
//! sudo ip link set can0 type can bitrate 500000
//! sudo ip link set can0 up
//! ```
//!
//! USB adapters work too: candleLight firmware appears as `can0` by itself
//! (gs_usb driver); SLCAN firmware can be attached with
//! `sudo slcand -o -s6 /dev/ttyACM0 can0` (or use the `slcan` backend directly).

use super::{CanBus, CanFrame};
use embedded_can::Frame;
use socketcan::{CanSocket, EmbeddedFrame, Socket};
use std::io;
use std::time::Duration;

pub struct SocketCanBus {
    socket: CanSocket,
    read_timeout: Option<Duration>,
}

impl SocketCanBus {
    pub fn open(name: &str) -> io::Result<Self> {
        Ok(Self {
            socket: CanSocket::open(name)?,
            read_timeout: None,
        })
    }
}

impl CanBus for SocketCanBus {
    fn send(&mut self, frame: &CanFrame) -> io::Result<()> {
        let frame = if frame.is_remote_frame() {
            socketcan::CanFrame::new_remote(frame.id(), frame.dlc())
        } else {
            EmbeddedFrame::new(frame.id(), frame.data())
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid CAN frame"))?;
        self.socket.write_frame(&frame)
    }

    fn recv(&mut self, timeout: Duration) -> io::Result<Option<CanFrame>> {
        // A zero timeout means "block forever" to the socket; use 1 ms instead.
        let timeout = timeout.max(Duration::from_millis(1));
        if self.read_timeout != Some(timeout) {
            self.socket.set_read_timeout(timeout)?;
            self.read_timeout = Some(timeout);
        }
        match self.socket.read_frame() {
            Ok(socketcan::CanFrame::Error(e)) => {
                // Only delivered if error frames were enabled with a filter.
                crate::debug!("CAN error frame: {e:?}");
                Ok(None)
            }
            Ok(frame) => Ok(Some(CanFrame::from_frame(&frame))),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
}
