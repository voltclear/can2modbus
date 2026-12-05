//! Modbus TCP server, built on tokio-modbus.
//!
//! Serves the four Modbus tables held in [`Registers`]:
//!
//! | Table              | Read          | Write                     |
//! |--------------------|---------------|---------------------------|
//! | Coils              | 01            | 05 (single), 15 (multiple)|
//! | Discrete inputs    | 02            | —                         |
//! | Holding registers  | 03            | 06 (single), 16 (multiple)|
//! | Input registers    | 04            | —                         |
//!
//! Any address can be read; addresses without data read as 0, so clients may
//! read any range (many default to 10, 40 or 100 registers). Writes go to a
//! [`WriteHandler`] (the Modbus map, which turns them into CAN frames), which
//! accepts only addresses that are mapped to writable signals.
//!
//! Input registers 0–1 (often written "30001"–"30002") hold the sequence
//! number of the latest heartbeat as a 32-bit value, high word first, so a
//! client can see the service is live: it goes up once per second.
//!
//! The server runs on its own thread with a single-threaded tokio runtime, so
//! the rest of the program stays synchronous. Any unit (slave) ID is accepted.

use crate::{debug, info, warning};
use serde::Serialize;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_modbus::server::tcp::{accept_tcp_connection, Server};
use tokio_modbus::{ExceptionCode, Request, Response};

/// Default port: the standard Modbus TCP port.
pub const DEFAULT_PORT: u16 = 502;
/// Default address, chosen at build time (`MODBUS_BIND` in
/// `build-options.env`, see `scripts/config.sh`): `0.0.0.0:502` (every
/// network interface) unless chosen otherwise, e.g. `127.0.0.1:502` for this
/// computer only. `--modbus-bind` still overrides it at run time.
pub const DEFAULT_BIND_TEXT: &str = env!("CAN2MODBUS_DEFAULT_MODBUS_BIND");

/// [`DEFAULT_BIND_TEXT`] as an address.
pub fn default_bind() -> SocketAddr {
    DEFAULT_BIND_TEXT.parse().expect("checked by build.rs")
}
/// Input registers `SEQUENCE_REGISTER` and `SEQUENCE_REGISTER + 1`: sequence
/// number of the latest heartbeat (u32, high word first).
pub const SEQUENCE_REGISTER: u16 = 0;
/// Most registers one read request may ask for (Modbus spec).
const MAX_READ_REGISTERS: u16 = 125;
/// Most coils / discrete inputs one read request may ask for (Modbus spec).
const MAX_READ_BITS: u16 = 2000;
/// Number of addresses in each table.
const TABLE_SIZE: usize = 1 << 16;

/// The four Modbus tables. Each has its own addresses 0–65535.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Table {
    /// Read/write bits (functions 01, 05, 15). "0xxxx" in client software.
    Coil,
    /// Read-only bits, also called discrete inputs (function 02). "1xxxx".
    InputStatus,
    /// Read/write 16-bit registers (functions 03, 06, 16). "4xxxx".
    HoldingRegister,
    /// Read-only 16-bit registers (function 04). "3xxxx".
    InputRegister,
}

impl Table {
    pub const ALL: [Table; 4] = [
        Table::Coil,
        Table::InputStatus,
        Table::HoldingRegister,
        Table::InputRegister,
    ];

    /// Coils and holding registers can be written by clients.
    pub const fn writable(self) -> bool {
        matches!(self, Table::Coil | Table::HoldingRegister)
    }

    /// Coils and input statuses hold single bits.
    pub const fn is_bits(self) -> bool {
        matches!(self, Table::Coil | Table::InputStatus)
    }

    const fn index(self) -> usize {
        self as usize
    }

    const fn max_read(self) -> u16 {
        if self.is_bits() {
            MAX_READ_BITS
        } else {
            MAX_READ_REGISTERS
        }
    }
}

/// Register tables served to Modbus clients; shared with the bridge, which
/// writes them. Bits (coils, input statuses) are stored as 0 or 1.
pub struct Registers {
    tables: Mutex<[Vec<u16>; 4]>,
}

impl Default for Registers {
    fn default() -> Self {
        Self {
            tables: Mutex::new(std::array::from_fn(|_| vec![0; TABLE_SIZE])),
        }
    }
}

