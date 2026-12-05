//! Known-frame tests for `database/inverter.dbc` (DTI HV500, module
//! `can_messages::inverter`): 29-bit IDs, big-endian (Motorola) signed signals.
//!
//! Each expected byte array was worked out by hand from the DBC definition, so
//! these tests check the generated code against the DBC, not against itself.

use crate::can_messages::inverter::*;
use embedded_can::{ExtendedId, Id};

fn decode(id: u32, payload: &[u8]) -> Messages {
    Messages::from_can_message(Id::Extended(ExtendedId::new(id).unwrap()), payload)
        .expect("frame decodes")
}

/// HV500_ERPM_DUTY_VOLTAGE (0x2004), big-endian:
/// ERPM -1200        -> 0xFFFFFB50, bytes 0-3
/// Duty -25.5 %      -> raw -255 = 0xFF01, bytes 4-5
/// InputVoltage 380 V -> 0x017C, bytes 6-7
const ERPM_DUTY_VOLTAGE: [u8; 8] = [0xFF, 0xFF, 0xFB, 0x50, 0xFF, 0x01, 0x01, 0x7C];

#[test]
fn erpm_duty_voltage_decodes_known_frame() {
    let Messages::Hv500ErpmDutyVoltage(msg) = decode(0x2004, &ERPM_DUTY_VOLTAGE) else {
        panic!("0x2004 is not HV500_ERPM_DUTY_VOLTAGE");
    };
    assert_eq!(msg.actual_erpm(), -1200);
    assert_eq!(msg.actual_duty_raw_val(), -255);
    assert_eq!(msg.actual_input_voltage(), 380);
}

#[test]
fn erpm_duty_voltage_encodes_known_frame() {
    let msg = Hv500ErpmDutyVoltage::new(-1200, -25.5, 380).unwrap();
    assert_eq!(msg.raw(), &ERPM_DUTY_VOLTAGE);
}

/// HV500_Temperatures (0x2204), big-endian:
/// TempController 45.6 C -> raw 456 = 0x01C8, bytes 0-1
/// TempMotor -5.0 C      -> raw -50 = 0xFFCE, bytes 2-3
/// FaultCode 6 (motor overtemperature) -> byte 4
const TEMPERATURES: [u8; 8] = [0x01, 0xC8, 0xFF, 0xCE, 0x06, 0x00, 0x00, 0x00];

#[test]
fn temperatures_decode_known_frame() {
    let Messages::Hv500Temperatures(msg) = decode(0x2204, &TEMPERATURES) else {
        panic!("0x2204 is not HV500_Temperatures");
    };
    assert_eq!(msg.actual_temp_controller_raw_val(), 456);
    assert_eq!(msg.actual_temp_motor_raw_val(), -50);
    assert!(matches!(
        msg.actual_fault_code(),
        Hv500TemperaturesActualFaultCode::MotorOvertemperatureTheMotorTemperatureIsHigherThanTheSetMaximum
    ));
}

/// HV500_SetAcCurrent (0x0104): -12.5 A -> raw -125 = 0xFF83, bytes 0-1.
#[test]
fn set_ac_current_encodes_known_frame() {
    let msg = Hv500SetAcCurrent::new(-12.5).unwrap();
    assert_eq!(
        Hv500SetAcCurrent::MESSAGE_ID,
        Id::Extended(ExtendedId::new(0x104).unwrap())
    );
    assert_eq!(msg.raw()[..2], [0xFF, 0x83]);
}
