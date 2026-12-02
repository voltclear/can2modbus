//! Modbus TCP server (read-only for now), built on tokio-modbus.
//!
//! Clients read the [`Registers`] with function code 0x04 (Read Input
//! Registers). Input registers 0–1 (often written "30001"–"30002") hold the
//! sequence number of the latest heartbeat as a 32-bit value, high word first,
//! so a client can see the service is live: it goes up once per second. Other
//! function codes are answered with exception 0x01 (Illegal Function).
//!
//! The server runs on its own thread with a single-threaded tokio runtime, so
//! the rest of the program stays synchronous. Any unit (slave) ID is accepted.

use crate::{info, warning};
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_modbus::server::tcp::{accept_tcp_connection, Server};
use tokio_modbus::{ExceptionCode, Request, Response};

/// Default port. (The standard Modbus TCP port is 502.)
pub const DEFAULT_PORT: u16 = 512;
/// Default address: this computer only (loopback), port 512. Use `0.0.0.0` to
/// accept clients from the network.
pub const DEFAULT_BIND: SocketAddr =
    SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::LOCALHOST), DEFAULT_PORT);
/// Number of input registers served (addresses `0..INPUT_REGISTER_COUNT`).
pub const INPUT_REGISTER_COUNT: u16 = 16;
/// Input registers `SEQUENCE_REGISTER` and `SEQUENCE_REGISTER + 1`: sequence
/// number of the latest heartbeat (u32, high word first).
pub const SEQUENCE_REGISTER: u16 = 0;
/// Most registers one request may read (Modbus spec).
const MAX_READ: u16 = 125;

/// Register tables served to Modbus clients; shared with the bridge, which
/// writes them.
pub struct Registers {
    input: Mutex<Vec<u16>>,
}

impl Default for Registers {
    fn default() -> Self {
        Self {
            input: Mutex::new(vec![0; usize::from(INPUT_REGISTER_COUNT)]),
        }
    }
}

impl Registers {
    /// Sets an input register. Panics if `address` is out of range.
    pub fn set_input(&self, address: u16, value: u16) {
        self.input.lock().unwrap()[usize::from(address)] = value;
    }

    /// Sets two input registers to a 32-bit value, high word first (the
    /// usual Modbus order, "ABCD"). Panics if out of range.
    pub fn set_input_u32(&self, address: u16, value: u32) {
        let mut input = self.input.lock().unwrap();
        let start = usize::from(address);
        input[start] = (value >> 16) as u16;
        input[start + 1] = value as u16;
    }

    pub fn input(&self, address: u16) -> Option<u16> {
        self.input
            .lock()
            .unwrap()
            .get(usize::from(address))
            .copied()
    }

    /// `quantity` input registers from `address`, or the Modbus exception
    /// for an invalid request.
    pub fn read_input(&self, address: u16, quantity: u16) -> Result<Vec<u16>, ExceptionCode> {
        if quantity == 0 || quantity > MAX_READ {
            return Err(ExceptionCode::IllegalDataValue);
        }
        let start = usize::from(address);
        let end = start + usize::from(quantity);
        let input = self.input.lock().unwrap();
        input
            .get(start..end)
            .map(<[u16]>::to_vec)
            .ok_or(ExceptionCode::IllegalDataAddress)
    }
}

/// Answers one client's requests.
struct Service {
    registers: Arc<Registers>,
    requests: Arc<AtomicU64>,
}

impl tokio_modbus::server::Service for Service {
    type Request = Request<'static>;
    type Response = Response;
    type Exception = ExceptionCode;
    type Future = std::future::Ready<Result<Response, ExceptionCode>>;

    fn call(&self, request: Self::Request) -> Self::Future {
        self.requests.fetch_add(1, Ordering::Relaxed);
        let response = match request {
            Request::ReadInputRegisters(address, quantity) => self
                .registers
                .read_input(address, quantity)
                .map(Response::ReadInputRegisters),
            _ => Err(ExceptionCode::IllegalFunction),
        };
        std::future::ready(response)
    }
}

