//! Modbus map files (`database/<name>.csv`): checked against their DBC file, then
//! turned into `src/modbus_map/generated/mod.rs`. Part of `build.rs`.
//!
//! Every mistake in a map file is reported as `database/<name>.csv:<line>: …` and
//! fails the build; questionable but valid rows only print a warning.

use can_dbc::{
    AttributeValue, Dbc, Message, MultiplexIndicator, NumericValue, Signal,
    SignalExtendedValueType, ValueType,
};
use heck::{ToPascalCase, ToSnakeCase};
use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// A DBC file read by `generate_dbc_code`.
pub struct DbcFile {
    pub path: PathBuf,
    /// Module name in `can_messages`.
    pub module: String,
    pub content: String,
}

/// Columns of a map file; `table`, `address` and `signal` are required.
const COLUMNS: [&str; 8] = [
    "table",
    "address",
    "signal",
    "type",
    "scale",
    "word_order",
    "description",
    "sim",
];

/// Input registers reserved for the heartbeat sequence number.
const RESERVED_INPUT_REGISTERS: (u32, u32) = (0, 2);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Table {
    Coil,
    InputStatus,
    HoldingRegister,
    InputRegister,
}

impl Table {
    fn parse(text: &str) -> Option<Self> {
        let key = text.trim().to_ascii_uppercase().replace([' ', '-'], "_");
        Some(match key.as_str() {
            "COIL" | "COILS" => Self::Coil,
            "INPUT_STATUS" | "DISCRETE_INPUT" => Self::InputStatus,
            "HOLDING_REGISTER" => Self::HoldingRegister,
            "INPUT_REGISTER" => Self::InputRegister,
            _ => return None,
        })
    }

    fn rust(self) -> &'static str {
        match self {
            Self::Coil => "Coil",
            Self::InputStatus => "InputStatus",
            Self::HoldingRegister => "HoldingRegister",
            Self::InputRegister => "InputRegister",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Coil => "COIL",
            Self::InputStatus => "INPUT_STATUS",
            Self::HoldingRegister => "HOLDING_REGISTER",
            Self::InputRegister => "INPUT_REGISTER",
        }
    }

    fn is_bits(self) -> bool {
        matches!(self, Self::Coil | Self::InputStatus)
    }

    fn writable(self) -> bool {
        matches!(self, Self::Coil | Self::HoldingRegister)
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum DataType {
    Bool,
    U16,
    I16,
    U32,
    I32,
    F32,
}

impl DataType {
    fn parse(text: &str) -> Option<Self> {
        Some(match text.trim().to_ascii_lowercase().as_str() {
            "bool" => Self::Bool,
            "u16" => Self::U16,
            "i16" => Self::I16,
            "u32" => Self::U32,
            "i32" => Self::I32,
            "f32" => Self::F32,
            _ => return None,
        })
    }

    fn rust(self) -> &'static str {
        match self {
            Self::Bool => "Bool",
            Self::U16 => "U16",
            Self::I16 => "I16",
            Self::U32 => "U32",
            Self::I32 => "I32",
            Self::F32 => "F32",
        }
    }

    fn registers(self) -> u32 {
        match self {
            Self::Bool | Self::U16 | Self::I16 => 1,
            Self::U32 | Self::I32 | Self::F32 => 2,
        }
    }

    /// Range of integer types; `None` for bool and f32.
    fn range(self) -> Option<(f64, f64)> {
        match self {
            Self::U16 => Some((0.0, f64::from(u16::MAX))),
            Self::I16 => Some((f64::from(i16::MIN), f64::from(i16::MAX))),
            Self::U32 => Some((0.0, f64::from(u32::MAX))),
            Self::I32 => Some((f64::from(i32::MIN), f64::from(i32::MAX))),
            Self::Bool | Self::F32 => None,
        }
    }
}

/// A DBC signal found for a map row.
struct Found<'a> {
    message: &'a Message,
    signal: &'a Signal,
}

/// A checked map row.
struct Point<'a> {
    dbc: &'a DbcFile,
    parsed: &'a Dbc,
    map_file: String,
    line: usize,
    table: Table,
    address: u32,
    data_type: DataType,
    high_first: bool,
    scale: Option<f64>,
    name: String,
    description: String,
    /// Raw range `--can-interface sim` sweeps the signal through (the `sim`
    /// column); `None` = the DBC range.
    sim: Option<(i64, i64)>,
    message: &'a Message,
    signal: &'a Signal,
}

impl Point<'_> {
    fn end(&self) -> u32 {
        self.address + self.data_type.registers()
    }
}

/// Collects errors and warnings for all map files.
#[derive(Default)]
struct Report {
    errors: Vec<String>,
    warnings: Vec<String>,
}

impl Report {
    fn error(&mut self, file: &str, line: usize, message: impl AsRef<str>) {
        self.errors
            .push(format!("{file}:{line}: {}", message.as_ref()));
    }

    fn warn(&mut self, file: &str, line: usize, message: impl AsRef<str>) {
        self.warnings
            .push(format!("{file}:{line}: {}", message.as_ref()));
    }
}