impl Registers {
    /// Sets consecutive addresses of `table` from `address`. Values past
    /// address 65535 are ignored.
    pub fn set(&self, table: Table, address: u16, values: &[u16]) {
        let mut tables = self.tables.lock().unwrap();
        let words = &mut tables[table.index()];
        for (slot, &value) in words[usize::from(address)..].iter_mut().zip(values) {
            *slot = if table.is_bits() {
                u16::from(value != 0)
            } else {
                value
            };
        }
    }

    /// `quantity` values of `table` from `address`; past 65535 reads as 0.
    pub fn get(&self, table: Table, address: u16, quantity: u16) -> Vec<u16> {
        let tables = self.tables.lock().unwrap();
        let words = &tables[table.index()];
        let start = usize::from(address);
        (start..start + usize::from(quantity))
            .map(|i| words.get(i).copied().unwrap_or(0))
            .collect()
    }

    /// Sets an input register.
    pub fn set_input(&self, address: u16, value: u16) {
        self.set(Table::InputRegister, address, &[value]);
    }

    /// Sets two input registers to a 32-bit value, high word first (the
    /// usual Modbus order, "ABCD").
    pub fn set_input_u32(&self, address: u16, value: u32) {
        self.set(
            Table::InputRegister,
            address,
            &[(value >> 16) as u16, value as u16],
        );
    }

    pub fn input(&self, address: u16) -> u16 {
        self.get(Table::InputRegister, address, 1)[0]
    }

    /// A client read: `quantity` values from `address`. Errors are the
    /// Modbus exceptions for an invalid request: a quantity of 0 or over the
    /// limit (125 registers, 2000 bits), or a range past address 65535.
    pub fn read(
        &self,
        table: Table,
        address: u16,
        quantity: u16,
    ) -> Result<Vec<u16>, ExceptionCode> {
        check_range(address, quantity, table.max_read())?;
        Ok(self.get(table, address, quantity))
    }

    /// [`Registers::read`] of input registers.
    pub fn read_input(&self, address: u16, quantity: u16) -> Result<Vec<u16>, ExceptionCode> {
        self.read(Table::InputRegister, address, quantity)
    }

    /// Locks the tables, for changes that must look atomic to clients.
    pub(crate) fn lock(&self) -> RegistersGuard<'_> {
        RegistersGuard(self.tables.lock().unwrap())
    }
}

/// All four tables, locked.
pub(crate) struct RegistersGuard<'a>(std::sync::MutexGuard<'a, [Vec<u16>; 4]>);

impl RegistersGuard<'_> {
    pub fn get(&self, table: Table, address: u16, quantity: u16) -> Vec<u16> {
        let start = usize::from(address);
        self.0[table.index()][start..start + usize::from(quantity)].to_vec()
    }

    pub fn set(&mut self, table: Table, address: u16, values: &[u16]) {
        let start = usize::from(address);
        self.0[table.index()][start..start + values.len()].copy_from_slice(values);
    }
}

/// Quantity 1..=`max` and the range within 0..=65535.
fn check_range(address: u16, quantity: u16, max: u16) -> Result<(), ExceptionCode> {
    if quantity == 0 || quantity > max {
        return Err(ExceptionCode::IllegalDataValue);
    }
    if usize::from(address) + usize::from(quantity) > TABLE_SIZE {
        return Err(ExceptionCode::IllegalDataAddress);
    }
    Ok(())
}

/// Accepts client writes to coils and holding registers.
pub trait WriteHandler: Send + Sync {
    /// Writes `values` (0/1 for coils) to `table` from `address`. Either all
    /// of them are written or none; the error is the exception for the client.
    fn write(&self, table: Table, address: u16, values: &[u16]) -> Result<(), ExceptionCode>;
}

/// Answers one client's requests.
/// One service per connection; dropped when the client disconnects.
struct Service {
    client: SocketAddr,
    registers: Arc<Registers>,
    writes: Option<Arc<dyn WriteHandler>>,
    requests: Arc<AtomicU64>,
}

impl Drop for Service {
    fn drop(&mut self) {
        debug!("Modbus client {} disconnected", self.client);
    }
}

