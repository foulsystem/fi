// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Reading back a table that a command wrote as NUON.

use std::{cmp::Ordering, collections::HashMap, io, panic, thread};

use nu_protocol::{Value, engine::EngineState};
use nuon::{ToNuonConfig, ToStyle};

use crate::{
    STACK,
    render::{UNITS, duration},
};

#[cfg(test)]
mod tests;

/// The most bytes of text a table is read from.
pub const TABLE_BYTES: usize = 16 * 1024 * 1024;
/// The most rows of a table that is read.
const ROWS: usize = 100_000;
/// The most cells of a table that is read: each row has one for each column, so rows that name
/// their columns each their own way would fill the memory.
const CELLS: usize = 1_000_000;
/// The most brackets inside one another. Nushell's parser calls itself for each, so more could
/// use up the stack.
const DEPTH: usize = 64;

/// A table: its columns, and in each row a cell for each column.
#[derive(Debug, PartialEq, Eq)]
pub struct Table {
    /// The names of the columns, in the order they first appear.
    pub columns: Vec<String>,
    /// Each cell, or none where the table has no value or an empty one.
    pub rows: Vec<Vec<Option<Cell>>>,
}

/// A value in a table.
#[derive(Debug, PartialEq, Eq)]
pub struct Cell {
    /// What it says: a string as it is, anything else as NUON on one line.
    pub text: String,
    /// Where its value stands among those of its column: the smallest is 0, equal ones share a
    /// place. Numbers, file sizes, durations and dates come by value, in this order, before
    /// anything else by text.
    pub order: usize,
}

/// Why a table is not read.
#[derive(Debug, thiserror::Error)]
pub enum TableError {
    /// The text is larger than [`TABLE_BYTES`].
    #[error("the result is larger than 16 MiB: it is not opened")]
    Bytes,
    /// The table has more rows than are read.
    #[error("the table has more than 100000 rows: it is not opened")]
    Rows,
    /// The table has more cells than are read.
    #[error("the table has more than 1000000 cells: it is not opened")]
    Cells,
    /// The thread that reads it did not start.
    #[error("cannot start a thread to read the table")]
    Thread(#[source] io::Error),
}

/// What a cell is sorted by.
#[derive(Debug)]
enum Key {
    /// The value as a float, and as an integer for those a float cannot tell apart.
    Number(f64, i64),
    Filesize(i64),
    Duration(i64),
    /// Nanoseconds since 1970.
    Date(i128),
    Text(String),
}

impl Key {
    fn kind(&self) -> u8 {
        match *self {
            Self::Number(..) => 0,
            Self::Filesize(_) => 1,
            Self::Duration(_) => 2,
            Self::Date(_) => 3,
            Self::Text(_) => 4,
        }
    }

