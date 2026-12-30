// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The snapshots of the files of a session, in a bare repository of its own: its working directory
//! is that of the user's repository, and its alternate the objects of that one. Nothing in the
//! user's repository changes, but for the time of an object file that a snapshot has too, which
//! libgit2 renews as git does. The base is the tree of the files as the last prompt started, and a
//! review is the diff from it to the tree of the files as they are.

use std::{
    ffi::OsStr,
    fs, io,
    os::unix::ffi::OsStrExt as _,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use git2::{
    Delta, DiffDelta, DiffFile, DiffFindOptions, DiffLine, DiffOptions, FileMode, Index, Oid,
    Patch, Repository, RepositoryInitOptions,
};
use tracing::warn;

use super::Workspace;

#[cfg(test)]
mod tests;

/// The reference of the base, which is a file: nothing packs the references there.
const BASE: &str = "refs/fi/base";
/// A file above this size is not added to a tree.
const LARGEST: u64 = 5_000_000;
/// The most lines a review shows.
const MOST_LINES: usize = 20_000;

/// What changed in the files since the last prompt started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Review {
    /// The directory of the session is in no repository that has files.
    NoRepository,
    /// No snapshot was taken as a prompt started.
    NoBase,
    /// The files that changed.
    Changes(Vec<Changed>),
}

/// A file that changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changed {
    /// Its path from the root of the repository.
    pub path: String,
    /// The path it had, when it was renamed.
    pub from: Option<String>,
    /// What happened to it.
    pub kind: Kind,
    /// Its changes. None once the review has too many lines.
    pub hunks: Option<Vec<Hunk>>,
}

/// What happened to a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// It is new.
    Added,
    /// It is gone.
    Deleted,
    /// Its text or its mode changed.
    Modified,
    /// It has another path.
    Renamed,
    /// It is not text.
    Binary,
}

/// Changed lines that are close, and those around them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    /// Its lines.
    pub lines: Vec<Line>,
}

/// A line of a [`Hunk`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// Whether it changed.
    pub sign: Sign,
    /// Its number in the new file, or in the old one for a removed line.
    pub number: u32,
    /// Its text, without the line end.
    pub text: String,
}

/// Whether a line changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sign {
    /// Only the new file has it.
    Added,
    /// Only the old file has it.
    Removed,
    /// Both have it.
    Same,
}

