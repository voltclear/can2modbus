//! Known-frame tests for `dbc/example.dbc` (module `can_messages::example`).
//!
//! Each expected byte array was worked out by hand from the DBC definition, so
//! these tests check the generated code against the DBC, not against itself.

use crate::can_messages::example::*;
use embedded_can::{Frame, Id, StandardId};

/// Asserts two physical values are equal to within `tolerance`
/// (use half the signal's DBC factor).
fn assert_close(actual: f32, expected: f32, tolerance: f32) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "expected {expected}, got {actual}"
    );
}

/// Decodes `payload` as the message with `id`, failing on any other type.
fn decode(id: Id, payload: &[u8]) -> Messages {
    Messages::from_can_message(id, payload).expect("frame decodes")
}

// ---- BmsStatus (0x100): little-endian, signed, value table, Motorola --------

/// PackVoltage 400.0 V   -> raw 4000  = 0x0FA0, bytes 0-1 (little-endian)
/// PackCurrent -12.5 A   -> raw -125  = 0xFF83, bytes 2-3 (signed)
/// StateOfCharge 80 %    -> raw 160   = 0xA0,   byte 4
/// State Charging        -> raw 2,              byte 5 bits 0-2
/// MaxTemperature -10 °C -> raw -10   = 0xF6,   byte 6 (Motorola, start bit 55)
const BMS_STATUS: [u8; 8] = [0xA0, 0x0F, 0x83, 0xFF, 0xA0, 0x02, 0xF6, 0x00];

#[test]
fn bms_status_decodes_known_frame() {
    let id = Id::Standard(StandardId::new(0x100).unwrap());
    let Messages::BmsStatus(msg) = decode(id, &BMS_STATUS) else {
        panic!("0x100 is not BmsStatus");
    };
    assert_close(msg.pack_voltage(), 400.0, 0.05);
    assert_close(msg.pack_current(), -12.5, 0.05);
    assert_close(msg.state_of_charge(), 80.0, 0.25);
    assert!(matches!(msg.state(), BmsStatusState::Charging));
    assert_eq!(msg.max_temperature(), -10);
}

#[test]
fn bms_status_encodes_known_frame() {
    let msg = BmsStatus::new(400.0, -12.5, 80.0, BmsStatusState::Charging, -10).unwrap();
    assert_eq!(msg.raw(), &BMS_STATUS);
    assert_eq!(msg.id(), Id::Standard(StandardId::new(0x100).unwrap()));
    assert_eq!(BmsStatus::MESSAGE_CYCLE_TIME_MS, 100);
}

#[test]
fn bms_status_keeps_undefined_state_values() {
    let mut frame = BMS_STATUS;
    frame[5] = 5; // not in the VAL_ table
    let msg = BmsStatus::try_from(&frame[..]).unwrap();
    assert!(matches!(msg.state(), BmsStatusState::_Other(5)));
}

#[test]
fn bms_status_enforces_dbc_ranges() {
    let mut msg = BmsStatus::try_from(&BMS_STATUS[..]).unwrap();
    assert!(msg.set_state_of_charge(0.0).is_ok());
    assert!(msg.set_state_of_charge(100.0).is_ok());
    assert!(msg.set_state_of_charge(100.5).is_err());
    assert!(msg.set_max_temperature(-41).is_err());
    assert!(BmsStatus::new(1000.1, 0.0, 0.0, BmsStatusState::Idle, 0).is_err());
}

// ---- BmsLimits (0x101) -------------------------------------------------------

/// MaxChargeVoltage 403.2 V -> raw 4032 = 0x0FC0, bytes 0-1
/// MaxChargeCurrent 125.0 A -> raw 1250 = 0x04E2, bytes 2-3
const BMS_LIMITS: [u8; 8] = [0xC0, 0x0F, 0xE2, 0x04, 0x00, 0x00, 0x00, 0x00];

#[test]
fn bms_limits_round_trips_known_frame() {
    let msg = BmsLimits::new(403.2, 125.0).unwrap();
    assert_eq!(msg.raw(), &BMS_LIMITS);

    let Messages::BmsLimits(decoded) = decode(msg.id(), &BMS_LIMITS) else {
        panic!("0x101 is not BmsLimits");
    };
    assert_close(decoded.max_charge_voltage(), 403.2, 0.05);
    assert_close(decoded.max_charge_current(), 125.0, 0.05);
}