impl Service {
    fn write(&self, table: Table, address: u16, values: &[u16]) -> Result<(), ExceptionCode> {
        // Write requests may carry up to 123 registers or 1968 coils.
        let max = if table.is_bits() { 1968 } else { 123 };
        let quantity = u16::try_from(values.len()).map_err(|_| ExceptionCode::IllegalDataValue)?;
        check_range(address, quantity, max)?;
        match &self.writes {
            Some(writes) => writes.write(table, address, values),
            None => Err(ExceptionCode::IllegalFunction),
        }
    }

    fn handle(&self, request: Request<'static>) -> Result<Response, ExceptionCode> {
        let bits = |words: Vec<u16>| words.into_iter().map(|w| w != 0).collect();
        let registers = &self.registers;
        Ok(match request {
            Request::ReadCoils(address, quantity) => {
                Response::ReadCoils(bits(registers.read(Table::Coil, address, quantity)?))
            }
            Request::ReadDiscreteInputs(address, quantity) => Response::ReadDiscreteInputs(bits(
                registers.read(Table::InputStatus, address, quantity)?,
            )),
            Request::ReadHoldingRegisters(address, quantity) => Response::ReadHoldingRegisters(
                registers.read(Table::HoldingRegister, address, quantity)?,
            ),
            Request::ReadInputRegisters(address, quantity) => Response::ReadInputRegisters(
                registers.read(Table::InputRegister, address, quantity)?,
            ),
            Request::WriteSingleCoil(address, value) => {
                self.write(Table::Coil, address, &[u16::from(value)])?;
                Response::WriteSingleCoil(address, value)
            }
            Request::WriteMultipleCoils(address, values) => {
                let words: Vec<u16> = values.iter().map(|&b| u16::from(b)).collect();
                self.write(Table::Coil, address, &words)?;
                Response::WriteMultipleCoils(address, words.len() as u16)
            }
            Request::WriteSingleRegister(address, value) => {
                self.write(Table::HoldingRegister, address, &[value])?;
                Response::WriteSingleRegister(address, value)
            }
            Request::WriteMultipleRegisters(address, values) => {
                self.write(Table::HoldingRegister, address, &values)?;
                Response::WriteMultipleRegisters(address, values.len() as u16)
            }
            _ => return Err(ExceptionCode::IllegalFunction),
        })
    }
}

impl tokio_modbus::server::Service for Service {
    type Request = Request<'static>;
    type Response = Response;
    type Exception = ExceptionCode;
    type Future = std::future::Ready<Result<Response, ExceptionCode>>;