/// Result of checking all map files.
pub struct Checked {
    /// Generated `mod.rs`; only valid if there are no errors.
    pub code: String,
    /// Map files that exist.
    pub map_files: Vec<PathBuf>,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

/// Checks the map file `database/<name>.csv` of each of `dbc_files` (build.rs
/// passes the selected one) against its DBC file and writes the generated code
/// to `out_dir/mod.rs`.
pub fn generate(
    dbc_dir: &Path,
    dbc_files: &[DbcFile],
    out_dir: &Path,
) -> Result<(), Box<dyn Error>> {
    let checked = check(dbc_dir, dbc_files)?;
    for path in &checked.map_files {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    for warning in &checked.warnings {
        println!("cargo:warning=Modbus map: {warning}");
    }
    if !checked.errors.is_empty() {
        return Err(format!(
            "invalid Modbus map ({} error{}):\n  {}",
            checked.errors.len(),
            if checked.errors.len() == 1 { "" } else { "s" },
            checked.errors.join("\n  ")
        )
        .into());
    }
    std::fs::create_dir_all(out_dir)?;
    super::write_if_changed(&out_dir.join("mod.rs"), &checked.code)?;
    Ok(())
}

/// Checks every map file in `dbc_dir` and generates the code. `Err` only for
/// I/O errors and unparsable DBC files; mistakes in map files are in
/// [`Checked::errors`].
pub fn check(dbc_dir: &Path, dbc_files: &[DbcFile]) -> Result<Checked, Box<dyn Error>> {
    let mut report = Report::default();

    // Map files without a DBC file.
    for entry in std::fs::read_dir(dbc_dir)?.flatten() {
        let path = entry.path();
        let is_csv = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("csv"));
        if is_csv && !path.with_extension("dbc").exists() {
            report.error(
                &display_name(&path),
                1,
                format!(
                    "no DBC file for this Modbus map (expected {})",
                    display_name(&path.with_extension("dbc"))
                ),
            );
        }
    }

    let mut parsed = Vec::new();
    for dbc in dbc_files {
        // Already parsed successfully by dbc-codegen.
        let file = Dbc::try_from(dbc.content.as_str())
            .map_err(|e| format!("cannot parse {}: {e:?}", dbc.path.display()))?;
        parsed.push(file);
    }

    let mut map_texts = Vec::new();
    let mut map_files = Vec::new();
    for dbc in dbc_files {
        let path = map_path(dbc);
        let text = match std::fs::read(&path) {
            Ok(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("cannot read {}: {e}", path.display()).into()),
        };
        if text.is_some() {
            map_files.push(path);
        }
        map_texts.push(text);
    }

    let mut points = Vec::new();
    for ((dbc, file), text) in dbc_files.iter().zip(&parsed).zip(&map_texts) {
        if let Some(text) = text {
            points.extend(check_map(dbc, file, text, &mut report));
        }
    }
    check_addresses(&points, &mut report);

    Ok(Checked {
        code: generate_code(&points),
        map_files,
        errors: report.errors,
        warnings: report.warnings,
    })
}

fn map_path(dbc: &DbcFile) -> PathBuf {
    dbc.path.with_extension("csv")
}

/// `database/<file name>`, for messages.
fn display_name(path: &Path) -> String {
    format!(
        "database/{}",
        path.file_name().unwrap_or_default().to_string_lossy()
    )
}

/// Splits one CSV line; fields may be "quoted" (with "" for a quote).
fn split_csv(line: &str) -> Result<Vec<String>, String> {
    let mut fields = Vec::new();
    let mut field = String::new();
    let mut chars = line.chars().peekable();
    let mut quoted = false;
    let mut was_quoted = false;
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    quoted = false;
                }
            } else {
                field.push(c);
            }
        } else if c == '"' && field.trim().is_empty() && !was_quoted {
            field.clear();
            quoted = true;
            was_quoted = true;
        } else if c == ',' {
            fields.push(std::mem::take(&mut field).trim().to_string());
            was_quoted = false;
        } else {
            field.push(c);
        }
    }
    if quoted {
        return Err("unterminated quote".into());
    }
    fields.push(field.trim().to_string());
    Ok(fields)
}

fn number(value: &NumericValue) -> f64 {
    match *value {
        NumericValue::Uint(v) => v as f64,
        NumericValue::Int(v) => v as f64,
        NumericValue::Double(v) => v,
    }
}

/// Range of a signal's raw value from its size and sign.
fn raw_bits_range(signal: &Signal) -> (f64, f64) {
    let size = signal.size.min(64) as i32;
    if signal.value_type == ValueType::Signed {
        let half = 2f64.powi(size - 1);
        (-half, half - 1.0)
    } else {
        (0.0, 2f64.powi(size) - 1.0)
    }
}

/// Physical range: the DBC `[min|max]`, or what the raw range allows if that
/// isn't set (`[0|0]`).
fn physical_range(signal: &Signal) -> (f64, f64) {
    let (min, max) = (number(&signal.min), number(&signal.max));
    if min < max {
        return (min, max);
    }
    let (lo, hi) = raw_bits_range(signal);
    let (a, b) = (
        lo * signal.factor + signal.offset,
        hi * signal.factor + signal.offset,
    );
    (a.min(b), a.max(b))
}