    fn compare(&self, other: &Self) -> Ordering {
        if let Self::Text(ref a) = *self
            && let Self::Text(ref b) = *other
        {
            return a.cmp(b);
        }
        match (self, other) {
            (&Self::Number(a, exact), &Self::Number(b, rest)) => {
                a.total_cmp(&b).then(exact.cmp(&rest))
            }
            (&Self::Filesize(a), &Self::Filesize(b)) | (&Self::Duration(a), &Self::Duration(b)) => {
                a.cmp(&b)
            }
            (&Self::Date(a), &Self::Date(b)) => a.cmp(&b),
            _ => self.kind().cmp(&other.kind()),
        }
    }
}

/// Reads `text` as one NUON table, or list of records, and nothing else. None for any other text.
///
/// # Errors
///
/// When the text or the table is too large.
pub fn table(text: &str) -> Result<Option<Table>, TableError> {
    let text = text.trim_start();
    let Some(inside) = text.strip_prefix('[') else {
        return Ok(None);
    };
    // The newline that ends the output of a command is no part of it.
    let text = text.strip_suffix('\n').unwrap_or(text);
    if text.len() > TABLE_BYTES {
        // Only what starts as a table does is one that is too large, not a long log.
        return if inside.trim_start().starts_with(['[', '{']) {
            Err(TableError::Bytes)
        } else {
            Ok(None)
        };
    }
    let text = text.trim_end();
    if !is_one_list(text.as_bytes()) {
        return Ok(None);
    }
    // Nushell's parser needs more stack than a thread has by default.
    let value = thread::scope(|scope| {
        let reader = thread::Builder::new()
            .stack_size(STACK)
            .spawn_scoped(scope, || nuon::from_nuon(text, None))?;
        Ok(reader
            .join()
            .unwrap_or_else(|panic| panic::resume_unwind(panic)))
    })
    .map_err(TableError::Thread)?;
    let Ok(Value::List { vals, .. }) = value else {
        return Ok(None);
    };
    let count = vals.len();
    let records: Vec<_> = vals
        .into_iter()
        .filter_map(|value| value.into_record().ok())
        .collect();
    if records.len() != count {
        return Ok(None);
    }
    if count > ROWS {
        return Err(TableError::Rows);
    }

    let engine = EngineState::new();
    let mut columns: Vec<String> = Vec::new();
    let mut places: HashMap<String, usize> = HashMap::new();
    let mut rows: Vec<Vec<Option<Cell>>> = Vec::with_capacity(count);
    let mut keys: Vec<Vec<(usize, Key)>> = Vec::new();
    for (row, record) in records.into_iter().enumerate() {
        let mut cells: Vec<Option<Cell>> = Vec::new();
        cells.resize_with(columns.len(), || None);
        for (name, value) in record {
            let column = if let Some(&column) = places.get(&name) {
                column
            } else {
                if count.saturating_mul(columns.len() + 1) > CELLS {
                    return Err(TableError::Cells);
                }
                places.insert(name.clone(), columns.len());
                columns.push(name);
                cells.push(None);
                columns.len() - 1
            };
            let Some((text, key)) = read(&engine, value) else {
                continue;
            };
            if let Some(cell) = cells.get_mut(column) {
                *cell = Some(Cell { text, order: 0 });
                if keys.len() <= column {
                    keys.resize_with(column + 1, Vec::new);
                }
                if let Some(keys) = keys.get_mut(column) {
                    keys.push((row, key));
                }
            }
        }
        rows.push(cells);
    }
    if columns.is_empty() {
        return Ok(None);
    }
    for row in &mut rows {
        row.resize_with(columns.len(), || None);
    }
    for (column, mut keys) in keys.into_iter().enumerate() {
        keys.sort_by(|a, b| a.1.compare(&b.1));
        let mut order = 0;
        let mut before: Option<&Key> = None;
        for &(row, ref key) in &keys {
            if before.is_some_and(|before| before.compare(key).is_ne()) {
                order += 1;
            }
            before = Some(key);
            if let Some(cell) = rows
                .get_mut(row)
                .and_then(|row| row.get_mut(column))
                .and_then(Option::as_mut)
            {
                cell.order = order;
            }
        }
    }
    Ok(Some(Table { columns, rows }))
}

/// Whether `text` is one list that closes at its end, with no more than [`DEPTH`] brackets inside
/// one another. It follows Nushell's lexer for what hides a bracket, and refuses what it would
/// have to guess about: comments and interpolated strings.
fn is_one_list(text: &[u8]) -> bool {
    let mut open: Vec<u8> = Vec::new();
    let mut at = 0;
    let mut before = None;
    while let Some(&byte) = text.get(at) {
        match byte {
            b'[' | b'{' | b'(' => {
                if open.len() >= DEPTH {
                    return false;
                }
                open.push(match byte {
                    b'[' => b']',
                    b'{' => b'}',
                    _ => b')',
                });
            }
            b']' | b'}' | b')' => {
                if open.pop() != Some(byte) {
                    return false;
                }
                if open.is_empty() {
                    return at + 1 == text.len();
                }
            }
            b'\'' | b'"' | b'`' => {
                if before == Some(b'$') {
                    return false;
                }
                let Some(end) = closing(text, at + 1, byte) else {
                    return false;
                };
                at = end;
            }
            b'r' if text.get(at + 1) == Some(&b'#') => {
                let Some(end) = raw_string(text, at + 1) else {
                    return false;
                };
                at = end;
            }
            // Only inside a word it starts no comment.
            b'#' if !before.is_some_and(|before: u8| {
                before.is_ascii_alphanumeric() || before == b'_' || !before.is_ascii()
            }) =>
            {
                return false;
            }
            _ => {}
        }
        before = text.get(at).copied();
        at += 1;
    }
    false
}

/// Where the string that `quote` opened before `at` is closed.
fn closing(text: &[u8], mut at: usize, quote: u8) -> Option<usize> {
    while let Some(&byte) = text.get(at) {
        if byte == quote {
            return Some(at);
        }
        // Only a double quoted string has escapes.
        at += if byte == b'\\' && quote == b'"' { 2 } else { 1 };
    }
    None
}

/// Where the raw string whose first `#` is at `at` ends: `r#'…'#`.
fn raw_string(text: &[u8], at: usize) -> Option<usize> {
    let sharps = text.get(at..)?.iter().take_while(|&&c| c == b'#').count();
    let body = at + sharps;
    if text.get(body) != Some(&b'\'') {
        return None;
    }
    let mut end = body + 1;
    loop {
        let rest = text.get(end..)?;
        let quote = end + rest.iter().position(|&c| c == b'\'')?;
        let after = text.get(quote + 1..quote + 1 + sharps)?;
        if after.iter().all(|&c| c == b'#') {
            return Some(quote + sharps);
        }
        end = quote + 1;
    }
}

/// The text of a value and what it is sorted by. None for no value and for an empty one.
fn read(engine: &EngineState, value: Value) -> Option<(String, Key)> {
    Some(match value {
        Value::Nothing { .. } => return None,
        Value::String { val, .. } => {
            if val.is_empty() {
                return None;
            }
            let key = written_duration(&val).map_or_else(|| Key::Text(val.clone()), Key::Duration);
            (val, key)
        }
        Value::Duration { val, .. } => (duration(val), Key::Duration(val)),
        Value::Int { val, .. } => (val.to_string(), Key::Number(float(val), val)),
        Value::Float { val, .. } => {
            // Past the range of an integer it takes the nearest one, which is good enough to
            // break a tie.
            #[expect(
                clippy::as_conversions,
                clippy::cast_possible_truncation,
                reason = "only to break a tie between floats"
            )]
            let exact = val as i64;
            (nuon(engine, &value)?, Key::Number(val, exact))
        }
        Value::Filesize { val, .. } => (nuon(engine, &value)?, Key::Filesize(val.get())),
        Value::Date { val, .. } => (
            nuon(engine, &value)?,
            Key::Date(val.timestamp().as_nanosecond()),
        ),
        Value::Bool { .. }
        | Value::Glob { .. }
        | Value::Range { .. }
        | Value::Record { .. }
        | Value::List { .. }
        | Value::Closure { .. }
        | Value::Error { .. }
        | Value::Binary { .. }
        | Value::CellPath { .. }
        | Value::Custom { .. } => {
            let text = nuon(engine, &value)?;
            (text.clone(), Key::Text(text))
        }
    })
}

