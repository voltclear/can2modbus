//! Tests of the Modbus map checks in `build/modbus_map.rs` (run by build.rs):
//! each mistake in a map file is reported with its file and line.

#[path = "../build/modbus_map.rs"]
#[allow(dead_code)]
mod modbus_map;

use modbus_map::{check, DbcFile};
use std::path::{Path, PathBuf};

/// Used by `modbus_map::generate`, which these tests don't call.
#[allow(dead_code)]
fn write_if_changed(path: &Path, content: &str) -> std::io::Result<()> {
    std::fs::write(path, content)
}

/// A BMS/charger pair that uses every feature of the map files (multiplexing,
/// value names, extended IDs, f32, low_first, writable tables).
const EXAMPLE_DBC: &str = include_str!("fixtures/example.dbc");

/// A second node that also sends a `PackVoltage`, to make `BMS.PackVoltage`
/// ambiguous in one test.
const DUPLICATE: &str = r#"
BO_ 768 BmsStatus2: 8 BMS
 SG_ PackVoltage : 0|16@1+ (0.1,0) [0|1000] "V" CHARGER
"#;

/// Writes `example.dbc` (plus `extra_dbc`) and `example.csv` into a new
/// directory and checks them. Returns (errors, warnings).
fn run(name: &str, extra_dbc: &str, csv: &str) -> (Vec<String>, Vec<String>) {
    let dir =
        std::env::temp_dir().join(format!("can2modbus-map-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // The extra message goes before the comment/attribute sections.
    let content = EXAMPLE_DBC.replacen("\nCM_ BO_", &format!("{extra_dbc}\nCM_ BO_"), 1);
    let dbc_path = dir.join("example.dbc");
    std::fs::write(&dbc_path, &content).unwrap();
    std::fs::write(dir.join("example.csv"), csv).unwrap();
    let files = [DbcFile {
        path: dbc_path,
        module: "example".into(),
        content,
    }];
    let checked = check(&dir, &files).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    (checked.errors, checked.warnings)
}

fn errors(name: &str, rows: &str) -> Vec<String> {
    run(
        name,
        "",
        &format!("table,address,signal,type,scale,word_order,description\n{rows}"),
    )
    .0
}

/// Asserts exactly one error, on line 2, containing `text`.
fn assert_error(name: &str, rows: &str, text: &str) {
    let errors = errors(name, rows);
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert!(
        errors[0].starts_with("database/example.csv:2: "),
        "{errors:#?}"
    );
    assert!(errors[0].contains(text), "expected {text:?} in {errors:#?}");
}

#[test]
fn example_map_is_valid() {
    let csv = include_str!("fixtures/example.csv");
    let (errors, warnings) = run("example", "", csv);
    assert_eq!(errors, Vec::<String>::new());
    assert_eq!(warnings, Vec::<String>::new());
}

/// Every map in database/ is valid, not only the one compiled in.
#[test]
fn bundled_maps_are_valid() {
    let dbc_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../database");
    let mut checked = 0;
    for entry in std::fs::read_dir(&dbc_dir).unwrap().flatten() {
        let csv = entry.path();
        if csv.extension().is_none_or(|e| e != "csv") {
            continue;
        }
        let path = csv.with_extension("dbc");
        let bytes = std::fs::read(&path).unwrap();
        // DBC files are often Latin-1 (as build.rs reads them).
        let content = String::from_utf8(bytes.clone())
            .unwrap_or_else(|_| bytes.iter().map(|&b| char::from(b)).collect());
        let files = [DbcFile {
            path,
            module: "bundled".into(),
            content,
        }];
        let result = check(&dbc_dir, &files).unwrap();
        assert_eq!(result.errors, Vec::<String>::new(), "{}", csv.display());
        checked += 1;
    }
    assert!(checked > 0, "no map files in {}", dbc_dir.display());
}

#[test]
fn unknown_signal_suggests_the_right_source() {
    assert_error(
        "unknown",
        "INPUT_REGISTER,2,CHARGER.PackVoltage,u16,10,,\n",
        "did you mean BMS.PackVoltage?",
    );
}

#[test]
fn ambiguous_signal_needs_the_message() {
    let csv = "table,address,signal,type,scale\nINPUT_REGISTER,2,BMS.PackVoltage,u16,10\n";
    let (errors, _) = run("ambiguous", DUPLICATE, csv);
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert!(
        errors[0].contains("BMS.BmsStatus.PackVoltage, BMS.BmsStatus2.PackVoltage"),
        "{errors:#?}"
    );
    let csv =
        "table,address,signal,type,scale\nINPUT_REGISTER,2,BMS.BmsStatus2.PackVoltage,u16,10\n";
    assert_eq!(run("qualified", DUPLICATE, csv).0, Vec::<String>::new());
}

#[test]
fn bits_take_only_booleans() {
    assert_error(
        "coil",
        "COIL,0,CHARGER.RequestedVoltage,,,,\n",
        "not a boolean",
    );
    assert_error(
        "bool-register",
        "INPUT_REGISTER,2,CHARGER.Enable,bool,,,\n",
        "use u16 for a boolean in a register",
    );
    assert_error(
        "coil-type",
        "COIL,0,CHARGER.Enable,u16,,,\n",
        "type must be empty or bool",
    );
    assert_error(
        "register-type",
        "INPUT_REGISTER,2,BMS.State,,,,\n",
        "type is required",
    );
}

#[test]
fn range_must_fit_the_type() {
    // -3276.8..3276.7 A x 10 needs a signed type.
    assert_error(
        "range",
        "INPUT_REGISTER,2,BMS.PackCurrent,u16,10,,\n",
        "doesn't fit u16",
    );
    // 0..1000 V x 100 = 100000 needs 32 bits.
    assert_error(
        "range32",
        "INPUT_REGISTER,2,BMS.PackVoltage,u16,100,,\n",
        "doesn't fit u16",
    );
    assert_eq!(
        errors("fits", "INPUT_REGISTER,2,BMS.PackVoltage,u32,100,,\n"),
        Vec::<String>::new()
    );
}

#[test]
fn lost_resolution_is_a_warning() {
    let csv = "table,address,signal,type\nINPUT_REGISTER,2,BMS.PackVoltage,u16\n";
    let (errors, warnings) = run("precision", "", csv);
    assert_eq!(errors, Vec::<String>::new());
    assert_eq!(warnings.len(), 1, "{warnings:#?}");
    assert!(warnings[0].contains("scale 10 keeps them"), "{warnings:#?}");
}

#[test]
fn addresses_must_not_overlap() {
    let found = errors(
        "overlap",
        "INPUT_REGISTER,2,BMS.MaxChargeVoltage,f32,,,\nINPUT_REGISTER,3,BMS.PackVoltage,u16,10,,\n",
    );
    assert_eq!(found.len(), 1, "{found:#?}");
    assert!(
        found[0].starts_with("database/example.csv:3: "),
        "{found:#?}"
    );
    assert!(found[0].contains("overlaps 2-3"), "{found:#?}");
    // Different tables don't clash.
    assert_eq!(
        errors(
            "tables",
            "COIL,0,CHARGER.Enable,,,,\nINPUT_STATUS,0,CHARGER.Enable,,,,\n"
        ),
        Vec::<String>::new()
    );
}

#[test]
fn reserved_and_out_of_range_addresses() {
    assert_error(
        "reserved",
        "INPUT_REGISTER,1,BMS.PackVoltage,u16,10,,\n",
        "reserved for the heartbeat",
    );
    assert_error(
        "past-end",
        "HOLDING_REGISTER,65535,CHARGER.RequestedVoltage,u32,10,,\n",
        "past address 65535",
    );
    assert_error(
        "not-a-number",
        "HOLDING_REGISTER,70000,CHARGER.RequestedVoltage,u16,10,,\n",
        "not a number from 0 to 65535",
    );
    assert_eq!(
        errors(
            "hex",
            "HOLDING_REGISTER,0x10,CHARGER.RequestedVoltage,u16,10,,\n"
        ),
        Vec::<String>::new()
    );
}

#[test]
fn multiplexed_signals_are_read_only() {
    assert_error(
        "mux",
        "HOLDING_REGISTER,0,BMS.Cell1Voltage,u16,1000,,\n",
        "multiplexed",
    );
    assert_eq!(
        errors("mux-read", "INPUT_REGISTER,2,BMS.Cell1Voltage,u16,1000,,\n"),
        Vec::<String>::new()
    );
}

#[test]
fn bad_fields() {
    assert_error("table", "OUTPUT,0,CHARGER.Enable,,,,\n", "unknown table");
    assert_error(
        "order",
        "INPUT_REGISTER,2,BMS.PackVoltage,u16,10,low_first,\n",
        "only applies to 32-bit",
    );
    assert_error(
        "scale",
        "INPUT_REGISTER,2,BMS.State,u16,0,,\n",
        "non-zero number",
    );
    // Quoted fields may contain commas.
    assert_eq!(
        errors(
            "quoted",
            "INPUT_REGISTER,2,BMS.State,u16,,,\"Idle, Charging, ...\"\n"
        ),
        Vec::<String>::new()
    );
    let (errors, _) = run("columns", "", "table,address,signal,colour\n");
    assert!(errors[0].contains("unknown column `colour`"), "{errors:#?}");
}

#[test]
fn map_without_dbc() {
    let dir =
        std::env::temp_dir().join(format!("can2modbus-map-test-{}-orphan", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("other.csv"), "table,address,signal\n").unwrap();
    let checked = check(&dir, &[]).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(checked.errors.len(), 1, "{:#?}", checked.errors);
    assert!(
        checked.errors[0].contains("no DBC file"),
        "{:#?}",
        checked.errors
    );
}

#[test]
fn unselected_map_is_not_checked() {
    // build.rs passes only the DBC file of the selected map; a map file
    // next to another DBC file is not an error.
    let dir = std::env::temp_dir().join(format!(
        "can2modbus-map-test-{}-unselected",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("other.dbc"), EXAMPLE_DBC).unwrap();
    std::fs::write(
        dir.join("other.csv"),
        "table,address,signal\nCOIL,0,NO.Such\n",
    )
    .unwrap();
    let checked = check(&dir, &[]).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(checked.errors, Vec::<String>::new());
}

#[test]
fn sim_column() {
    let check_sim = |name: &str, sim: &str| {
        run(
            name,
            "",
            &format!(
                "table,address,signal,type,scale,word_order,description,sim\n\
                 INPUT_REGISTER,2,BMS.PackVoltage,u16,10,,,{sim}\n"
            ),
        )
        .0
    };
    assert_eq!(check_sim("sim-ok", "350..400"), Vec::<String>::new());
    assert_eq!(check_sim("sim-value", "380.5"), Vec::<String>::new());
    let errors = check_sim("sim-text", "high");
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert!(errors[0].contains("expected a value"), "{errors:#?}");
    let errors = check_sim("sim-range", "0..7000");
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert!(errors[0].contains("can only hold"), "{errors:#?}");
}