/// Raw range within the DBC `[min|max]` (if set) and the signal's bits.
fn raw_range(signal: &Signal) -> (f64, f64) {
    let (bits_lo, bits_hi) = raw_bits_range(signal);
    let (min, max) = (number(&signal.min), number(&signal.max));
    if min >= max || signal.factor == 0.0 {
        return (bits_lo, bits_hi);
    }
    let a = (min - signal.offset) / signal.factor;
    let b = (max - signal.offset) / signal.factor;
    (a.min(b).ceil().max(bits_lo), a.max(b).floor().min(bits_hi))
}

fn is_boolean(signal: &Signal) -> bool {
    signal.size == 1 && signal.value_type == ValueType::Unsigned
}

fn source(message: &Message) -> &str {
    message.transmitter.as_deref().unwrap_or("Vector__XXX")
}

fn full_name(found: &Found) -> String {
    format!(
        "{}.{}.{}",
        source(found.message),
        found.message.name,
        found.signal.name
    )
}

/// Finds `Source.Signal` or `Source.Message.Signal`.
fn find_signal<'a>(dbc: &'a Dbc, name: &str) -> Result<Found<'a>, String> {
    let parts: Vec<&str> = name.split('.').collect();
    let (src, message_name, signal_name) = match parts.as_slice() {
        [src, signal] => (*src, None, *signal),
        [src, message, signal] => (*src, Some(*message), *signal),
        _ => {
            return Err(format!(
                "signal `{name}` must be Source.Signal or Source.Message.Signal"
            ))
        }
    };
    let all = dbc.messages.iter().flat_map(|message| {
        message
            .signals
            .iter()
            .map(move |signal| Found { message, signal })
    });
    let matches: Vec<Found> = all
        .clone()
        .filter(|f| {
            source(f.message) == src
                && message_name.is_none_or(|m| f.message.name == m)
                && f.signal.name == signal_name
        })
        .collect();
    match matches.len() {
        1 => Ok(matches.into_iter().next().unwrap()),
        0 => {
            // Suggest signals with that name (ignoring case) from any node.
            let similar: Vec<String> = all
                .filter(|f| f.signal.name.eq_ignore_ascii_case(signal_name))
                .map(|f| format!("{}.{}", source(f.message), f.signal.name))
                .collect();
            let hint = if similar.is_empty() {
                String::new()
            } else {
                format!("; did you mean {}?", similar.join(" or "))
            };
            Err(format!("signal `{name}` is not in the DBC file{hint}"))
        }
        _ => Err(format!(
            "`{name}` is ambiguous; write one of: {}",
            matches.iter().map(full_name).collect::<Vec<_>>().join(", ")
        )),
    }
}

/// Parses and checks one map file.
fn check_map<'a>(
    dbc: &'a DbcFile,
    parsed: &'a Dbc,
    text: &str,
    report: &mut Report,
) -> Vec<Point<'a>> {
    let file = display_name(&map_path(dbc));
    let mut points = Vec::new();
    let mut header: Option<Vec<String>> = None;

    for (index, raw_line) in text.lines().enumerate() {
        let line = index + 1;
        let trimmed = raw_line.trim().trim_start_matches('\u{feff}');
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let fields = match split_csv(trimmed) {
            Ok(fields) => fields,
            Err(e) => {
                report.error(&file, line, e);
                continue;
            }
        };
        let Some(columns) = &header else {
            let columns: Vec<String> = fields.iter().map(|f| f.to_ascii_lowercase()).collect();
            for column in &columns {
                if !COLUMNS.contains(&column.as_str()) {
                    report.error(
                        &file,
                        line,
                        format!(
                            "unknown column `{column}` (columns: {})",
                            COLUMNS.join(", ")
                        ),
                    );
                }
            }
            for required in &COLUMNS[..3] {
                if !columns.iter().any(|c| c == required) {
                    report.error(&file, line, format!("missing column `{required}`"));
                }
            }
            header = Some(columns);
            continue;
        };
        if fields.len() > columns.len() {
            report.error(
                &file,
                line,
                format!(
                    "{} fields but the header has {} columns (quote fields that contain commas)",
                    fields.len(),
                    columns.len()
                ),
            );
            continue;
        }
        let row = Row {
            columns,
            fields: &fields,
        };
        if let Some(point) = check_row(dbc, parsed, &file, line, &row, report) {
            points.push(point);
        }
    }
    if header.is_none() {
        report.error(&file, 1, "no header line (table,address,signal,...)");
    }
    points
}

/// One data line of a map file.
struct Row<'r> {
    columns: &'r [String],
    fields: &'r [String],
}

impl Row<'_> {
    /// The field of `column`; empty if missing.
    fn get(&self, column: &str) -> &str {
        self.columns
            .iter()
            .position(|c| c == column)
            .and_then(|i| self.fields.get(i))
            .map_or("", String::as_str)
    }
}

