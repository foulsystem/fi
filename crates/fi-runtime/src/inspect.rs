// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a session holds, for the user to look at: what fills its context, and the tables among its
//! results.

use std::{
    cmp::Reverse,
    collections::HashMap,
    fs::File,
    io::Read as _,
    path::{Path, PathBuf},
};

use fi_core::{CallId, Compaction, Content, Entry, Part, Preamble, ToolResult};
use fi_nu::{TABLE_BYTES, Table, TableError};
use fi_store::{Child, Record, estimated_tokens};

use crate::{compact, input::Input, output, toolbox};

#[cfg(test)]
mod tests;

/// What fills the context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filled {
    /// The largest first.
    pub rows: Vec<Share>,
    /// The tokens of the view a compaction would store now. None when there is nothing to
    /// compact.
    pub compaction: Option<u64>,
}

/// What one thing takes of the context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Share {
    /// What it is.
    pub name: String,
    /// Its tokens. Those of all rows are what the context has.
    pub tokens: u64,
    /// How many entries it is made of: none for what is not stored as entries.
    pub entries: usize,
}

/// A result of `nu` that is a table.
#[derive(Debug)]
pub struct Found {
    /// What was run.
    pub command: String,
    /// What it wrote.
    pub table: Table,
}

/// A piece of the context.
struct Piece {
    name: String,
    tokens: u64,
    /// The place of its entry in the context.
    entry: Option<usize>,
}

/// The entries of `history`, a whole session, that the next request sends.
#[must_use]
pub fn context(history: &[Record]) -> &[Record] {
    let start = history
        .iter()
        .rposition(|record| matches!(record.entry, Entry::Compaction(_)));
    history.get(start.unwrap_or(0)..).unwrap_or_default()
}

/// The calls of the model in `context`, by their number.
fn calls(context: &[Record]) -> HashMap<&CallId, (&str, &str)> {
    let parts = context.iter().flat_map(|record| {
        if let Entry::Assistant { ref parts, .. } = record.entry {
            parts.as_slice()
        } else {
            &[]
        }
    });
    parts
        .filter_map(|part| match *part {
            Part::Call(ref call) => Some((&call.id, (call.name.as_str(), call.input.get()))),
            Part::Text(_) => None,
        })
        .collect()
}

/// What fills the context at the end of `history`, a whole session with these `children` whose
/// requests start with `preamble`, and what a compaction under `limit` would leave of it.
///
/// Each piece is estimated from its bytes, and all are scaled so that those up to the last
/// response are what the provider counted for it.
#[must_use]
pub fn filled(
    preamble: Preamble<'_>,
    history: &[Record],
    children: &[Child],
    limit: u64,
) -> Filled {
    let sent = context(history);
    let tools: usize = preamble
        .tools
        .iter()
        .filter(|tool| !tool.deferred)
        .map(|tool| tool.name.len() + tool.description.len() + tool.input.get().len())
        .sum();
    let piece = |name: &str, bytes: usize, entry| Piece {
        name: name.to_owned(),
        tokens: estimated_tokens(bytes),
        entry,
    };
    let mut pieces = vec![
        piece("system prompt", preamble.system.len(), None),
        piece("tools", tools, None),
    ];
    let calls = calls(sent);
    let mut response = None;
    for (at, record) in sent.iter().enumerate() {
        match record.entry {
            Entry::User(ref content) => {
                pieces.push(piece("your messages", texts(content), Some(at)));
            }
            Entry::Assistant {
                ref parts, usage, ..
            } => {
                let bytes = parts
                    .iter()
                    .map(|part| match *part {
                        Part::Text(ref text) => text.len(),
                        Part::Call(ref call) => call.name.len() + call.input.get().len(),
                    })
                    .sum();
                pieces.push(piece("answers", bytes, Some(at)));
                response = Some((pieces.len(), usage.context()));
            }
            Entry::Results(ref results) => {
                pieces.extend(results.iter().map(|result| {
                    let name = calls
                        .get(&result.call)
                        .map_or_else(|| "results".to_owned(), |call| named(call.0, call.1));
                    Piece {
                        name,
                        tokens: estimated_tokens(texts(&result.content)),
                        entry: Some(at),
                    }
                }));
            }
            Entry::Compaction(ref compaction) => {
                let bytes = match *compaction {
                    Compaction::View(ref view) => view.len(),
                    Compaction::Native { ref native, .. } => native.get().len(),
                };
                pieces.push(piece("compacted", bytes, Some(at)));
            }
            Entry::Report(ref report) => {
                pieces.push(piece("reports", report.to_string().len(), Some(at)));
            }
            Entry::Effort(_) => {}
        }
    }
    scale(&mut pieces, response);
    let answered = response.is_some();
    Filled {
        rows: rows(pieces),
        compaction: answered
            .then(|| estimated_tokens(compact::stored(history, children, limit).len())),
    }
}

