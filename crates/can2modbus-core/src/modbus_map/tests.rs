//! Tests with the map generated from `dbc/example.csv`.

use super::*;
use crate::can_messages::example::{
    BmsCellVoltages, BmsCellVoltagesCellGroupM1, BmsStatus, BmsStatusState, ChargerCommand,
};
use crate::modbus::SEQUENCE_REGISTER;

fn point(table: Table, address: u16) -> &'static Point {
    POINTS
        .iter()
        .find(|p| p.table == table && p.address == address)
        .unwrap_or_else(|| panic!("no {table:?} {address} in dbc/example.csv"))
}

fn map() -> ModbusMap {
    ModbusMap::new(Arc::default())
}

#[test]
fn words_and_back() {
    let voltage = point(Table::InputRegister, 2);
    assert_eq!(voltage.name, "BMS.PackVoltage");
    // Raw 3502 = 350.2 V, x 10 = 3502.
    assert_eq!(voltage.to_words(3502.0), [3502]);
    assert_eq!(voltage.describe(3502.0), "350.2 V");

    let current = point(Table::InputRegister, 3);
    assert_eq!(current.to_words(-1234.0), [(-1234i16) as u16]);
    assert_eq!(current.raw_from_words(&[(-1234i16) as u16]), Ok(-1234));

    let state = point(Table::InputRegister, 5);
    assert_eq!(state.describe(2.0), "Charging");

    // f32, high word first: 400.0 V.
    let max_voltage = point(Table::InputRegister, 7);
    let bits = 400.0f32.to_bits();
    assert_eq!(
        max_voltage.to_words(4000.0),
        [(bits >> 16) as u16, bits as u16]
    );

    // u32 x 10, low word first: raw 1234 (123.4 A) -> 1234 -> [1234, 0].
    let max_current = point(Table::InputRegister, 9);
    assert_eq!(max_current.to_words(1234.0), [1234, 0]);

    let requested = point(Table::HoldingRegister, 0);
    assert_eq!(requested.raw_from_words(&[4000]), Ok(4000));
    // 1000.1 V is above the DBC maximum of 1000 V.
    assert_eq!(
        requested.raw_from_words(&[10001]),
        Err(ExceptionCode::IllegalDataValue)
    );
    assert_eq!(point(Table::Coil, 0).raw_from_words(&[1]), Ok(1));
}

#[test]
fn received_frames_update_registers() {
    let map = map();
    let registers = map.registers();
    let status = BmsStatus::new(350.2, -12.5, 80.0, BmsStatusState::Charging, -5).unwrap();
    let frame = CanFrame::new(BmsStatus::MESSAGE_ID, status.raw()).unwrap();
    assert_eq!(map.on_frame(&frame), 5);
    assert_eq!(
        registers.get(Table::InputRegister, 2, 5),
        [3502, (-125i16) as u16, 160, 2, (-5i16) as u16]
    );
    // The heartbeat registers are left alone.
    assert_eq!(
        registers.get(Table::InputRegister, SEQUENCE_REGISTER, 2),
        [0, 0]
    );

    // Multiplexed: group 1 updates cells 3 and 4 only.
    let mut cells = BmsCellVoltages::new(1).unwrap();
    let mut group = BmsCellVoltagesCellGroupM1::new();
    group.set_cell3_voltage_raw_val(3300);
    group.set_cell4_voltage_raw_val(3400);
    cells.set_m1(group).unwrap();
    let frame = CanFrame::new(BmsCellVoltages::MESSAGE_ID, cells.raw()).unwrap();
    assert_eq!(map.on_frame(&frame), 2);
    assert_eq!(
        registers.get(Table::InputRegister, 11, 4),
        [0, 0, 3300, 3400]
    );

    let live = map.live();
    let i = POINTS
        .iter()
        .position(|p| p.name == "BMS.Cell3Voltage")
        .unwrap();
    assert_eq!(live[i].rx, 1);
    assert_eq!(live[i].value.as_deref(), Some("3.300"));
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
        map.write(Table::HoldingRegister, 9, &[1]),
        Err(ExceptionCode::IllegalDataAddress)
    );
    assert_eq!(
        map.write(Table::HoldingRegister, 0, &[1, 2, 3, 4]),
        Err(ExceptionCode::IllegalDataAddress),
        "register 3 is not mapped"
    );
    // Out of range: nothing changes.
    assert_eq!(
        map.write(Table::HoldingRegister, 0, &[4000, 60000]),
        Err(ExceptionCode::IllegalDataValue)
    );
    assert_eq!(registers.get(Table::HoldingRegister, 0, 2), [0, 0]);

    // 400.0 V, 12.5 A, then enable with the coil.
    map.write(Table::HoldingRegister, 0, &[4000, 125]).unwrap();
    map.write(Table::Coil, 0, &[1]).unwrap();
    // Every point of CHARGER.Enable shows it.
    assert_eq!(registers.get(Table::HoldingRegister, 2, 1), [1]);
    assert_eq!(registers.get(Table::InputStatus, 0, 1), [1]);

    let frames = map.due_frames(Instant::now());
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].id(), ChargerCommand::MESSAGE_ID);
    let command = ChargerCommand::try_from(frames[0].data()).unwrap();
    assert!(command.enable());
    assert_eq!(command.requested_voltage_raw_val(), 4000);
    assert_eq!(command.requested_current_raw_val(), 125);

    // Then every cycle time (100 ms).
    assert!(map.due_frames(Instant::now()).is_empty());
    let due = map.next_due(Instant::now()).unwrap();
    assert!(due <= Duration::from_millis(100), "{due:?}");
    let later = Instant::now() + Duration::from_millis(101);
    assert_eq!(map.due_frames(later).len(), 1);

    let live = map.live();
    let i = POINTS.iter().position(|p| p.table == Table::Coil).unwrap();
    assert_eq!((live[i].writes, live[i].tx), (1, 2));
}

