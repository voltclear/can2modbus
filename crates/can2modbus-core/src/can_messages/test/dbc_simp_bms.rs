//! Known-frame tests for `database/SimpBMS.dbc` (module `can_messages::simp_bms`).
//!
//! Each expected byte array was worked out by hand from the DBC definition, so
//! these tests check the generated code against the DBC, not against itself.

use crate::can_messages::simp_bms::*;
use embedded_can::{Id, StandardId};

fn decode(id: u16, payload: &[u8]) -> Messages {
    Messages::from_can_message(Id::Standard(StandardId::new(id).unwrap()), payload)
        .expect("frame decodes")
}

/// SimpBMS_SOC (0x355), little-endian:
/// SOC 80 % -> bytes 0-1, SOH 99 % -> bytes 2-3, Status 3 (Charge) -> bytes 6-7.
const SOC: [u8; 8] = [0x50, 0x00, 0x63, 0x00, 0x00, 0x00, 0x03, 0x00];

#[test]
fn soc_decodes_known_frame() {
    let Messages::SimpBmsSoc(msg) = decode(0x355, &SOC) else {
        panic!("0x355 is not SimpBMS_SOC");
    };
    assert_eq!(msg.soc(), 80);
    assert_eq!(msg.soh(), 99);
    assert_eq!(msg.status(), SimpBmsSocStatus::Charge);
}

#[test]
fn soc_encodes_known_frame() {
    let msg = SimpBmsSoc::new(99, 80, SimpBmsSocStatus::Charge).unwrap();
    assert_eq!(msg.raw(), &SOC);
}

/// SimpBMS_Status (0x356), little-endian:
/// Voltage 52.34 V -> raw 5234 = 0x1472, bytes 0-1
/// Current 12.5 A  -> raw 125  = 0x007D, bytes 2-3
/// Temp 25.0 C     -> raw 250  = 0x00FA, bytes 4-5
const STATUS: [u8; 8] = [0x72, 0x14, 0x7D, 0x00, 0xFA, 0x00, 0x00, 0x00];

#[test]
fn status_decodes_known_frame() {
    let Messages::SimpBmsStatus(msg) = decode(0x356, &STATUS) else {
        panic!("0x356 is not SimpBMS_Status");
    };
    assert_eq!(msg.voltage_raw_val(), 5234);
    assert!((msg.voltage() - 52.34).abs() < 0.005, "{}", msg.voltage());
    assert!((msg.current() - 12.5).abs() < 0.05, "{}", msg.current());
    assert!((msg.temp() - 25.0).abs() < 0.05, "{}", msg.temp());
}

#[test]
fn unknown_id_is_rejected() {
    let id = Id::Standard(StandardId::new(0x123).unwrap());
    assert!(Messages::from_can_message(id, &[0; 8]).is_err());
}