/// The bytes of the texts of `content`. A media has none that say its tokens.
fn texts(content: &[Content]) -> usize {
    content
        .iter()
        .map(|piece| match *piece {
            Content::Text(ref text) => text.len(),
            Content::Media { .. } => 0,
        })
        .sum()
}

/// The row of the results of a call of `tool` with `input`.
fn named(tool: &str, input: &str) -> String {
    match Input::parse(tool, input) {
        Ok(Input::Nu { command, .. }) => {
            let mut words = command.split_whitespace().peekable();
            // What only says how to run the first word.
            let mut first = None;
            for word in words.by_ref() {
                let word = word.trim_start_matches('^');
                if !word.is_empty() && word != "rtk" {
                    first = Some(word);
                    break;
                }
            }
            let second = words.next().filter(|word| *word != "|");
            let words: Vec<&str> = first.into_iter().chain(second).collect();
            format!("nu: {}", words.join(" "))
        }
        Ok(Input::Read { path, .. } | Input::Edit { path, .. } | Input::Write { path, .. }) => {
            format!("{tool} {path}")
        }
        Err(_) => tool.to_owned(),
    }
}

/// Scales `pieces` so that the first `response.0` of them have `response.1` tokens together.
fn scale(pieces: &mut [Piece], response: Option<(usize, u64)>) {
    let Some((up_to, counted)) = response else {
        return;
    };
    let estimated: u64 = pieces.iter().take(up_to).map(|piece| piece.tokens).sum();
    if estimated == 0 || counted == 0 {
        return;
    }
    let scaled = |sum: u64| u128::from(sum) * u128::from(counted) / u128::from(estimated);
    // Of the sums, so that rounding adds up to nothing.
    let mut sum = 0;
    for piece in pieces {
        let before = scaled(sum);
        sum += piece.tokens;
        piece.tokens = u64::try_from(scaled(sum) - before).unwrap_or(u64::MAX);
    }
}

/// One row for each name of `pieces`, the largest first.
fn rows(pieces: Vec<Piece>) -> Vec<Share> {
    let mut rows: Vec<Share> = Vec::new();
    let mut places: HashMap<String, (usize, Option<usize>)> = HashMap::new();
    for piece in pieces {
        let place = places.entry(piece.name.clone()).or_insert_with(|| {
            rows.push(Share {
                name: piece.name,
                tokens: 0,
                entries: 0,
            });
            (rows.len() - 1, None)
        });
        if let Some(row) = rows.get_mut(place.0) {
            row.tokens += piece.tokens;
            // Two results of one entry count it once.
            if piece.entry.is_some() && piece.entry != place.1 {
                row.entries += 1;
                place.1 = piece.entry;
            }
        }
    }
    rows.sort_by_key(|row| Reverse(row.tokens));
    rows
}

/// The results of `nu` in the context at the end of `history` that did not fail and are tables, in
/// their order. A result that was cut is read from its file, if that is in `directory`, the one of
/// the session.
///
/// It reads files and parses them: call it off a thread that must not wait.
///
/// # Errors
///
/// When the last table is too large to be read.
pub fn tables(history: &[Record], directory: &Path) -> Result<Vec<Found>, TableError> {
    let context = context(history);
    let calls = calls(context);
    let results = context.iter().rev().flat_map(|record| {
        let results: &[ToolResult] = if let Entry::Results(ref results) = record.entry {
            results
        } else {
            &[]
        };
        results.iter().rev()
    });
    let mut found = Vec::new();
    for result in results.filter(|result| !result.failed) {
        let Some(&(tool, input)) = calls.get(&result.call) else {
            continue;
        };
        let Ok(Input::Nu { command, .. }) = Input::parse(tool, input) else {
            continue;
        };
        let [Content::Text(ref sent), ..] = result.content[..] else {
            continue;
        };
        let sent = toolbox::printed(sent);
        let saved;
        let written = match output::saved_at(sent) {
            Some(path) => {
                let Some(read) = read_inside(path, directory) else {
                    continue;
                };
                saved = read;
                &saved
            }
            None => sent,
        };
        match fi_nu::table(written) {
            Ok(Some(table)) => found.push(Found { command, table }),
            // The last table is too large: say so, rather than show an older one.
            Err(error) if found.is_empty() => return Err(error),
            // Not a table, or an older one that is too large: it is left out.
            Ok(None) | Err(_) => {}
        }
    }
    found.reverse();
    Ok(found)
}

/// The start of the file at `path`, as far as a table is read, if it is a file in `directory`.
fn read_inside(path: &Path, directory: &Path) -> Option<String> {
    let path: PathBuf = path.canonicalize().ok()?;
    if !path.starts_with(directory.canonicalize().ok()?) || !path.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    // Past the limit by a newline and one more, so that a larger file is seen to be one.
    let most = u64::try_from(TABLE_BYTES).map_or(u64::MAX, |most| most.saturating_add(2));
    File::open(path)
        .ok()?
        .take(most)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}