/// A running Modbus TCP server. Stops when dropped.
pub struct ModbusServer {
    local_addr: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl ModbusServer {
    /// Binds to `bind` and serves `registers`; counts each request in
    /// `requests`. Fails if the address can't be bound (e.g. in use, or a port
    /// below 1024 without the privilege on Linux).
    pub fn start(
        bind: SocketAddr,
        registers: Arc<Registers>,
        requests: Arc<AtomicU64>,
    ) -> io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()?;
        let listener = runtime
            .block_on(TcpListener::bind(bind))
            .map_err(|e| bind_error(bind, e))?;
        let local_addr = listener.local_addr()?;
        let (stop, stopped) = oneshot::channel::<()>();

        let thread = thread::Builder::new()
            .name("modbus".into())
            .spawn(move || {
                let on_connected = |stream, client: SocketAddr| {
                    info!("Modbus client {client} connected");
                    let result = accept_tcp_connection(stream, client, |_| {
                        Ok(Some(Service {
                            registers: Arc::clone(&registers),
                            requests: Arc::clone(&requests),
                        }))
                    });
                    async move { result }
                };
                let on_process_error = |e: io::Error| info!("Modbus client disconnected: {e}");
                let result = runtime.block_on(Server::new(listener).serve_until(
                    &on_connected,
                    on_process_error,
                    async {
                        let _ = stopped.await;
                    },
                ));
                if let Err(e) = result {
                    warning!("Modbus server stopped: {e}");
                }
                // Dropping the runtime here closes all client connections.
            })?;

        Ok(Self {
            local_addr,
            stop: Some(stop),
            thread: Some(thread),
        })
    }

    /// The address actually bound (differs from the requested one for port 0).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }
}

impl Drop for ModbusServer {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Adds the address, and a hint for the usual Linux problem with ports below 1024.
fn bind_error(bind: SocketAddr, e: io::Error) -> io::Error {
    let hint = if e.kind() == io::ErrorKind::PermissionDenied && bind.port() < 1024 {
        format!(
            " (ports below 1024 need root or CAP_NET_BIND_SERVICE on Linux; \
             or use e.g. --modbus-bind {}:1502)",
            bind.ip()
        )
    } else {
        String::new()
    };
    io::Error::new(e.kind(), format!("cannot listen on {bind}: {e}{hint}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpStream;

    #[test]
    fn read_input_ranges() {
        let registers = Registers::default();
        registers.set_input(1, 7);
        assert_eq!(registers.read_input(0, 2), Ok(vec![0, 7]));
        assert_eq!(
            registers
                .read_input(0, INPUT_REGISTER_COUNT)
                .map(|r| r.len()),
            Ok(usize::from(INPUT_REGISTER_COUNT))
        );
        assert_eq!(
            registers.read_input(INPUT_REGISTER_COUNT - 1, 2),
            Err(ExceptionCode::IllegalDataAddress)
        );
        assert_eq!(
            registers.read_input(0, 0),
            Err(ExceptionCode::IllegalDataValue)
        );
        assert_eq!(
            registers.read_input(u16::MAX, 1),
            Err(ExceptionCode::IllegalDataAddress)
        );
    }

    /// Sends one raw Modbus TCP request (transaction 1, unit 1) and returns the
    /// response PDU (function code onwards).
    fn request(addr: SocketAddr, pdu: &[u8]) -> Vec<u8> {
        let mut stream = TcpStream::connect(addr).unwrap();
        let len = (pdu.len() + 1) as u16;
        let mut adu = vec![0, 1, 0, 0];
        adu.extend_from_slice(&len.to_be_bytes());
        adu.push(1);
        adu.extend_from_slice(pdu);
        stream.write_all(&adu).unwrap();

        let mut header = [0u8; 7];
        stream.read_exact(&mut header).unwrap();
        assert_eq!(&header[..2], &[0, 1], "transaction id echoed");
        let len = usize::from(u16::from_be_bytes([header[4], header[5]])) - 1;
        let mut response = vec![0u8; len];
        stream.read_exact(&mut response).unwrap();
        response
    }

    #[test]
    fn serves_input_registers_over_tcp() {
        let registers = Arc::new(Registers::default());
        let requests = Arc::new(AtomicU64::new(0));
        let server = ModbusServer::start(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            Arc::clone(&registers),
            Arc::clone(&requests),
        )
        .unwrap();
        registers.set_input_u32(SEQUENCE_REGISTER, 0x1234_5678);

        // FC 0x04, address 0, quantity 2.
        assert_eq!(
            request(server.local_addr(), &[0x04, 0, 0, 0, 3]),
            [0x04, 6, 0x12, 0x34, 0x56, 0x78, 0, 0]
        );
        // Holding registers are not served: exception 0x01.
        assert_eq!(
            request(server.local_addr(), &[0x03, 0, 0, 0, 1]),
            [0x83, 0x01]
        );
        // Past the end: exception 0x02.
        assert_eq!(
            request(server.local_addr(), &[0x04, 0, 15, 0, 2]),
            [0x84, 0x02]
        );
        assert_eq!(requests.load(Ordering::Relaxed), 3);

        let addr = server.local_addr();
        drop(server);
        assert!(TcpStream::connect(addr).is_err(), "stopped when dropped");
    }

    #[test]
    fn reports_address_in_use() {
        let taken = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = taken.local_addr().unwrap();
        let err = ModbusServer::start(addr, Arc::default(), Arc::default())
            .err()
            .expect("port is taken");
        assert!(err.to_string().contains(&addr.to_string()), "{err}");
    }
}