fn check_row<'a>(
    dbc: &'a DbcFile,
    parsed: &'a Dbc,
    file: &str,
    line: usize,
    row: &Row,
    report: &mut Report,
) -> Option<Point<'a>> {
    let errors_before = report.errors.len();

    let table = Table::parse(row.get("table"));
    if table.is_none() {
        report.error(
            file,
            line,
            format!(
                "unknown table `{}` (COIL, INPUT_STATUS, HOLDING_REGISTER or INPUT_REGISTER)",
                row.get("table")
            ),
        );
    }

    let address_text = row.get("address");
    let address = match address_text
        .strip_prefix("0x")
        .or_else(|| address_text.strip_prefix("0X"))
    {
        Some(hex) => u16::from_str_radix(hex, 16),
        None => address_text.parse::<u16>(),
    };
    let address = match address {
        Ok(a) => Some(u32::from(a)),
        Err(_) => {
            report.error(
                file,
                line,
                format!("address `{address_text}` is not a number from 0 to 65535"),
            );
            None
        }
    };

    let name = row.get("signal");
    let found = match find_signal(parsed, name) {
        Ok(found) => Some(found),
        Err(e) => {
            report.error(file, line, e);
            None
        }
    };

    let (Some(table), Some(address), Some(found)) = (table, address, found) else {
        return None;
    };
    let signal = found.signal;
    let message = found.message;
    let boolean = is_boolean(signal);

    // Type: bits take booleans; registers need an explicit type.
    let type_text = row.get("type");
    let data_type = if type_text.is_empty() {
        if table.is_bits() {
            Some(DataType::Bool)
        } else {
            report.error(
                file,
                line,
                format!(
                    "{}: type is required for registers (u16, i16, u32, i32 or f32)",
                    table.label()
                ),
            );
            None
        }
    } else {
        let parsed_type = DataType::parse(type_text);
        match parsed_type {
            None => {
                report.error(
                    file,
                    line,
                    format!("unknown type `{type_text}` (bool, u16, i16, u32, i32 or f32)"),
                );
                None
            }
            Some(DataType::Bool) if !table.is_bits() => {
                report.error(
                    file,
                    line,
                    "type bool is only for COIL and INPUT_STATUS; use u16 for a boolean in a register",
                );
                None
            }
            Some(t) if table.is_bits() && t != DataType::Bool => {
                report.error(
                    file,
                    line,
                    format!(
                        "{} holds single bits; type must be empty or bool",
                        table.label()
                    ),
                );
                None
            }
            other => other,
        }
    }?;

    if table.is_bits() && !boolean {
        report.error(
            file,
            line,
            format!(
                "{name} is a {}-bit {} signal, not a boolean (1-bit unsigned); map it to {} instead",
                signal.size,
                if signal.value_type == ValueType::Signed { "signed" } else { "unsigned" },
                if table.writable() { "HOLDING_REGISTER" } else { "INPUT_REGISTER" }
            ),
        );
    }

    // Scale.
    let scale_text = row.get("scale");
    let scale = if scale_text.is_empty() {
        Some(1.0)
    } else if scale_text.eq_ignore_ascii_case("raw") {
        None
    } else {
        match scale_text.parse::<f64>() {
            Ok(s) if s.is_finite() && s != 0.0 => Some(s),
            _ => {
                report.error(
                    file,
                    line,
                    format!("scale `{scale_text}` must be a non-zero number or `raw`"),
                );
                Some(1.0)
            }
        }
    };
    if table.is_bits() && !scale_text.is_empty() {
        report.error(file, line, format!("{} takes no scale", table.label()));
    }

    // Word order.
    let order_text = row.get("word_order").to_ascii_lowercase();
    let high_first = match order_text.as_str() {
        "" | "high_first" => true,
        "low_first" => false,
        other => {
            report.error(
                file,
                line,
                format!("unknown word_order `{other}` (high_first or low_first)"),
            );
            true
        }
    };
    if !order_text.is_empty() && data_type.registers() == 1 {
        report.error(
            file,
            line,
            "word_order only applies to 32-bit types (u32, i32, f32)",
        );
    }

    // Kinds of signals that aren't supported.
    let is_float = parsed.signal_extended_value_type_list.iter().any(|e| {
        e.message_id == message.id
            && e.signal_name == signal.name
            && e.signal_extended_value_type != SignalExtendedValueType::SignedOrUnsignedInteger
    });
    if is_float {
        report.error(
            file,
            line,
            format!("{name} is a float signal (SIG_VALTYPE_), which is not supported yet"),
        );
    }
    if signal.size > 64 {
        report.error(
            file,
            line,
            format!("{name} is {} bits; at most 64 are supported", signal.size),
        );
    }
    if message.size > 8 {
        report.error(
            file,
            line,
            format!(
                "{} is a CAN FD message ({} bytes); only classic CAN is supported",
                message.name, message.size
            ),
        );
    }
    match signal.multiplexer_indicator {
        MultiplexIndicator::MultiplexorAndMultiplexedSignal(_) => report.error(
            file,
            line,
            format!("{name} uses extended multiplexing, which is not supported"),
        ),
        MultiplexIndicator::Multiplexor | MultiplexIndicator::MultiplexedSignal(_) if table.writable() => {
            report.error(
                file,
                line,
                format!(
                    "{name} is multiplexed; it can be read (INPUT_STATUS/INPUT_REGISTER) but not written yet"
                ),
            )
        }
        _ => {}
    }

    // Range: the signal's whole range must fit the type.
    if let Some((type_lo, type_hi)) = data_type.range() {
        let (lo, hi) = match scale {
            Some(s) => {
                let (min, max) = physical_range(signal);
                let (a, b) = (min * s, max * s);
                (a.min(b).round(), a.max(b).round())
            }
            None => raw_range(signal),
        };
        if lo < type_lo || hi > type_hi {
            let (min, max) = physical_range(signal);
            report.error(
                file,
                line,
                format!(
                    "{name} [{min}|{max}]{}{} gives {lo}..{hi}, which doesn't fit {type_text} ({type_lo}..{type_hi}); use a {} type{}",
                    if signal.unit.is_empty() { String::new() } else { format!(" {}", signal.unit) },
                    scale.map_or(" (raw)".to_string(), |s| format!(" x {s}")),
                    if lo < 0.0 { "signed or larger" } else { "larger" },
                    if scale.is_some() { " or a smaller scale" } else { "" }
                ),
            );
        }
        // Resolution lost to rounding to whole numbers.
        if let Some(s) = scale {
            let step = (signal.factor * s).abs();
            if step < 1.0 - 1e-9 && step > 0.0 {
                let better = (1.0 / signal.factor.abs()).round();
                report.warn(
                    file,
                    line,
                    format!(
                        "{name} has a resolution of {} {}; with scale {s}, steps smaller than {} are lost (scale {better} keeps them)",
                        signal.factor,
                        signal.unit,
                        1.0 / s
                    ),
                );
            }
        }
    }

    let sim = check_sim(row.get("sim"), signal, name, file, line, report);

    if report.errors.len() > errors_before {
        return None;
    }
    let description = match row.get("description") {
        "" => parsed
            .signal_comment(message.id, &signal.name)
            .unwrap_or_default()
            .to_string(),
        text => text.to_string(),
    };
    Some(Point {
        dbc,
        parsed,
        map_file: file.to_string(),
        line,
        table,
        address,
        data_type,
        high_first,
        scale,
        name: name.to_string(),
        description,
        sim,
        message,
        signal,
    })
}

