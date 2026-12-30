// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! How a value looks in the log.

use std::{fs::File, io::Write as _};

use nu_protocol::{ShellError, Value, engine::EngineState, shell_error::io::IoError};
use nuon::{ToNuonConfig, ToStyle};

/// The units of a duration, in nanoseconds, largest first.
pub(crate) const UNITS: [(&str, u64); 7] = [
    ("wk", 604_800_000_000_000),
    ("day", 86_400_000_000_000),
    ("hr", 3_600_000_000_000),
    ("min", 60_000_000_000),
    ("sec", 1_000_000_000),
    ("ms", 1_000_000),
    ("µs", 1_000),
];

/// Writes a value: tables, records and lists as NUON, binary as it is, anything else as text.
pub(crate) fn write(
    engine: &EngineState,
    value: Value,
    mut log: &File,
    newline: bool,
) -> Result<(), ShellError> {
    let span = value.span();
    let bytes = match plain(value) {
        Value::Nothing { .. } => return Ok(()),
        Value::Binary { val, .. } => val.into_owned(),
        ref value @ (Value::List { .. } | Value::Record { .. } | Value::Closure { .. }) => {
            let config = ToNuonConfig::default()
                .style(ToStyle::Raw)
                .raw_strings(true)
                .serialize_types(true);
            nuon::to_nuon(engine, value, config)?.into_bytes()
        }
        value @ (Value::Bool { .. }
        | Value::Int { .. }
        | Value::Float { .. }
        | Value::String { .. }
        | Value::Glob { .. }
        | Value::Filesize { .. }
        | Value::Duration { .. }
        | Value::Date { .. }
        | Value::Range { .. }
        | Value::CellPath { .. }
        | Value::Error { .. }
        | Value::Custom { .. }) => value
            .to_expanded_string("\n", engine.get_config())
            .into_bytes(),
    };
    let ended = !newline || bytes.ends_with(b"\n");
    log.write_all(&bytes)
        .and_then(|()| if ended { Ok(()) } else { log.write_all(b"\n") })
        .map_err(|error| IoError::new(error, span, None).into())
}

/// Replaces what NUON cannot hold, which would lose the whole value, and rounds durations.
fn plain(value: Value) -> Value {
    let span = value.span();
    match value {
        Value::Error { error, .. } => Value::string(error.to_string(), span),
        Value::Custom { val, .. } => match val.to_base_value(span) {
            // One that gives itself back would never end.
            Ok(Value::Custom { .. }) | Err(_) => Value::string(val.type_name(), span),
            Ok(base) => plain(base),
        },
        Value::Duration { val, .. } => Value::string(duration(val), span),
        Value::List { vals, .. } => Value::list(vals.into_iter().map(plain).collect(), span),
        Value::Record { val, .. } => Value::record(
            val.into_owned()
                .into_iter()
                .map(|(name, value)| (name, plain(value)))
                .collect(),
            span,
        ),
        Value::Nothing { .. }
        | Value::Bool { .. }
        | Value::Int { .. }
        | Value::Float { .. }
        | Value::String { .. }
        | Value::Glob { .. }
        | Value::Filesize { .. }
        | Value::Date { .. }
        | Value::Range { .. }
        | Value::Closure { .. }
        | Value::Binary { .. }
        | Value::CellPath { .. } => value,
    }
}

/// In the largest unit that fits, with at most one decimal.
pub(crate) fn duration(nanoseconds: i64) -> String {
    let sign = if nanoseconds < 0 { "-" } else { "" };
    let size = nanoseconds.unsigned_abs();
    let Some((name, unit)) = UNITS.into_iter().find(|unit| size >= unit.1) else {
        return format!("{sign}{size}ns");
    };
    let tenths = size.saturating_add(unit / 20) / (unit / 10);
    match tenths % 10 {
        0 => format!("{sign}{}{name}", tenths / 10),
        tenth => format!("{sign}{}.{tenth}{name}", tenths / 10),
    }
}
