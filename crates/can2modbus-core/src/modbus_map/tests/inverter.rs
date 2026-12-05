//! Exact values with the map generated from `database/inverter.csv` (DTI HV500):
//! 32-bit and scaled signed registers, value names, input statuses, holding
//! registers and coils that send command messages.

use super::*;
use crate::can_messages::inverter::{
    Hv500ErpmDutyVoltage, Hv500Misc, Hv500SetAcCurrent, Hv500SetDigOutput,
};
use crate::modbus::SEQUENCE_REGISTER;

fn point(table: Table, address: u16) -> &'static Point {
    POINTS
        .iter()
        .find(|p| p.table == table && p.address == address)
        .unwrap_or_else(|| panic!("no {table:?} {address} in database/inverter.csv"))
}

fn index(name: &str, table: Table) -> usize {
    POINTS
        .iter()
        .position(|p| p.name == name && p.table == table)
        .unwrap_or_else(|| panic!("no {table:?} {name} in database/inverter.csv"))
}

#[test]
fn words_and_back() {
    // i32, high word first.
    let erpm = point(Table::InputRegister, 2);
    assert_eq!(erpm.name, "HV500_controller.Actual_ERPM");
    assert_eq!(erpm.to_words(-1200.0), [0xFFFF, 0xFB50]);
    assert_eq!(erpm.raw_from_words(&[0xFFFF, 0xFB50]), Ok(-1200));

    // i16 x 10 of a 0.1 % signal: raw -255 = -25.5 % -> -255.
    let duty = point(Table::InputRegister, 4);
    assert_eq!(duty.to_words(-255.0), [(-255i16) as u16]);
    assert_eq!(duty.describe(-255.0), "-25.5 %");

    // Value names.
    let fault = point(Table::InputRegister, 10);
    assert_eq!(fault.describe(0.0), "NO_FAULT");
    assert!(fault.describe(6.0).starts_with("MOTOR_OVERTEMPERATURE"));

    // A command: -12.5 A; 850.1 A is above the DBC maximum of 850 A.
    let target = point(Table::HoldingRegister, 1);
    assert_eq!(target.raw_from_words(&[(-125i16) as u16]), Ok(-125));
    assert_eq!(
        target.raw_from_words(&[8501]),
        Err(ExceptionCode::IllegalDataValue)
    );
    assert_eq!(point(Table::Coil, 0).raw_from_words(&[1]), Ok(1));
}

#[test]
fn received_frames_update_registers() {
    let map = map();
    let registers = map.registers();
    let status = Hv500ErpmDutyVoltage::new(-1200, -25.5, 380).unwrap();
    let frame = CanFrame::new(Hv500ErpmDutyVoltage::MESSAGE_ID, status.raw()).unwrap();
    assert_eq!(map.on_frame(&frame), 3);
    assert_eq!(
        registers.get(Table::InputRegister, 2, 4),
        [0xFFFF, 0xFB50, (-255i16) as u16, 380]
    );
    // The heartbeat registers are left alone.
    assert_eq!(
        registers.get(Table::InputRegister, SEQUENCE_REGISTER, 2),
        [0, 0]
    );

    // Bits: every mapped signal of HV500_MISC is updated.
    let mut misc = Hv500Misc::try_from(&[0u8; 8][..]).unwrap();
    misc.set_digital_input_1_raw_val(1);
    misc.set_power_limit_raw_val(1);
    let frame = CanFrame::new(Hv500Misc::MESSAGE_ID, misc.raw()).unwrap();
    let in_misc = POINTS.iter().filter(|p| p.message == "HV500_MISC").count();
    assert_eq!(map.on_frame(&frame), in_misc);
    assert_eq!(registers.get(Table::InputStatus, 0, 2), [1, 0]);
    assert_eq!(registers.get(Table::InputStatus, 18, 1), [1]);

    let live = map.live();
    let i = index("HV500_controller.Actual_ERPM", Table::InputRegister);
    assert_eq!(live[i].rx, 1);
    assert_eq!(live[i].value.as_deref(), Some("-1200"));
    assert!(live[i].rx_age_ms.is_some());

    // Unknown IDs are ignored.
    let other = CanFrame::new(embedded_can::StandardId::new(0x7FF).unwrap(), &[1]).unwrap();
    assert_eq!(map.on_frame(&other), 0);
}

