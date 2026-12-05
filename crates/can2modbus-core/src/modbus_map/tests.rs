//! Tests with the map compiled in, whichever it is (`none` included). The
//! tests in `tests/inverter.rs` pin down exact values for `database/inverter.csv`,
//! the map with every table; CI runs them with
//! `CAN2MODBUS_BUILD_MODBUS_MAP=inverter.csv cargo test -p can2modbus-core`.

use super::*;

#[cfg(can2modbus_map = "inverter")]
mod inverter;

fn map() -> ModbusMap {
    ModbusMap::new(Arc::default())
}

/// The raw values a client may write to `p`: within its DBC `[min|max]` (if
/// set) and its bits.
fn raw_range(p: &Point) -> (f64, f64) {
    if p.min >= p.max || p.factor == 0.0 {
        return (p.raw_min, p.raw_max);
    }
    let a = (p.min - p.offset) / p.factor;
    let b = (p.max - p.offset) / p.factor;
    (
        a.min(b).ceil().max(p.raw_min),
        a.max(b).floor().min(p.raw_max),
    )
}

/// The smallest value a client may write to `p`.
fn writable_value(p: &Point) -> Vec<u16> {
    p.to_words(raw_range(p).0)
}

#[test]
fn every_point_round_trips_its_range() {
    for p in POINTS {
        let (lo, hi) = raw_range(p);
        for raw in [lo, hi] {
            let words = p.to_words(raw);
            assert_eq!(
                words.len(),
                usize::from(p.data_type.registers()),
                "{}",
                p.name
            );
            if p.data_type != DataType::Bool {
                assert_eq!(
                    p.raw_from_words(&words),
                    Ok(raw as i64),
                    "{} raw {raw}",
                    p.name
                );
            }
        }
    }
}

#[test]
fn simulated_frames_decode() {
    for tx in TX_MESSAGES {
        assert!(
            SIM_MESSAGES.iter().all(|m| m.name != tx.name),
            "{} is sent by the bridge, so it is not simulated",
            tx.name
        );
    }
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
    assert_eq!(sim_sweep(5, 5, 33, 0), 5);
    assert_eq!(sim_pick(&[0, 1, 7], 25, 0), 7);
}

/// `live()` (the UI) runs while frames are received and clients write; the
/// locks must not deadlock (they once did, so the service never stopped).
#[test]
fn live_while_receiving_and_writing() {
    let map = Arc::new(map());
    let frame = (!SIM_MESSAGES.is_empty()).then(|| simulate(0, 1).expect("simulated frame"));
    let writable = POINTS.iter().find(|p| p.writable());
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let workers: Vec<_> = (0..3)
        .map(|k| {
            let map = Arc::clone(&map);
            let done_tx = done_tx.clone();
            std::thread::spawn(move || {
                for _ in 0..20_000 {
                    match (k, &frame, writable) {
                        (0, _, _) => drop(map.live()),
                        (1, Some(frame), _) => drop(map.on_frame(frame)),
                        (2, _, Some(p)) => {
                            map.write(p.table, p.address, &writable_value(p)).unwrap()
                        }
                        _ => {}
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