/// The `sim` column: a physical value (`3.3`) or range (`3.2..3.4`) for
/// `--can-interface sim`, as a raw range; `None` if empty or wrong.
fn check_sim(
    text: &str,
    signal: &Signal,
    name: &str,
    file: &str,
    line: usize,
    report: &mut Report,
) -> Option<(i64, i64)> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let (lo, hi) = text.split_once("..").unwrap_or((text, text));
    let (Ok(lo), Ok(hi)) = (lo.trim().parse::<f64>(), hi.trim().parse::<f64>()) else {
        report.error(
            file,
            line,
            format!("sim `{text}`: expected a value (e.g. 3.3) or a range (e.g. 3.2..3.4)"),
        );
        return None;
    };
    if signal.factor == 0.0 {
        return None;
    }
    let raw = |v: f64| ((v - signal.offset) / signal.factor).round();
    let (a, b) = (raw(lo), raw(hi));
    let (raw_lo, raw_hi) = (a.min(b), a.max(b));
    let (bits_lo, bits_hi) = raw_bits_range(signal);
    if raw_lo < bits_lo || raw_hi > bits_hi {
        let to_physical = |v: f64| v * signal.factor + signal.offset;
        let (p, q) = (to_physical(bits_lo), to_physical(bits_hi));
        report.error(
            file,
            line,
            format!(
                "sim `{text}`: {name} can only hold {}..{}",
                p.min(q),
                p.max(q)
            ),
        );
        return None;
    }
    Some((raw_lo as i64, raw_hi as i64))
}

/// No overlapping addresses within a table, across all map files; nothing
/// past 65535; input registers 0–1 reserved.
fn check_addresses(points: &[Point], report: &mut Report) {
    let mut sorted: Vec<&Point> = points.iter().collect();
    sorted.sort_by_key(|p| (p.table, p.address));
    for (i, p) in sorted.iter().enumerate() {
        if p.end() > 1 << 16 {
            report.error(
                &p.map_file,
                p.line,
                format!(
                    "{} {} takes {} registers, past address 65535",
                    p.table.label(),
                    p.address,
                    p.data_type.registers()
                ),
            );
        }
        let (lo, hi) = RESERVED_INPUT_REGISTERS;
        if p.table == Table::InputRegister && p.address < hi && p.end() > lo {
            report.error(
                &p.map_file,
                p.line,
                "input registers 0-1 are reserved for the heartbeat sequence number",
            );
        }
        if let Some(next) = sorted.get(i + 1) {
            if next.table == p.table && next.address < p.end() {
                let span = |p: &Point| {
                    if p.data_type.registers() == 1 {
                        format!("{}", p.address)
                    } else {
                        format!("{}-{}", p.address, p.end() - 1)
                    }
                };
                report.error(
                    &next.map_file,
                    next.line,
                    format!(
                        "{} {} ({}) overlaps {} ({}) from {}:{}",
                        next.table.label(),
                        span(next),
                        next.name,
                        span(p),
                        p.name,
                        p.map_file,
                        p.line
                    ),
                );
            }
        }
    }
}

// ---- Names in the dbc-codegen output (see dbc-codegen's utils.rs) ----

const KEYWORDS: [&str; 53] = [
    "as", "break", "const", "continue", "crate", "else", "enum", "extern", "false", "fn", "for",
    "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return",
    "self", "Self", "static", "struct", "super", "trait", "true", "type", "unsafe", "use", "where",
    "while", "async", "await", "dyn", "abstract", "become", "box", "do", "final", "macro",
    "override", "priv", "typeof", "unsized", "virtual", "yield", "try", "union", "_other",
];

