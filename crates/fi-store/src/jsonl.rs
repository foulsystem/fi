//! A session as a file of JSON lines in its directory, only appended to. Nothing about it is kept
//! in memory: each read and each append starts from the file.

mod v1;

use std::{
    collections::BTreeMap,
    error::Error,
    fs::{self, File},
    io::{self, Read as _, Write as _},
    os::unix::fs::OpenOptionsExt as _,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::value::RawValue;

use crate::{NewSession, StoreError};

/// The name of the file, in the directory of the session.
const FILE: &str = "session.jsonl";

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

impl Journal {
    /// Creates the file of a session in its `directory`.
    pub(crate) fn create(directory: &Path, session: &NewSession<'_>) -> Result<Self, StoreError> {
        let journal = Self {
            path: directory.join(FILE),
        };
        File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&journal.path)
            .and_then(|mut file| write(&mut file, &v1::header(session, now())))
            .map_err(|source| StoreError::Create(journal.failed(source)))?;
        Ok(journal)
    }

    /// The kind and body of each entry from the last compaction to the head, oldest first.
    pub(crate) fn context(&self) -> Result<Vec<(String, String)>, StoreError> {
        let bytes: Vec<u8> =
            fs::read(&self.path).map_err(|source| StoreError::Context(self.failed(source)))?;
        let mut tree = self.tree(&bytes)?;
        let mut context: Vec<(String, String)> = Vec::new();
        let mut next: Option<i64> = tree.head;
        while let Some(entry) = next.and_then(|id| tree.entries.remove(&id)) {
            next = entry.parent.filter(|_| entry.kind != "compaction");
            context.push((entry.kind.to_owned(), entry.body.get().to_owned()));
        }
        context.reverse();
        Ok(context)
    }

    /// Adds an entry after the head, and returns its number.
    pub(crate) fn append(&self, kind: &str, body: &RawValue) -> Result<i64, StoreError> {
        let failed = |source| StoreError::Append(self.failed(source));
        let mut file = File::options()
            .read(true)
            .append(true)
            .open(&self.path)
            .map_err(failed)?;
        let mut bytes: Vec<u8> = Vec::new();
        file.read_to_end(&mut bytes).map_err(failed)?;
        let tree = self.tree(&bytes)?;
        let id: i64 = tree
            .entries
            .keys()
            .next_back()
            .map_or(1, |last| last.saturating_add(1));
        let entry = v1::Entry {
            parent: tree.head,
            kind,
            body,
        };
        let line = v1::entry(id, now(), &entry);
        // A last line without its end is a write that was cut.
        let whole = bytes
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |end| end.saturating_add(1));
        if whole != bytes.len() {
            u64::try_from(whole)
                .map_err(io::Error::other)
                .and_then(|length| file.set_len(length))
                .map_err(failed)?;
        }
        write(&mut file, &line).map_err(failed)?;
        Ok(id)
    }

    /// Reads the lines that have their end. What follows them is a write that was cut.
    fn tree<'a>(&self, bytes: &'a [u8]) -> Result<Tree<'a>, StoreError> {
        let broken = |line| {
            let path = self.path.clone();
            StoreError::Context(FileError::Broken { path, line }.into())
        };
        let mut lines = bytes
            .split_inclusive(|byte| *byte == b'\n')
            .take_while(|line| line.ends_with(b"\n"))
            .zip(1_usize..);
        let found = lines
            .next()
            .and_then(|(header, _)| version(header))
            .ok_or_else(|| broken(1))?;
        if found != v1::VERSION {
            return Err(StoreError::Version {
                path: self.path.clone(),
                found,
                reads: v1::VERSION,
            });
        }
        let mut entries: BTreeMap<i64, v1::Entry<'a>> = BTreeMap::new();
        let mut head: Option<i64> = None;
        for (line, number) in lines {
            match v1::line(line).ok_or_else(|| broken(number))? {
                v1::Line::Entry(id, entry) => {
                    // A parent comes before its child, so that no path goes round.
                    let known = entry
                        .parent
                        .is_none_or(|parent| entries.contains_key(&parent));
                    if !known || entries.insert(id, entry).is_some() {
                        return Err(broken(number));
                    }
                    head = Some(id);
                }
                v1::Line::Head(id) => {
                    if !entries.contains_key(&id) {
                        return Err(broken(number));
                    }
                    head = Some(id);
                }
            }
        }
        Ok(Tree { entries, head })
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

/// Writes a line in one piece and waits until it is on the disk.
fn write(file: &mut File, line: &str) -> io::Result<()> {
    file.write_all(line.as_bytes())?;
    file.sync_data()
}

/// Seconds since 1970.
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}
