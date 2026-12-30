// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `edit`: pieces of a file replaced, all or none.

use std::{
    cmp::Reverse,
    fs, io,
    path::{Path, PathBuf},
};

use crate::{
    changed::{Changed, counted},
    write::{WriteError, replace},
};

/// The number of places an ambiguous `old` is reported at.
const MOST_PLACES: usize = 10;
/// The most bytes of closest lines an error shows.
const MOST_CLOSEST: usize = 16 * 1024;

/// One piece of a file to replace.
#[derive(Clone, Debug)]
pub struct Edit {
    /// The text that is there once.
    pub old: String,
    /// What takes its place.
    pub new: String,
}

/// Why nothing was edited. Edits are numbered from 1.
#[derive(Debug, thiserror::Error)]
pub enum EditError {
    /// There was nothing to do.
    #[error("`edits` is empty")]
    NoEdits,
    /// An edit has nothing to look for.
    #[error("edit {edit}: `old` is empty")]
    EmptyOld {
        /// The edit.
        edit: usize,
    },
    /// An edit would change nothing.
    #[error("edit {edit}: `old` and `new` are the same")]
    Same {
        /// The edit.
        edit: usize,
    },
    /// An `old` is not in the file.
    #[error("edit {edit}: `old` was not found{closest}")]
    NotFound {
        /// The edit.
        edit: usize,
        /// The lines of the file that are the most like it, or nothing.
        closest: String,
    },
    /// An `old` is in the file more than once.
    #[error("edit {edit}: `old` was found at lines {lines}: it must be there once")]
    Ambiguous {
        /// The edit.
        edit: usize,
        /// Where.
        lines: String,
    },
    /// Two edits change the same text.
    #[error("edits {first} and {second} overlap")]
    Overlap {
        /// One edit.
        first: usize,
        /// The other.
        second: usize,
    },
    /// The file could not be read as text.
    #[error("cannot read {}", path.display())]
    Read {
        /// The file.
        path: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
    /// The path names no regular file.
    #[error("{} is not a regular file", path.display())]
    NotFile {
        /// The path.
        path: PathBuf,
    },
    /// The file could not be replaced.
    #[error(transparent)]
    Write(#[from] WriteError),
}

/// An edit found in a text.
pub(crate) struct Span {
    number: usize,
    start: usize,
    end: usize,
    new: String,
}

/// Replaces each `old` of `edits`, looked for in the file as it is, by its `new`. Says which
/// lines of the new file changed, and counts them.
///
/// # Errors
///
/// When an edit is wrong, and then the file is not changed, or the file cannot be read or
/// replaced.
pub fn edit(path: &Path, edits: &[Edit]) -> Result<Changed, EditError> {
    if edits.is_empty() {
        return Err(EditError::NoEdits);
    }
    let failed = |source| EditError::Read {
        path: path.to_owned(),
        source,
    };
    // Looked at before it is opened: opening a FIFO waits for someone to write to it.
    if !fs::metadata(path).map_err(failed)?.is_file() {
        return Err(EditError::NotFile {
            path: path.to_owned(),
        });
    }
    let text = fs::read_to_string(path).map_err(failed)?;
    let mut spans: Vec<Span> = Vec::new();
    for (index, edit) in edits.iter().enumerate() {
        spans.push(find(&text, index + 1, edit)?);
    }
    let changed = applied(&text, &mut spans)?;
    replace(path, changed.as_bytes())?;
    Ok(Changed {
        said: report(&changed, &spans),
        lines: Some(counted(text.as_bytes(), changed.as_bytes())),
    })
}

/// `text` with what `spans` found in it replaced. Leaves them in the order of the text.
pub(crate) fn applied(text: &str, spans: &mut [Span]) -> Result<String, EditError> {
    spans.sort_by_key(|span| span.start);
    for pair in spans.windows(2) {
        if let [ref before, ref after] = *pair
            && before.end > after.start
        {
            return Err(EditError::Overlap {
                first: before.number.min(after.number),
                second: before.number.max(after.number),
            });
        }
    }
    let mut changed = text.to_owned();
    // From the end, so that the places before stay where they are.
    for span in spans.iter().rev() {
        changed.replace_range(span.start..span.end, &span.new);
    }
    Ok(changed)
}

/// Where the `old` of `edit` is, the edit number `number`.
fn find(text: &str, number: usize, edit: &Edit) -> Result<Span, EditError> {
    if edit.old.is_empty() {
        return Err(EditError::EmptyOld { edit: number });
    }
    if edit.old == edit.new {
        return Err(EditError::Same { edit: number });
    }
    let (found, old, new) = matched(&[text], edit);
    match found[..] {
        [] => Err(EditError::NotFound {
            edit: number,
            closest: closest(text, &edit.old),
        }),
        [(_, start)] => Ok(Span {
            number,
            start,
            end: start + old.len(),
            new,
        }),
        _ => {
            let starts: Vec<usize> = found.iter().map(|&(_, start)| start).collect();
            Err(EditError::Ambiguous {
                edit: number,
                lines: listed(text, &starts),
            })
        }
    }
}

/// The only place of the `old` of `edit` in `texts`, pieces of one file: which text, and where.
pub(crate) fn only(texts: &[&str], number: usize, edit: &Edit) -> Option<(usize, Span)> {
    if edit.old.is_empty() {
        return None;
    }
    let (found, old, new) = matched(texts, edit);
    let [(text, start)] = found[..] else {
        return None;
    };
    let span = Span {
        number,
        start,
        end: start + old.len(),
        new,
    };
    Some((text, span))
}

/// Where the `old` of `edit` starts in `texts`, as `(text, byte)`, and the `old` and `new` that
/// are meant: in a file with `\r\n`, those a model wrote with `\n`.
fn matched(texts: &[&str], edit: &Edit) -> (Vec<(usize, usize)>, String, String) {
    let all = |old: &str| -> Vec<(usize, usize)> {
        texts
            .iter()
            .enumerate()
            .flat_map(|(index, text)| places(text, old).into_iter().map(move |at| (index, at)))
            .collect()
    };
    let mut old = edit.old.clone();
    let mut new = edit.new.clone();
    let mut found = all(&old);
    // A model writes `\n` for the line ends of a file that has `\r\n`. An `old` of one line is
    // found all the same, and says nothing of the line ends in `new`.
    let windows = texts.iter().any(|text| text.contains("\r\n"));
    if windows && (found.is_empty() || !old.contains('\n')) {
        old = crlf(&old);
        new = crlf(&new);
        found = all(&old);
    }
    (found, old, new)
}

/// Where `old` starts in `text`, matches that overlap too. No more than one past
/// [`MOST_PLACES`].
fn places(text: &str, old: &str) -> Vec<usize> {
    let step = old.chars().next().map_or(1, char::len_utf8);
    let mut places: Vec<usize> = Vec::new();
    let mut from = 0;
    while places.len() <= MOST_PLACES
        && let Some(found) = text.get(from..).and_then(|rest| rest.find(old))
    {
        places.push(from + found);
        from += found + step;
    }
    places
}

fn crlf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

/// The number of the line that holds the byte at `place`.
fn line_of(text: &str, place: usize) -> usize {
    1 + text
        .bytes()
        .take(place)
        .filter(|byte| *byte == b'\n')
        .count()
}

/// The lines of `places`, as `3, 40 and 77`.
fn listed(text: &str, places: &[usize]) -> String {
    let mut lines: Vec<String> = places
        .iter()
        .take(MOST_PLACES)
        .map(|place| line_of(text, *place).to_string())
        .collect();
    let last = if places.len() > MOST_PLACES {
        Some("more".to_owned())
    } else {
        lines.pop()
    };
    match last {
        Some(last) => format!("{} and {last}", lines.join(", ")),
        None => String::new(),
    }
}

/// The lines of `text` that are the most like those of `old`, spaces at their ends aside, when at
/// least half of them are equal.
fn closest(text: &str, old: &str) -> String {
    let wanted: Vec<&str> = old.lines().map(str::trim).collect();
    let lines: Vec<&str> = text.lines().collect();
    let trimmed: Vec<&str> = lines.iter().map(|line| line.trim()).collect();
    // `old` is not empty, so it has a line.
    let best = trimmed
        .windows(wanted.len())
        .enumerate()
        .map(|(start, window)| {
            let equal = window.iter().zip(&wanted).filter(|pair| pair.0 == pair.1);
            (equal.count(), Reverse(start))
        })
        .max();
    let Some((equal, Reverse(start))) = best else {
        return String::new();
    };
    if equal * 2 < wanted.len() {
        return String::new();
    }
    let shown: Vec<&str> = lines
        .iter()
        .skip(start)
        .take(wanted.len())
        .copied()
        .collect();
    let shown = shown.join("\n");
    let range = format!("{}-{}", start + 1, start + wanted.len());
    if shown.len() > MOST_CLOSEST {
        format!(". The closest lines are {range}")
    } else {
        format!(". The closest lines are {range}:\n{shown}")
    }
}

/// `edited lines 40-45`, one range per span of `spans`, in order, numbered in `changed`.
fn report(changed: &str, spans: &[Span]) -> String {
    // A deletion at the end is after the last line.
    let total = changed.split_inclusive('\n').count().max(1);
    let (mut added, mut removed) = (0, 0);
    let ranges: Vec<String> = spans
        .iter()
        .map(|span| {
            let first = line_of(changed, span.start + added - removed);
            let new = span.new.strip_suffix('\n').unwrap_or(&span.new);
            let last = first + new.matches('\n').count();
            added += span.new.len();
            removed += span.end - span.start;
            format!("{}-{}", first.min(total), last.min(total))
        })
        .collect();
    format!("edited lines {}", ranges.join(", "))
}