fn sanitize(name: &str, prefix: &str, case: fn(&str) -> String) -> String {
    let keyword = KEYWORDS.contains(&name.to_lowercase().as_str());
    if keyword || !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
        format!("{prefix}{}", case(name))
    } else {
        case(name)
    }
}

fn type_name(message: &Message) -> String {
    sanitize(&message.name, "X", |s| s.to_pascal_case())
}

fn field_name(signal: &Signal) -> String {
    sanitize(&signal.name, "x", |s| s.to_snake_case())
}

fn multiplexor(message: &Message) -> Option<&Signal> {
    message
        .signals
        .iter()
        .find(|s| s.multiplexer_indicator == MultiplexIndicator::Multiplexor)
}

/// `(enum type, group type prefix)` for a multiplexed message.
fn mux_names(message: &Message, mux: &Signal) -> (String, String) {
    let prefix = format!(
        "{}{}",
        message.name.to_pascal_case(),
        mux.name.to_pascal_case()
    );
    (format!("{prefix}Index"), format!("{prefix}M"))
}

// ---- Code generation ----

fn lit(value: f64) -> String {
    let text = format!("{value:?}");
    if text.contains(['.', 'e', 'E']) || text.contains("inf") || text.contains("NaN") {
        text
    } else {
        format!("{text}.0")
    }
}

/// A message referenced by the generated code.
struct MessageRef<'a> {
    dbc: &'a DbcFile,
    parsed: &'a Dbc,
    message: &'a Message,
}

impl MessageRef<'_> {
    fn path(&self) -> String {
        format!(
            "crate::can_messages::{}::{}",
            self.dbc.module,
            type_name(self.message)
        )
    }

    fn module(&self) -> String {
        format!("crate::can_messages::{}", self.dbc.module)
    }

    fn key(&self) -> (String, String) {
        (self.dbc.module.clone(), self.message.name.clone())
    }
}

fn cycle_time_ms(parsed: &Dbc, message: &Message) -> u32 {
    match parsed.message_attribute(message.id, "GenMsgCycleTime") {
        Some(AttributeValue::Uint(v)) => u32::try_from(*v).unwrap_or(0),
        Some(AttributeValue::Int(v)) => u32::try_from(*v).unwrap_or(0),
        _ => 0,
    }
}

fn can_id(message: &Message) -> (u32, bool) {
    match message.id {
        can_dbc::MessageId::Standard(id) => (u32::from(id), false),
        can_dbc::MessageId::Extended(id) => (id, true),
    }
}

