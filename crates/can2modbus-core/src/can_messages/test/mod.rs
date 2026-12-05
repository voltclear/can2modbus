//! Hand-written tests for the code generated from `database/*.dbc`.
//!
//! `build.rs` already generates `<name>_tests.rs` for every DBC file, but those
//! tests only check that each message is self-consistent (bytes round-trip, the
//! CAN ID decodes to the right type, signals can be read). They can't know what
//! a signal *should* be. The tests here pin down known frames: given these
//! bytes, the signals must have these physical values, and the other way
//! round. That catches a wrong byte order, scale, offset, sign or bit position,
//! whether the mistake is in the DBC file or in the generator, which a pure
//! encode-then-decode round trip can't (a mirrored mistake cancels out).
//!
//! Add one file per DBC file whose values matter, ideally with frames captured
//! from the real device, and declare it below.

#[cfg(can2modbus_dbc = "inverter")]
mod dbc_inverter;
#[cfg(can2modbus_dbc = "simp_bms")]
mod dbc_simp_bms;