#[test]
fn writes_become_frames() {
    let map = map();
    let registers = Arc::clone(map.registers());
    let now = Instant::now();
    assert_eq!(map.next_due(now), None, "nothing sent before a write");

    // Unmapped and read-only addresses.
    assert_eq!(
        map.write(Table::HoldingRegister, 12, &[1]),
        Err(ExceptionCode::IllegalDataAddress)
    );
    assert_eq!(
        map.write(Table::HoldingRegister, 11, &[1, 2]),
        Err(ExceptionCode::IllegalDataAddress),
        "register 12 is not mapped"
    );
    // Out of range: nothing changes.
    assert_eq!(
        map.write(Table::HoldingRegister, 0, &[1, 8501]),
        Err(ExceptionCode::IllegalDataValue)
    );
    assert_eq!(registers.get(Table::HoldingRegister, 0, 2), [0, 0]);

    // -12.5 A, then digital output 1 on.
    map.write(Table::HoldingRegister, 1, &[(-125i16) as u16])
        .unwrap();
    map.write(Table::Coil, 0, &[1]).unwrap();

    let frames = map.due_frames(Instant::now());
    assert_eq!(frames.len(), 2, "{frames:?}");
    let current = frames
        .iter()
        .find(|f| f.id() == Hv500SetAcCurrent::MESSAGE_ID)
        .expect("HV500_SetAcCurrent sent");
    let command = Hv500SetAcCurrent::try_from(current.data()).unwrap();
    assert_eq!(command.cmd_target_ac_current_raw_val(), -125);
    let outputs = frames
        .iter()
        .find(|f| f.id() == Hv500SetDigOutput::MESSAGE_ID)
        .expect("HV500_SetDigOutput sent");
    let command = Hv500SetDigOutput::try_from(outputs.data()).unwrap();
    assert_eq!(command.cmd_set_dig_output1_raw_val(), 1);
    assert_eq!(command.cmd_set_dig_output2_raw_val(), 0);

    // Then every cycle time (100 ms).
    assert!(map.due_frames(Instant::now()).is_empty());
    let due = map.next_due(Instant::now()).unwrap();
    assert!(due <= Duration::from_millis(100), "{due:?}");
    let later = Instant::now() + Duration::from_millis(101);
    assert_eq!(map.due_frames(later).len(), 2);

    let live = map.live();
    let i = POINTS.iter().position(|p| p.table == Table::Coil).unwrap();
    assert_eq!((live[i].writes, live[i].tx), (1, 2));
}

#[test]
fn updated_by_can_or_modbus() {
    let map = map();
    let i = index("HV500_commands.CMD_TargetAcCurrent", Table::HoldingRegister);
    assert_eq!(map.live()[i].updated_by, None);

    map.write(Table::HoldingRegister, 1, &[(-125i16) as u16])
        .unwrap();
    let live = map.live();
    assert_eq!(live[i].updated_by, Some(UpdatedBy::Modbus));
    assert_eq!(live[i].value.as_deref(), Some("-12.5"), "no unit");

    // Our own frame coming back doesn't count as a change from CAN...
    let frame = map.due_frames(Instant::now()).remove(0);
    map.on_frame(&frame);
    assert_eq!(map.live()[i].updated_by, Some(UpdatedBy::Modbus));

    // ...a different value does.
    let mut command = Hv500SetAcCurrent::try_from(frame.data()).unwrap();
    command.set_cmd_target_ac_current_raw_val(300);
    let frame = CanFrame::new(frame.id(), command.raw()).unwrap();
    map.on_frame(&frame);
    let live = map.live();
    assert_eq!(live[i].updated_by, Some(UpdatedBy::Can));
    assert_eq!(live[i].value.as_deref(), Some("30.0"));
}
