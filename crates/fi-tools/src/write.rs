// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `write`, and how a file is replaced.

use std::{
    fs::{self, Permissions},
    io::{self, Write as _},
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
};

use crate::changed::{Changed, counted};

/// The number of links followed to a file, as the system does.
const MOST_LINKS: u8 = 40;

/// Why a file was not written.
#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    /// The system refused.
    #[error("cannot write {}", path.display())]
    Io {
        /// The file.
        path: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
    /// The path names a directory, a FIFO or a device.
    #[error("{} is not a regular file", path.display())]
    NotFile {
        /// The path.
        path: PathBuf,
    },
    /// The links never reach a file.
    #[error("{} has too many links", path.display())]
    Links {
        /// The path.
        path: PathBuf,
    },
}

/// Gives the file at `path` the content `content`, and creates its directories. Says how many
/// lines it wrote, and counts those that differ from what it replaced.
///
/// # Errors
///
/// When the file cannot be replaced. It is then as it was.
pub fn write(path: &Path, content: &str) -> Result<Changed, WriteError> {
    let before = before(path);
    replace(path, content.as_bytes())?;
    Ok(Changed {
        said: format!("wrote {} lines", content.split_inclusive('\n').count()),
        lines: before.map(|before| counted(&before, content.as_bytes())),
    })
}

/// What the file at `path` holds, nothing of it when there is none. `None` when it cannot be
/// read.
fn before(path: &Path) -> Option<Vec<u8>> {
    match fs::metadata(path) {
        // Looked at before it is opened: opening a FIFO waits for someone to write to it.
        Ok(metadata) if metadata.is_file() => fs::read(path).ok(),
        Ok(_) => None,
        // There is none, or the write fails too.
        Err(_) => Some(Vec::new()),
    }
}

/// Writes `content` beside the file and renames it over, so that the file is never half written.
/// An existing file keeps its mode, and a link stays one.
pub(crate) fn replace(path: &Path, content: &[u8]) -> Result<(), WriteError> {
    let target = followed(path)?;
    let failed = |source| WriteError::Io {
        path: target.clone(),
        source,
    };
    let kept: Option<Permissions> = match fs::metadata(&target) {
        Ok(metadata) if metadata.is_file() => Some(metadata.permissions()),
        Ok(_) => return Err(WriteError::NotFile { path: target }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(failed(error)),
    };
    let Some(directory) = target.parent() else {
        return Err(WriteError::NotFile { path: target });
    };
    fs::create_dir_all(directory).map_err(failed)?;
    // The mode of any new file, not the private one of a temporary file.
    let mut temporary = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o666))
        .tempfile_in(directory)
        .map_err(failed)?;
    // Before the content, which the mode may keep private.
    if let Some(kept) = kept {
        temporary.as_file().set_permissions(kept).map_err(failed)?;
    }
    temporary.write_all(content).map_err(failed)?;
    temporary
        .persist(&target)
        .map_err(|error| failed(error.error))?;
    Ok(())
}

/// The file `path` names through its links, whether it exists or not.
fn followed(path: &Path) -> Result<PathBuf, WriteError> {
    let mut target = path.to_owned();
    for _ in 0..MOST_LINKS {
        // An error is no link: what is wrong with the path shows when the file is written.
        let Ok(link) = fs::read_link(&target) else {
            return Ok(target);
        };
        if let Some(directory) = target.parent() {
            target = directory.join(link);
        }
    }
    Err(WriteError::Links {
        path: path.to_owned(),
    })
}