/// Why there is no review.
#[derive(Debug, thiserror::Error)]
pub enum ReviewError {
    /// An answer of git took too long, this one or an earlier one.
    #[error("the git repository is too slow")]
    Slow,
    /// Git failed.
    #[error(transparent)]
    Git(#[from] git2::Error),
    /// A file of the snapshot repository cannot be written.
    #[error("cannot write {}", path.display())]
    Write {
        /// The file.
        path: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
    /// The objects of the repository cannot be named.
    #[error("the path of the repository is not UTF-8: {}", .0.display())]
    NotText(PathBuf),
}

impl Workspace {
    /// Takes the base of the next review, in the repository `own`. One that cannot be taken costs
    /// only that review.
    pub(crate) async fn keep(&self, own: &Path) {
        // Before anything that can fail, so that no review starts at an earlier prompt.
        drop(fs::remove_file(own.join(BASE)));
        let own = own.to_owned();
        let slow = Arc::clone(&self.slow);
        let taken = self
            .answer(move |theirs| Some(base(theirs, &own, &slow)))
            .await;
        if let Some(Err(error)) = taken {
            // Without the error itself, which can name a file.
            let code = match error {
                ReviewError::Git(ref error) => Some((error.class(), error.code())),
                ReviewError::Slow | ReviewError::Write { .. } | ReviewError::NotText(_) => None,
            };
            warn!(?code, "no base for a review");
        }
    }

    /// What changed since the base that is in the repository `own`.
    pub(crate) async fn review(&self, own: &Path) -> Result<Review, ReviewError> {
        let own = own.to_owned();
        let slow = Arc::clone(&self.slow);
        let found = self
            .answer(move |theirs| Some(changes(theirs, &own, &slow)))
            .await;
        match found {
            Some(review) => review,
            None if self.slow.load(Ordering::Relaxed) => Err(ReviewError::Slow),
            None => Ok(Review::NoRepository),
        }
    }
}

/// Keeps the tree of the files of `theirs` as the base in `own`.
fn base(theirs: &Repository, own: &Path, slow: &AtomicBool) -> Result<(), ReviewError> {
    let Some(workdir) = theirs.workdir() else {
        return Ok(());
    };
    let ours = open(theirs, workdir, own)?;
    let tree = tree(&ours, slow)?;
    // Once fi stopped waiting, the files may have changed since the prompt started.
    if !slow.load(Ordering::Relaxed) {
        ours.reference(BASE, tree, true, "base")?;
    }
    Ok(())
}

/// What changed in the files of `theirs` since the base in `own`.
fn changes(theirs: &Repository, own: &Path, slow: &AtomicBool) -> Result<Review, ReviewError> {
    let Some(workdir) = theirs.workdir() else {
        return Ok(Review::NoRepository);
    };
    // Before anything is written: a session with no base gets no repository.
    if !own.join(BASE).exists() {
        return Ok(Review::NoBase);
    }
    let ours = open(theirs, workdir, own)?;
    let base = ours.find_reference(BASE)?.peel_to_tree()?;
    let now = ours.find_tree(tree(&ours, slow)?)?;
    // With options, so that those of the user's configuration do not count.
    let mut diff =
        ours.diff_tree_to_tree(Some(&base), Some(&now), Some(&mut DiffOptions::new()))?;
    diff.find_similar(Some(DiffFindOptions::new().renames(true)))?;
    let mut room = MOST_LINES;
    let mut files = Vec::new();
    for index in 0..diff.deltas().len() {
        // Loading it tells whether the file is binary.
        let patch = Patch::from_diff(&diff, index)?;
        let Some(delta) = diff.get_delta(index) else {
            continue;
        };
        let lines = match patch {
            Some(ref patch) => {
                let (same, added, removed) = patch.line_stats()?;
                same.saturating_add(added).saturating_add(removed)
            }
            None => 0,
        };
        let hunks = if let Some(left) = room.checked_sub(lines) {
            room = left;
            Some(patch.as_ref().map(hunks).transpose()?.unwrap_or_default())
        } else {
            room = 0;
            None
        };
        files.push(Changed {
            path: path(&delta.new_file()),
            from: (delta.status() == Delta::Renamed).then(|| path(&delta.old_file())),
            kind: kind(&delta),
            hunks,
        });
    }
    Ok(Review::Changes(files))
}

/// The snapshot repository `own` of `theirs`, whose files are in `workdir`. It is created if it is
/// not there.
fn open(theirs: &Repository, workdir: &Path, own: &Path) -> Result<Repository, ReviewError> {
    let mut options = RepositoryInitOptions::new();
    options.bare(true).mkpath(true).external_template(false);
    let ours = Repository::init_opts(own, &options)?;
    // One process runs a session, and one call of it at a time writes here: a lock is that of an fi
    // that ended as it wrote.
    for lock in ["index.lock", "refs/fi/base.lock"] {
        drop(fs::remove_file(own.join(lock)));
    }
    let write = |path: PathBuf| move |source| ReviewError::Write { path, source };
    let index = own.join("index");
    if !index.exists() {
        // Renamed once whole, so that no half of it stays. Without a copy, as when nothing was
        // ever added to the user's, every file is read.
        let part = own.join("index.part");
        if fs::copy(theirs.path().join("index"), &part).is_ok() {
            fs::rename(part, &index).map_err(write(index))?;
        }
    }
    let exclude = own.join("info/exclude");
    let rules = fs::read(theirs.commondir().join("info/exclude")).unwrap_or_default();
    fs::write(&exclude, rules).map_err(write(exclude))?;
    let objects = theirs.commondir().join("objects");
    let Some(objects) = objects.to_str() else {
        return Err(ReviewError::NotText(objects));
    };
    ours.set_workdir(workdir, false)?;
    ours.odb()?.add_disk_alternate(objects)?;
    Ok(ours)
}

/// The tree of the files as they are, written to `ours`, whose index keeps it for the next time.
fn tree(ours: &Repository, slow: &AtomicBool) -> Result<Oid, ReviewError> {
    let mut options = DiffOptions::new();
    options
        .include_untracked(true)
        .recurse_untracked_dirs(true)
        .update_index(true);
    let changed = ours.diff_index_to_workdir(None, Some(&mut options))?;
    let mut index = ours.index()?;
    // The diff wrote what it read again to the disk only.
    index.read(true)?;
    for delta in changed.deltas() {
        // Nobody waits for the answer any more.
        if slow.load(Ordering::Relaxed) {
            return Err(ReviewError::Slow);
        }
        add(&mut index, &delta, ours)?;
    }
    index.write()?;
    Ok(index.write_tree()?)
}

/// Gives `index` the file of `delta` as it is, as `git add -A` does, but for what is left out.
fn add(index: &mut Index, delta: &DiffDelta<'_>, ours: &Repository) -> Result<(), git2::Error> {
    let (Some(workdir), Some(path)) = (ours.workdir(), delta.new_file().path_bytes()) else {
        return Ok(());
    };
    let path = Path::new(OsStr::from_bytes(path));
    let file = workdir.join(path);
    // The repository of the snapshots may be among the files, and would grow with each one.
    if file.starts_with(ours.path()) {
        return Ok(());
    }
    match fs::symlink_metadata(file) {
        // What cannot be looked at stays as it was.
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {}
        Err(_) => index.remove_path(path)?,
        // Something may be there under that name, as through a link to a directory.
        Ok(_) if delta.status() == Delta::Deleted => index.remove_path(path)?,
        Ok(found) if found.is_dir() => {
            // A submodule with another commit. Any other directory is a repository of its own.
            if delta.old_file().mode() == FileMode::Commit {
                index.add_path(path)?;
            }
        }
        Ok(found) => {
            // Reading anything else, as a pipe, may never end.
            let added = (found.is_file() || found.is_symlink())
                && found.len() <= LARGEST
                && index.add_path(path).is_ok();
            // One that is left out stays as the index has it, unless that is a conflict, which no
            // tree can hold.
            if !added && delta.status() == Delta::Conflicted {
                index.remove_path(path)?;
            }
        }
    }
    Ok(())
}

/// What happened to the file of `delta`.
fn kind(delta: &DiffDelta<'_>) -> Kind {
    if delta.flags().is_binary() {
        Kind::Binary
    } else if delta.status() == Delta::Added {
        Kind::Added
    } else if delta.status() == Delta::Deleted {
        Kind::Deleted
    } else if delta.status() == Delta::Renamed {
        Kind::Renamed
    } else {
        Kind::Modified
    }
}

fn path(file: &DiffFile<'_>) -> String {
    String::from_utf8_lossy(file.path_bytes().unwrap_or_default()).into_owned()
}

fn hunks(patch: &Patch<'_>) -> Result<Vec<Hunk>, git2::Error> {
    (0..patch.num_hunks())
        .map(|hunk| {
            let mut lines = Vec::new();
            for line in 0..patch.num_lines_in_hunk(hunk)? {
                lines.extend(shown(&patch.line_in_hunk(hunk, line)?));
            }
            Ok(Hunk { lines })
        })
        .collect()
}

/// A line of a file. Nothing for what git says of one, as that it has no line end.
fn shown(line: &DiffLine<'_>) -> Option<Line> {
    let (sign, number) = match line.origin() {
        '+' => (Sign::Added, line.new_lineno()),
        '-' => (Sign::Removed, line.old_lineno()),
        ' ' => (Sign::Same, line.new_lineno()),
        _ => return None,
    };
    let text = String::from_utf8_lossy(line.content());
    Some(Line {
        sign,
        number: number?,
        text: text.strip_suffix('\n').unwrap_or(&text).to_owned(),
    })
}
