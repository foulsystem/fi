// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Whether files are still as the model saw them, and the notes that say which are not.
//!
//! A note is `<path> changed: <status>` followed by the text of a `read`, or `<path> changed`, or
//! `<path> deleted`.

use std::{
    collections::{BTreeMap, HashMap},
    fs, io,
    os::unix::fs::MetadataExt as _,
    path::{Path, PathBuf},
};

use crate::{
    read::{self, Contents, MOST_TEXT},
    shown::{File, Shown},
};

/// The most bytes of status and text that a note gives.
const MOST_NOTE: usize = 2 * 1024;
/// The most files one call of [`notes`] names.
const MOST_NAMED: usize = 20;

/// What a file looked like when it was last found as the model saw it.
#[derive(Debug, PartialEq, Eq)]
struct Look {
    size: u64,
    /// Seconds and nanoseconds.
    modified: (i64, i64),
    inode: u64,
}

/// Saves [`notes`] from reading the files that nothing touched.
#[derive(Debug, Default)]
pub struct Looks(HashMap<PathBuf, Look>);

/// What a file is, next to what is known of it.
enum Now {
    Same,
    Changed,
    Deleted,
}

/// What a text of a note says.
pub(crate) enum Note<'a> {
    /// The status of the text that follows.
    Read(&'a str),
    Changed,
    Deleted,
}

fn look(path: &Path) -> Option<Look> {
    let metadata = fs::metadata(path).ok()?;
    Some(Look {
        size: metadata.len(),
        modified: (metadata.mtime(), metadata.mtime_nsec()),
        inode: metadata.ino(),
    })
}

/// Compares the file at `path` with what is known of it, by content.
fn compare(file: &File, path: &Path) -> Now {
    let gone = |error: &io::Error| {
        matches!(
            error.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
        )
    };
    // Looked at before it is opened: opening a FIFO waits for someone to write to it.
    let text = match fs::metadata(path) {
        Err(ref error) if gone(error) => return Now::Deleted,
        Ok(metadata) if metadata.is_file() && metadata.len() <= MOST_TEXT => {
            fs::read_to_string(path)
        }
        Ok(_) | Err(_) => return Now::Changed,
    };
    match text {
        Ok(ref text) if holds(file, text) => Now::Same,
        _ => Now::Changed,
    }
}

/// Whether `text` is the file as it was known whole, or still has every known run, in order.
fn holds(file: &File, text: &str) -> bool {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    if file.whole {
        return file.lines().eq(lines);
    }
    let mut rest = lines.as_slice();
    file.runs().all(|run| {
        let found = rest.windows(run.len()).position(|lines| *lines == run);
        let after = found.and_then(|at| rest.get(at..)?.get(run.len()..));
        rest = after.unwrap_or_default();
        after.is_some()
    })
}

/// How a note calls `path`.
fn name(cwd: &Path, path: &Path) -> String {
    path.strip_prefix(cwd).unwrap_or(path).display().to_string()
}

/// The texts that tell of a file that changed: what a `read` gives when the model knew all of it
/// and that is short, else its name.
fn told(file: &File, cwd: &Path, path: &Path, skip: bool) -> Vec<String> {
    let name = name(cwd, path);
    if file.whole
        && let Ok(Contents::Text { status, text }) =
            read::of(path, None, None, skip.then_some(file))
        && !status.contains(", continue at ")
        && status.len() + text.len() <= MOST_NOTE
    {
        return vec![format!("{name} changed: {status}"), text];
    }
    vec![format!("{name} changed")]
}

/// The notes of the known files that changed or are gone and were not named yet, for at most 20
/// of them. `skip` leaves out of a text the lines already shown. [`Shown::noted`] takes them.
pub fn notes(shown: &Shown, looks: &mut Looks, cwd: &Path, skip: bool) -> Vec<String> {
    let mut texts: Vec<String> = Vec::new();
    let (mut named, mut more): (usize, usize) = (0, 0);
    for (path, file) in shown.files().filter(|&(_, file)| !file.marked) {
        // Taken before the content, so that a change in between is seen the next time.
        let seen = look(path);
        if seen.is_some() && looks.0.get(path) == seen.as_ref() {
            continue;
        }
        let now = compare(file, path);
        if matches!(now, Now::Same) {
            if let Some(seen) = seen {
                looks.0.insert(path.clone(), seen);
            }
            continue;
        }
        // Else a file put back as it was at an earlier look would not be looked at.
        looks.0.remove(path);
        if named == MOST_NAMED {
            more += 1;
        } else {
            named += 1;
            if matches!(now, Now::Deleted) {
                texts.push(format!("{} deleted", name(cwd, path)));
            } else {
                texts.extend(told(file, cwd, path, skip));
            }
        }
    }
    if more > 0 {
        texts.push(format!("and {more} more files changed"));
    }
    texts
}

/// The note to give instead of writing `path`, when the model has not seen what it holds. A file
/// that is not known, or gone, can be written.
#[must_use]
pub fn unseen(shown: &Shown, cwd: &Path, path: &Path, skip: bool) -> Option<Vec<String>> {
    let file = shown.file(path)?;
    match compare(file, path) {
        Now::Deleted => None,
        Now::Same if !file.marked => None,
        Now::Same | Now::Changed => Some(told(file, cwd, path, skip)),
    }
}

/// The known path that `text` is a note of, and what it says. The longest one, so that a path
/// that holds ` changed` is not taken for a shorter one.
pub(crate) fn parse<'a>(
    known: &BTreeMap<PathBuf, File>,
    cwd: &Path,
    text: &'a str,
) -> Option<(PathBuf, Note<'a>)> {
    known
        .keys()
        .filter_map(|path| {
            let rest = text.strip_prefix(&name(cwd, path))?;
            let note = match rest {
                " changed" => Note::Changed,
                " deleted" => Note::Deleted,
                _ => Note::Read(rest.strip_prefix(" changed: ")?),
            };
            Some((rest.len(), path, note))
        })
        .min_by_key(|&(rest, ..)| rest)
        .map(|(_, path, note)| (path.clone(), note))
}