fn generate_code(points: &[Point]) -> String {
    // Distinct signals and messages, in map order.
    let mut signal_ids: BTreeMap<(String, String, String), usize> = BTreeMap::new();
    let mut signal_order: Vec<usize> = Vec::new(); // point index of each signal's first point
    let mut messages: Vec<MessageRef> = Vec::new();
    let mut message_index: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut tx_messages: Vec<usize> = Vec::new(); // indexes into `messages`
    for (i, p) in points.iter().enumerate() {
        let key = (
            p.dbc.module.clone(),
            p.message.name.clone(),
            p.signal.name.clone(),
        );
        if let std::collections::btree_map::Entry::Vacant(entry) = signal_ids.entry(key) {
            entry.insert(signal_order.len());
            signal_order.push(i);
        }
        let mref = MessageRef {
            dbc: p.dbc,
            parsed: p.parsed,
            message: p.message,
        };
        let m = *message_index.entry(mref.key()).or_insert_with(|| {
            messages.push(mref);
            messages.len() - 1
        });
        if p.table.writable() && !tx_messages.contains(&m) {
            tx_messages.push(m);
        }
    }
    let signal_id = |p: &Point| {
        signal_ids[&(
            p.dbc.module.clone(),
            p.message.name.clone(),
            p.signal.name.clone(),
        )]
    };
    let message_of = |p: &Point| message_index[&(p.dbc.module.clone(), p.message.name.clone())];

    let mut out = String::from(
        "//! Modbus map generated from `database/*.csv` by `build.rs`.\n\
         //! Do not edit: regenerated on every build, and not committed.\n\
         \n\
         use super::{DataType, Point, SimMessage, TxMessage, WordOrder};\n\
         use crate::can::CanFrame;\n\
         use crate::modbus::Table;\n\
         use embedded_can::{Frame, Id};\n\n",
    );

    // POINTS
    out.push_str("pub static POINTS: &[Point] = &[\n");
    for p in points {
        let (id, extended) = can_id(p.message);
        let (raw_min, raw_max) = raw_bits_range(p.signal);
        let values: Vec<String> = p
            .parsed
            .value_descriptions_for_signal(p.message.id, &p.signal.name)
            .unwrap_or_default()
            .iter()
            .map(|v| format!("({}, {:?})", v.id, v.description))
            .collect();
        let multiplexed = match p.signal.multiplexer_indicator {
            MultiplexIndicator::MultiplexedSignal(n) => format!("Some({n})"),
            _ => "None".into(),
        };
        let tx = if p.table.writable() {
            let m = message_of(p);
            format!(
                "Some({})",
                tx_messages.iter().position(|&t| t == m).unwrap()
            )
        } else {
            "None".into()
        };
        let _ = writeln!(
            out,
            "    Point {{\n        table: Table::{table}, address: {address}, data_type: DataType::{data_type}, word_order: WordOrder::{order}, scale: {scale},\n        name: {name:?}, source: {source:?}, message: {message:?}, signal_name: {signal_name:?},\n        can_id: {id:#x}, extended: {extended}, dbc_file: {dbc_file:?}, map_file: {map_file:?}, line: {line},\n        unit: {unit:?}, description: {description:?},\n        factor: {factor}, offset: {offset}, min: {min}, max: {max}, raw_min: {raw_min}, raw_max: {raw_max},\n        cycle_time_ms: {cycle}, multiplexed: {multiplexed}, values: &[{values}],\n        signal: {signal}, tx_message: {tx},\n    }},",
            table = p.table.rust(),
            address = p.address,
            data_type = p.data_type.rust(),
            order = if p.high_first { "HighFirst" } else { "LowFirst" },
            scale = p.scale.map_or("None".into(), |s| format!("Some({})", lit(s))),
            name = p.name,
            source = source(p.message),
            message = p.message.name,
            signal_name = p.signal.name,
            dbc_file = display_name(&p.dbc.path),
            map_file = p.map_file,
            line = p.line,
            unit = p.signal.unit,
            description = p.description,
            factor = lit(p.signal.factor),
            offset = lit(p.signal.offset),
            min = lit(number(&p.signal.min)),
            max = lit(number(&p.signal.max)),
            raw_min = lit(raw_min),
            raw_max = lit(raw_max),
            cycle = cycle_time_ms(p.parsed, p.message),
            values = values.join(", "),
            signal = signal_id(p),
        );
    }
    out.push_str("];\n\n");

    // TX_MESSAGES
    out.push_str("pub static TX_MESSAGES: &[TxMessage] = &[\n");
    for &m in &tx_messages {
        let mref = &messages[m];
        let (id, extended) = can_id(mref.message);
        let _ = writeln!(
            out,
            "    TxMessage {{ name: {:?}, can_id: {id:#x}, extended: {extended}, cycle_time_ms: {} }},",
            mref.message.name,
            cycle_time_ms(mref.parsed, mref.message)
        );
    }
    out.push_str("];\n\n");

    // decode: per DBC module, the messages with mapped signals.
    out.push_str(
        "/// Calls `out(signal, raw value)` for every mapped signal in a received frame.\n\
         pub fn decode(id: Id, data: &[u8], out: &mut dyn FnMut(usize, f64)) {\n",
    );
    let mut modules: Vec<&DbcFile> = Vec::new();
    for mref in &messages {
        if !modules.iter().any(|d| d.module == mref.dbc.module) {
            modules.push(mref.dbc);
        }
    }
    for dbc in &modules {
        let module = format!("crate::can_messages::{}", dbc.module);
        let _ = writeln!(
            out,
            "    if let Ok(message) = {module}::Messages::from_can_message(id, data) {{\n        match message {{"
        );
        for mref in messages.iter().filter(|m| m.dbc.module == dbc.module) {
            // Distinct signals of this message, in map order.
            let mut signals: Vec<(&Signal, usize)> = Vec::new();
            for &first in &signal_order {
                let p = &points[first];
                if p.dbc.module == dbc.module && p.message.name == mref.message.name {
                    signals.push((p.signal, signal_id(p)));
                }
            }
            let plain: Vec<String> = signals
                .iter()
                .filter(|(s, _)| {
                    !matches!(
                        s.multiplexer_indicator,
                        MultiplexIndicator::MultiplexedSignal(_)
                    )
                })
                .map(|(s, id)| format!("out({id}, m.{}_raw_val() as f64);", field_name(s)))
                .collect();
            let mut groups: BTreeMap<u64, Vec<String>> = BTreeMap::new();
            for (s, id) in &signals {
                if let MultiplexIndicator::MultiplexedSignal(n) = s.multiplexer_indicator {
                    groups
                        .entry(n)
                        .or_default()
                        .push(format!("out({id}, g.{}_raw_val() as f64);", field_name(s)));
                }
            }
            let mut body = plain.join(" ");
            if let (false, Some(mux)) = (groups.is_empty(), multiplexor(mref.message)) {
                let (index, _) = mux_names(mref.message, mux);
                let _ = write!(body, " match m.{}_multiplexed() {{", field_name(mux));
                for (n, calls) in &groups {
                    let _ = write!(
                        body,
                        " Ok({module}::{index}::M{n}(g)) => {{ {} }}",
                        calls.join(" ")
                    );
                }
                body.push_str(" _ => {} }");
            }
            let _ = writeln!(
                out,
                "            {module}::Messages::{}(mut m) => {{ {body} }}",
                type_name(mref.message)
            );
        }
        out.push_str("            _ => {}\n        }\n    }\n");
    }
    out.push_str("}\n\n");

    // encode
    out.push_str(
        "/// Builds TX message `index` from the raw values clients wrote (per signal);\n\
         /// signals without a value are 0.\n\
         pub fn encode(index: usize, raw: &[Option<i64>]) -> Option<CanFrame> {\n    match index {\n",
    );
    for (k, &m) in tx_messages.iter().enumerate() {
        let mref = &messages[m];
        let path = mref.path();
        let mut sets = String::new();
        for &first in &signal_order {
            let p = &points[first];
            let writes_it = points.iter().any(|q| {
                q.table.writable()
                    && q.dbc.module == p.dbc.module
                    && q.message.name == p.message.name
                    && q.signal.name == p.signal.name
            });
            if writes_it && p.dbc.module == mref.dbc.module && p.message.name == mref.message.name {
                let _ = write!(
                    sets,
                    " if let Some(v) = raw[{}] {{ m.set_{}_raw_val(v as _); }}",
                    signal_id(p),
                    field_name(p.signal)
                );
            }
        }
        let _ = writeln!(
            out,
            "        {k} => {{ let mut m = {path}::try_from(&[0u8; {path}::MESSAGE_SIZE][..]).ok()?;{sets} CanFrame::new({path}::MESSAGE_ID, m.raw()) }}"
        );
    }
    out.push_str("        _ => None,\n    }\n}\n\n");

    // Simulation: received messages (not the ones the bridge sends).
    let sim: Vec<&MessageRef> = messages
        .iter()
        .enumerate()
        .filter(|(m, _)| !tx_messages.contains(m))
        .map(|(_, mref)| mref)
        .filter(|mref| {
            mref.message.size <= 8
                && !mref.message.signals.iter().any(|s| {
                    matches!(
                        s.multiplexer_indicator,
                        MultiplexIndicator::MultiplexorAndMultiplexedSignal(_)
                    )
                })
        })
        .collect();
    out.push_str("pub static SIM_MESSAGES: &[SimMessage] = &[\n");
    for mref in &sim {
        let _ = writeln!(
            out,
            "    SimMessage {{ name: {:?}, cycle_time_ms: {} }},",
            mref.message.name,
            cycle_time_ms(mref.parsed, mref.message)
        );
    }
    out.push_str("];\n\n");
    out.push_str(
        "/// Frame `step` of simulated message `index`: every signal sweeps through its\n\
         /// `sim` range from the map, else its DBC range (or its value table);\n\
         /// multiplexed groups take turns.\n\
         pub fn simulate(index: usize, step: u64) -> Option<CanFrame> {\n    use super::{sim_pick, sim_sweep};\n    match index {\n",
    );
    for (k, mref) in sim.iter().enumerate() {
        let path = mref.path();
        let module = mref.module();
        let set = |target: &str, s: &Signal, phase: usize| -> String {
            let values: Vec<i64> = mref
                .parsed
                .value_descriptions_for_signal(mref.message.id, &s.name)
                .unwrap_or_default()
                .iter()
                .map(|v| v.id)
                .collect();
            // The map's `sim` column, if any row of this signal has one.
            let sim = points
                .iter()
                .filter(|p| {
                    p.dbc.module == mref.dbc.module
                        && p.message.name == mref.message.name
                        && p.signal.name == s.name
                })
                .find_map(|p| p.sim);
            let value = if let Some((lo, hi)) = sim {
                format!("sim_sweep({lo}, {hi}, step, {})", phase * 13)
            } else if values.is_empty() {
                let (lo, hi) = raw_range(s);
                let clamp = |v: f64| v.clamp(i64::MIN as f64, i64::MAX as f64) as i64;
                format!(
                    "sim_sweep({}, {}, step, {})",
                    clamp(lo),
                    clamp(hi),
                    phase * 13
                )
            } else {
                let list: Vec<String> = values.iter().map(i64::to_string).collect();
                format!("sim_pick(&[{}], step, {phase})", list.join(", "))
            };
            format!(" {target}.set_{}_raw_val({value} as _);", field_name(s))
        };
        let mut body = String::new();
        for (i, s) in mref.message.signals.iter().enumerate() {
            if s.multiplexer_indicator == MultiplexIndicator::Plain {
                body.push_str(&set("m", s, i));
            }
        }
        if let Some(mux) = multiplexor(mref.message) {
            let (_, group) = mux_names(mref.message, mux);
            let mut values: Vec<u64> = mref
                .message
                .signals
                .iter()
                .filter_map(|s| match s.multiplexer_indicator {
                    MultiplexIndicator::MultiplexedSignal(n) => Some(n),
                    _ => None,
                })
                .collect();
            values.sort_unstable();
            values.dedup();
            if !values.is_empty() {
                let _ = write!(body, " match step % {} {{", values.len());
                for (j, n) in values.iter().enumerate() {
                    let mut sets = String::new();
                    for (i, s) in mref.message.signals.iter().enumerate() {
                        if s.multiplexer_indicator == MultiplexIndicator::MultiplexedSignal(*n) {
                            sets.push_str(&set("g", s, i));
                        }
                    }
                    let _ = write!(
                        body,
                        " {j} => {{ let mut g = {module}::{group}{n}::new();{sets} m.set_m{n}(g).ok()?; }}"
                    );
                }
                body.push_str(" _ => {} }");
            }
        }
        let _ = writeln!(
            out,
            "        {k} => {{ let mut m = {path}::try_from(&[0u8; {path}::MESSAGE_SIZE][..]).ok()?;{body} CanFrame::new({path}::MESSAGE_ID, m.raw()) }}"
        );
    }
    out.push_str("        _ => None,\n    }\n}\n");
    out
}