#[expect(
    clippy::as_conversions,
    clippy::cast_precision_loss,
    reason = "the integer breaks the ties"
)]
fn float(value: i64) -> f64 {
    value as f64
}

fn nuon(engine: &EngineState, value: &Value) -> Option<String> {
    let config = ToNuonConfig::default()
        .style(ToStyle::Raw)
        .raw_strings(true)
        .serialize_types(true);
    nuon::to_nuon(engine, value, config).ok()
}

/// The nanoseconds of a duration as the log writes it: `1.5sec`.
fn written_duration(text: &str) -> Option<i64> {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let split = digits.find(|c: char| !c.is_ascii_digit() && c != '.')?;
    let (size, unit) = digits.split_at(split);
    let unit = if unit == "ns" {
        1
    } else {
        UNITS.into_iter().find(|known| known.0 == unit)?.1
    };
    let (whole, tenth) = size.split_once('.').unwrap_or((size, "0"));
    if tenth.len() != 1 {
        return None;
    }
    let tenths = whole.parse::<u64>().ok()?.checked_mul(10)?;
    let tenths = tenths.checked_add(tenth.parse().ok()?)?;
    let size = i64::try_from(tenths.checked_mul(unit)? / 10).ok()?;
    Some(if text.starts_with('-') { -size } else { size })
}
