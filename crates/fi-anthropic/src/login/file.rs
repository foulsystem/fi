// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `auth.json`: the credential of each provider by its name. fi reads and writes only its own, and
//! leaves the others as they are.

use std::{
    collections::BTreeMap,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Write as _},
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::value::{RawValue, to_raw_value};

use super::LoginError;

const FILE: &str = "auth.json";
/// What becomes `auth.json` once it is complete.
const TEMPORARY: &str = "auth.json.tmp";
/// Held by the one process that writes.
const LOCK: &str = "auth.lock";
/// The name of fi's entry.
const PROVIDER: &str = "anthropic";
/// Only the owner reads a file that holds tokens.
const PRIVATE: u32 = 0o600;

/// The entries as they are written, each one untouched.
type Entries = BTreeMap<String, Box<RawValue>>;

/// What the token endpoint gave. No `Debug`, so that no token is shown.
#[derive(Serialize, Deserialize)]
pub(super) struct Tokens {
    pub(super) refresh: String,
    pub(super) access: String,
    /// When the access token is to be replaced, in milliseconds since 1970.
    pub(super) expires: u64,
}

/// fi's entry.
#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Stored<T> {
    Oauth(T),
}

/// The stored tokens, if there are any.
pub(super) fn tokens(directory: &Path) -> Result<Option<Tokens>, LoginError> {
    let path = directory.join(FILE);
    let Some(entry) = read(&path)?.remove(PROVIDER) else {
        return Ok(None);
    };
    // Not the error of the parser: it may repeat a value.
    match serde_json::from_str(entry.get()) {
        Ok(Stored::<Tokens>::Oauth(tokens)) => Ok(Some(tokens)),
        Err(_) => Err(LoginError::Entry { path }),
    }
}

/// Whether there is an entry, whatever it holds.
pub(super) fn has_entry(directory: &Path) -> Result<bool, LoginError> {
    Ok(read(&directory.join(FILE))?.contains_key(PROVIDER))
}

/// A missing file holds nothing.
fn read(path: &Path) -> Result<Entries, LoginError> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(Entries::new()),
        Err(source) => {
            return Err(LoginError::Read {
                path: path.to_owned(),
                source,
            });
        }
    };
    serde_json::from_str(&text).map_err(|source| LoginError::Parse {
        path: path.to_owned(),
        line: source.line(),
        column: source.column(),
    })
}

/// `auth.json` while nobody else may write it.
pub(super) struct Locked {
    directory: PathBuf,
    /// Released when the file is closed.
    _lock: File,
}

impl Locked {
    /// Waits for the lock, so call it where blocking is allowed. Creates the directory.
    pub(super) fn new(directory: &Path) -> Result<Self, LoginError> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)
            .map_err(|source| LoginError::Directory {
                path: directory.to_owned(),
                source,
            })?;
        let path = directory.join(LOCK);
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(PRIVATE)
            .open(&path)
            .and_then(|file| file.lock().map(|()| file))
            .map_err(|source| LoginError::Lock { path, source })?;
        Ok(Self {
            directory: directory.to_owned(),
            _lock: lock,
        })
    }

    pub(super) fn tokens(&self) -> Result<Option<Tokens>, LoginError> {
        tokens(&self.directory)
    }

    pub(super) fn put(&self, tokens: &Tokens) -> Result<(), LoginError> {
        let path = self.directory.join(FILE);
        let mut entries = read(&path)?;
        let entry = to_raw_value(&Stored::Oauth(tokens)).map_err(LoginError::Encode)?;
        entries.insert(PROVIDER.to_owned(), entry);
        self.write(&entries)
    }

    /// Returns whether there was an entry.
    pub(super) fn remove(&self) -> Result<bool, LoginError> {
        let mut entries = read(&self.directory.join(FILE))?;
        if entries.remove(PROVIDER).is_none() {
            return Ok(false);
        }
        self.write(&entries)?;
        Ok(true)
    }

    /// Replaces the file, so that a reader sees the old one or the new one.
    fn write(&self, entries: &Entries) -> Result<(), LoginError> {
        let json = serde_json::to_vec_pretty(entries).map_err(LoginError::Encode)?;
        let temporary = self.directory.join(TEMPORARY);
        // One that an interrupted write left may have another mode.
        if let Err(source) = fs::remove_file(&temporary)
            && source.kind() != io::ErrorKind::NotFound
        {
            return Err(LoginError::Write {
                path: temporary,
                source,
            });
        }
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(PRIVATE)
            .open(&temporary)
            // On the disk before the rename: a refresh token works once, so a lost one is a lost login.
            .and_then(|mut file| file.write_all(&json).and_then(|()| file.sync_all()))
            .and_then(|()| fs::rename(&temporary, self.directory.join(FILE)))
            .map_err(|source| LoginError::Write {
                path: temporary,
                source,
            })
    }
}
