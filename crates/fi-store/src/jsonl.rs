// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A session as a file of JSON lines in its directory, only appended to. Nothing about it is kept
//! in memory: each read and each append starts from the file.

pub(crate) mod v1;

use std::{
    collections::BTreeMap,
    error::Error,
    fs::{self, File},
    io::{self, BufRead as _, BufReader, Read as _, Write},
    iter,
    os::unix::fs::OpenOptionsExt as _,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::value::RawValue;

use crate::{NewSession, Row, StoreError, Stored};

/// The name of the file, in the directory of the session.
pub(crate) const FILE: &str = "session.jsonl";

/// Why the file could not be used.
#[derive(Debug, thiserror::Error)]
enum FileError {
    #[error("cannot use {}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("line {line} of {} is broken", path.display())]
    Broken { path: PathBuf, line: usize },
}

/// The file of one session.
#[derive(Debug)]
pub(crate) struct Journal {
    path: PathBuf,
}

/// What the whole lines of a file say.
struct Tree<'a> {
    entries: BTreeMap<i64, v1::Entry<'a>>,
    head: Option<i64>,
}

impl<'a> Tree<'a> {
    /// Takes the entries from `last` back through their parents, newest first.
    fn path(mut self, last: Option<i64>) -> impl Iterator<Item = (i64, v1::Entry<'a>)> {
        let mut next: Option<i64> = last;
        iter::from_fn(move || {
            let (id, entry) = self.entries.remove_entry(&next?)?;
            next = entry.parent;
            Some((id, entry))
        })
    }
}

impl Journal {
    /// The file of the session whose directory this is.
    pub(crate) fn at(directory: &Path) -> Self {
        Self {
            path: directory.join(FILE),
        }
    }

    pub(crate) fn exists(&self) -> bool {
        self.path.is_file()
    }