    fn call(&self, request: Self::Request) -> Self::Future {
        self.requests.fetch_add(1, Ordering::Relaxed);
        debug!("Modbus request from {}: {request:?}", self.client);
        let response = self.handle(request);
        match &response {
            Ok(response) => debug!("Modbus response to {}: {response:?}", self.client),
            Err(exception) => debug!(
                "Modbus exception to {}: {exception:?} ({exception})",
                self.client
            ),
        }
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
    /// Binds to `bind` and serves `registers`; client writes go to `writes`
    /// (without one, writes are answered with exception 01, Illegal
    /// Function). Counts each request in `requests`. Fails if the address
    /// can't be bound (e.g. in use, or a port below 1024 without the
    /// privilege on Linux).
    pub fn start(
        bind: SocketAddr,
        registers: Arc<Registers>,
        writes: Option<Arc<dyn WriteHandler>>,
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
                            client,
                            registers: Arc::clone(&registers),
                            writes: writes.clone(),
                            requests: Arc::clone(&requests),
                        }))
                    });
                    async move { result }
                };
                let on_process_error = |e: io::Error| info!("Modbus client connection error: {e}");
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
    use std::net::Ipv4Addr;
    use std::net::TcpStream;

    #[test]
    fn read_ranges() {
        let registers = Registers::default();
        registers.set_input(1, 7);
        assert_eq!(registers.read_input(0, 2), Ok(vec![0, 7]));
        // E.g. ModScan's default of 40; unset registers read 0.
        let forty = registers.read_input(0, 40).unwrap();
        assert_eq!((forty.len(), forty[1], forty[39]), (40, 7, 0));
        assert_eq!(registers.read_input(u16::MAX, 1), Ok(vec![0]));
        assert_eq!(
            registers.read_input(0, MAX_READ_REGISTERS + 1),
            Err(ExceptionCode::IllegalDataValue)
        );
        assert_eq!(
            registers.read_input(0, 0),
            Err(ExceptionCode::IllegalDataValue)
        );
        assert_eq!(
            registers.read_input(u16::MAX, 2),
            Err(ExceptionCode::IllegalDataAddress)
        );
        // Bits: up to 2000 per read, stored as 0/1.
        registers.set(Table::Coil, 3, &[5]);
        assert_eq!(registers.read(Table::Coil, 0, 2000).unwrap()[3], 1);
        assert_eq!(
            registers.read(Table::Coil, 0, 2001),
            Err(ExceptionCode::IllegalDataValue)
        );
        // Tables are separate.
        assert_eq!(registers.get(Table::HoldingRegister, 1, 1), vec![0]);
    }

    /// Accepts writes to holding register 10 only.
    struct OnlyTen(Arc<Registers>);

    impl WriteHandler for OnlyTen {
        fn write(&self, table: Table, address: u16, values: &[u16]) -> Result<(), ExceptionCode> {
            if table != Table::HoldingRegister || address != 10 || values.len() != 1 {
                return Err(ExceptionCode::IllegalDataAddress);
            }
            self.0.set(table, address, values);
            Ok(())
        }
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
    fn serves_tables_over_tcp() {
        let registers = Arc::new(Registers::default());
        let requests = Arc::new(AtomicU64::new(0));
        let server = ModbusServer::start(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            Arc::clone(&registers),
            Some(Arc::new(OnlyTen(Arc::clone(&registers)))),
            Arc::clone(&requests),
        )
        .unwrap();
        let addr = server.local_addr();
        registers.set_input_u32(SEQUENCE_REGISTER, 0x1234_5678);
        registers.set(Table::Coil, 1, &[1]);

        // FC 0x04, address 0, quantity 3.
        assert_eq!(
            request(addr, &[0x04, 0, 0, 0, 3]),
            [0x04, 6, 0x12, 0x34, 0x56, 0x78, 0, 0]
        );
        // FC 0x01: coils 0-9, bit 1 set.
        assert_eq!(request(addr, &[0x01, 0, 0, 0, 10]), [0x01, 2, 0b10, 0]);
        // FC 0x06 to holding register 10, then FC 0x03 reads it back.
        assert_eq!(
            request(addr, &[0x06, 0, 10, 0xAB, 0xCD]),
            [0x06, 0, 10, 0xAB, 0xCD]
        );
        assert_eq!(request(addr, &[0x03, 0, 10, 0, 1]), [0x03, 2, 0xAB, 0xCD]);
        // A write the handler refuses: exception 0x02.
        assert_eq!(request(addr, &[0x06, 0, 11, 0, 1]), [0x86, 0x02]);
        // Unsupported functions get exception 0x01, e.g. 0x17
        // (read/write multiple registers).
        assert_eq!(
            request(addr, &[0x17, 0, 0, 0, 1, 0, 10, 0, 1, 2, 0, 0]),
            [0x97, 0x01]
        );
        // Beyond address 65535: exception 0x02.
        assert_eq!(request(addr, &[0x04, 0xFF, 0xFF, 0, 2]), [0x84, 0x02]);
        assert_eq!(requests.load(Ordering::Relaxed), 7);

        drop(server);
        assert!(TcpStream::connect(addr).is_err(), "stopped when dropped");
    }

    #[test]
    fn writes_refused_without_handler() {
        let server = ModbusServer::start(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            Arc::default(),
            None,
            Arc::default(),
        )
        .unwrap();
        assert_eq!(
            request(server.local_addr(), &[0x05, 0, 0, 0xFF, 0]),
            [0x85, 0x01]
        );
    }

    #[test]
    fn reports_address_in_use() {
        let taken = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = taken.local_addr().unwrap();
        let err = ModbusServer::start(addr, Arc::default(), None, Arc::default())
            .err()
            .expect("port is taken");
        assert!(err.to_string().contains(&addr.to_string()), "{err}");
    }
}