#[test]
fn updated_by_can_or_modbus() {
    let map = map();
    let i = POINTS
        .iter()
        .position(|p| p.table == Table::HoldingRegister && p.address == 0)
        .unwrap();
    assert_eq!(map.live()[i].updated_by, None);

    map.write(Table::HoldingRegister, 0, &[4000]).unwrap();
    let live = map.live();
    assert_eq!(live[i].updated_by, Some(UpdatedBy::Modbus));
    assert_eq!(live[i].value.as_deref(), Some("400.0"), "no unit");

    // Our own frame coming back doesn't count as a change from CAN...
    let frame = map.due_frames(Instant::now()).remove(0);
    map.on_frame(&frame);
    assert_eq!(map.live()[i].updated_by, Some(UpdatedBy::Modbus));

    // ...a different value does.
    let mut command = ChargerCommand::try_from(frame.data()).unwrap();
    command.set_requested_voltage_raw_val(3000);
    let frame = CanFrame::new(frame.id(), command.raw()).unwrap();
    map.on_frame(&frame);
    let live = map.live();
    assert_eq!(live[i].updated_by, Some(UpdatedBy::Can));
    assert_eq!(live[i].value.as_deref(), Some("300.0"));
}

#[test]
fn simulated_frames_decode() {
    assert!(!SIM_MESSAGES.is_empty());
    assert!(
        SIM_MESSAGES.iter().all(|m| m.name != "ChargerCommand"),
        "messages the bridge sends are not simulated"
    );
    let map = map();
    for (i, _) in SIM_MESSAGES.iter().enumerate() {
        for step in [1, 2, 50] {
            let frame = simulate(i, step).expect("simulated frame");
            assert!(map.on_frame(&frame) > 0, "{frame}");
        }
    }
}

#[test]
fn sweep_stays_in_range() {
    for step in 0..200 {
        let v = sim_sweep(-40, 125, step, 7);
        assert!((-40..=125).contains(&v), "{v}");
    }
    assert_eq!(sim_sweep(0, 100, 0, 0), 0);
    assert_eq!(sim_sweep(0, 100, 50, 0), 100);
    assert_eq!(sim_pick(&[0, 1, 7], 25, 0), 7);
}

/// `live()` (the UI) runs while frames are received and clients write; the
/// locks must not deadlock (they once did, so the service never stopped).
#[test]
fn live_while_receiving_and_writing() {
    let map = Arc::new(map());
    let frame = simulate(0, 1).expect("simulated frame");
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let workers: Vec<_> = (0..3)
        .map(|k| {
            let map = Arc::clone(&map);
            let done_tx = done_tx.clone();
            std::thread::spawn(move || {
                for _ in 0..20_000 {
                    match k {
                        0 => drop(map.live()),
                        1 => drop(map.on_frame(&frame)),
                        _ => map.write(Table::HoldingRegister, 0, &[4000]).unwrap(),
                    }
                }
                done_tx.send(()).unwrap();
            })
        })
        .collect();
    for _ in &workers {
        done_rx
            .recv_timeout(Duration::from_secs(20))
            .expect("deadlock between live(), on_frame() and write()");
    }
}