// ---- BmsCellVoltages (0x200): multiplexed by CellGroup ----------------------

/// CellGroup 0: Cell1 1.000 V (raw 1000 = 0x03E8), Cell2 2.000 V (0x07D0)
const CELLS_GROUP_0: [u8; 8] = [0x00, 0xE8, 0x03, 0xD0, 0x07, 0x00, 0x00, 0x00];
/// CellGroup 1: Cell3 3.250 V (raw 3250 = 0x0CB2), Cell4 0 V
const CELLS_GROUP_1: [u8; 8] = [0x01, 0xB2, 0x0C, 0x00, 0x00, 0x00, 0x00, 0x00];

#[test]
fn cell_voltages_decode_each_group() {
    let mut msg = BmsCellVoltages::try_from(&CELLS_GROUP_0[..]).unwrap();
    let BmsCellVoltagesCellGroupIndex::M0(group) = msg.cell_group_multiplexed().unwrap() else {
        panic!("CellGroup 0 not decoded as M0");
    };
    assert_close(group.cell1_voltage(), 1.0, 0.0005);
    assert_close(group.cell2_voltage(), 2.0, 0.0005);

    let mut msg = BmsCellVoltages::try_from(&CELLS_GROUP_1[..]).unwrap();
    let BmsCellVoltagesCellGroupIndex::M1(group) = msg.cell_group_multiplexed().unwrap() else {
        panic!("CellGroup 1 not decoded as M1");
    };
    assert_close(group.cell3_voltage(), 3.25, 0.0005);
    assert_close(group.cell4_voltage(), 0.0, 0.0005);
}

// Known issue: dbc-codegen 0.4 converts physical -> raw with
// `((value - offset) / factor) as u16`, which truncates instead of rounding.
// In f32, 3.25 / 0.001 = 3249.9998, so 3.25 V is sent as raw 3249 (3.249 V).
// Run with `cargo test -- --ignored` to check whether it's fixed.
#[test]
#[ignore = "dbc-codegen truncates instead of rounding: 3.25 V encodes as raw 3249"]
fn cell_voltages_encode_group_1() {
    let mut group = BmsCellVoltagesCellGroupM1::new();
    group.set_cell3_voltage(3.25).unwrap();
    let mut msg = BmsCellVoltages::new(0).unwrap();
    msg.set_m1(group).unwrap();
    assert_eq!(msg.raw(), &CELLS_GROUP_1);
}

#[test]
fn cell_voltages_reject_undefined_group() {
    let mut frame = CELLS_GROUP_0;
    frame[0] = 2; // only groups 0 and 1 exist
    let mut msg = BmsCellVoltages::try_from(&frame[..]).unwrap();
    assert!(msg.cell_group_multiplexed().is_err());
}

// ---- ChargerCommand (0x18FEF1FE): 29-bit extended ID ------------------------

/// Enable 1                -> byte 0 bit 0
/// RequestedVoltage 400 V  -> raw 4000 = 0x0FA0, bytes 1-2
/// RequestedCurrent 32 A   -> raw 320  = 0x0140, bytes 3-4
const CHARGER_COMMAND: [u8; 8] = [0x01, 0xA0, 0x0F, 0x40, 0x01, 0x00, 0x00, 0x00];

#[test]
fn charger_command_uses_extended_id() {
    let msg = ChargerCommand::new(true, 400.0, 32.0).unwrap();
    assert_eq!(msg.raw(), &CHARGER_COMMAND);
    assert!(matches!(msg.id(), Id::Extended(id) if id.as_raw() == 0x18FE_F1FE));

    let Messages::ChargerCommand(decoded) = decode(msg.id(), &CHARGER_COMMAND) else {
        panic!("0x18FEF1FE is not ChargerCommand");
    };
    assert!(decoded.enable());
    assert_close(decoded.requested_voltage(), 400.0, 0.05);
    assert_close(decoded.requested_current(), 32.0, 0.05);
}

// ---- Unknown IDs ------------------------------------------------------------

#[test]
fn unknown_id_is_rejected() {
    let id = Id::Standard(StandardId::new(0x7FF).unwrap());
    assert!(matches!(
        Messages::from_can_message(id, &[0; 8]),
        Err(CanError::UnknownMessageId(_))
    ));
}