    /// Creates the file of a session in its `directory`.
    pub(crate) fn create(directory: &Path, session: &NewSession<'_>) -> Result<Self, StoreError> {
        let journal = Self::at(directory);
        File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&journal.path)
            .and_then(|mut file| write(&mut file, &v1::header(session, now())))
            .map_err(|source| StoreError::Create(journal.failed(source)))?;
        Ok(journal)
    }

    /// What the first line says the session is stored with.
    pub(crate) fn stored(&self) -> Result<Stored, StoreError> {
        let mut header: Vec<u8> = Vec::new();
        File::open(&self.path)
            .and_then(|file| BufReader::new(file).read_until(b'\n', &mut header))
            .map_err(|source| StoreError::Context(self.failed(source)))?;
        self.check(&header)?;
        v1::session(&header).ok_or_else(|| self.broken(1))
    }

    /// The kind and body of each entry from the last compaction to the head, oldest first.
    pub(crate) fn context(&self) -> Result<Vec<(String, String)>, StoreError> {
        let bytes: Vec<u8> = self.read()?;
        let tree = self.tree(&bytes)?;
        let head: Option<i64> = tree.head;
        let mut context: Vec<(String, String)> = Vec::new();
        for (_, entry) in tree.path(head) {
            context.push((entry.kind.to_owned(), entry.body.get().to_owned()));
            if entry.kind == "compaction" {
                break;
            }
        }
        context.reverse();
        Ok(context)
    }

    /// Each entry from the first to `to`, or to the head, oldest first. Nothing when the file has
    /// no entry `to`.
    pub(crate) fn history(&self, to: Option<i64>) -> Result<Vec<Row>, StoreError> {
        let bytes: Vec<u8> = self.read()?;
        let tree = self.tree(&bytes)?;
        let last: Option<i64> = to.or(tree.head);
        let mut history: Vec<Row> = tree
            .path(last)
            .map(|(id, entry)| {
                let (kind, body) = (entry.kind.to_owned(), entry.body.get().to_owned());
                (id, entry.created_at, kind, body)
            })
            .collect();
        history.reverse();
        Ok(history)
    }

    /// Writes the lines that have their end.
    pub(crate) fn export(&self, out: &mut impl Write) -> Result<(), StoreError> {
        let bytes: Vec<u8> = self.read()?;
        out.write_all(bytes.get(..whole(&bytes)).unwrap_or_default())
            .map_err(StoreError::Write)
    }

    /// Adds an entry after the head, and returns its number.
    pub(crate) fn append(&self, kind: &str, body: &RawValue) -> Result<i64, StoreError> {
        self.extend(|tree| {
            let id: i64 = tree
                .entries
                .keys()
                .next_back()
                .map_or(1, |last| last.saturating_add(1));
            let entry = v1::Entry {
                parent: tree.head,
                created_at: now(),
                kind,
                body,
            };
            (Some(v1::entry(id, &entry)), id)
        })
    }

    /// Moves the head to `entry`. False when the file has no such entry.
    pub(crate) fn branch(&self, entry: i64) -> Result<bool, StoreError> {
        self.extend(|tree| {
            let known = tree.entries.contains_key(&entry);
            (known.then(|| v1::head(entry)), known)
        })
    }

    /// Adds the line that `next` makes of what the file says, if it makes one.
    fn extend<T>(
        &self,
        next: impl FnOnce(&Tree<'_>) -> (Option<String>, T),
    ) -> Result<T, StoreError> {
        let failed = |source| StoreError::Append(self.failed(source));
        let mut file = File::options()
            .read(true)
            .append(true)
            .open(&self.path)
            .map_err(failed)?;
        let mut bytes: Vec<u8> = Vec::new();
        file.read_to_end(&mut bytes).map_err(failed)?;
        let (line, value) = next(&self.tree(&bytes)?);
        let Some(line) = line else {
            return Ok(value);
        };
        // A last line without its end is a write that was cut.
        let whole: usize = whole(&bytes);
        if whole != bytes.len() {
            u64::try_from(whole)
                .map_err(io::Error::other)
                .and_then(|length| file.set_len(length))
                .map_err(failed)?;
        }
        write(&mut file, &line).map_err(failed)?;
        Ok(value)
    }

    fn read(&self) -> Result<Vec<u8>, StoreError> {
        fs::read(&self.path).map_err(|source| StoreError::Context(self.failed(source)))
    }

    /// Reads the lines that have their end. What follows them is a write that was cut.
    fn tree<'a>(&self, bytes: &'a [u8]) -> Result<Tree<'a>, StoreError> {
        let mut lines = bytes
            .split_inclusive(|byte| *byte == b'\n')
            .take_while(|line| line.ends_with(b"\n"))
            .zip(1_usize..);
        let (header, _) = lines.next().ok_or_else(|| self.broken(1))?;
        self.check(header)?;
        let mut entries: BTreeMap<i64, v1::Entry<'a>> = BTreeMap::new();
        let mut head: Option<i64> = None;
        for (line, number) in lines {
            match v1::line(line).ok_or_else(|| self.broken(number))? {
                v1::Line::Entry(id, entry) => {
                    // A parent comes before its child, so that no path goes round.
                    let known = entry
                        .parent
                        .is_none_or(|parent| entries.contains_key(&parent));
                    if !known || entries.insert(id, entry).is_some() {
                        return Err(self.broken(number));
                    }
                    head = Some(id);
                }
                v1::Line::Head(id) => {
                    if !entries.contains_key(&id) {
                        return Err(self.broken(number));
                    }
                    head = Some(id);
                }
            }
        }
        Ok(Tree { entries, head })
    }

    /// Refuses a first line of another version.
    fn check(&self, header: &[u8]) -> Result<(), StoreError> {
        let found = version(header).ok_or_else(|| self.broken(1))?;
        if found != v1::VERSION {
            return Err(StoreError::Version {
                path: self.path.clone(),
                found,
                reads: v1::VERSION,
            });
        }
        Ok(())
    }

    fn broken(&self, line: usize) -> StoreError {
        let path = self.path.clone();
        StoreError::Context(FileError::Broken { path, line }.into())
    }

    fn failed(&self, source: io::Error) -> Box<dyn Error + Send + Sync> {
        Box::new(FileError::Io {
            path: self.path.clone(),
            source,
        })
    }
}

/// The version a first line gives. It is read before the rest, which another version may write
/// in another way.
fn version(header: &[u8]) -> Option<i64> {
    let fields: BTreeMap<&str, &RawValue> = serde_json::from_slice(header).ok()?;
    serde_json::from_str(fields.get("version")?.get()).ok()
}

/// How many bytes are lines that have their end.
fn whole(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |end| end.saturating_add(1))
}

/// Writes a line in one piece and waits until it is on the disk.
fn write(file: &mut File, line: &str) -> io::Result<()> {
    file.write_all(line.as_bytes())?;
    file.sync_data()
}

/// Seconds since 1970.
pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}
