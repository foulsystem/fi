// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the git repository of a session says: its project and what is checked out. It is read with
//! libgit2, which starts no program and changes nothing in the repository. One answer may take
//! [`PATIENCE`]: after one that takes longer, the repository is not read again.

use std::{
    cmp::Reverse,
    collections::BTreeMap,
    ffi::OsStr,
    fmt, fs,
    os::unix::ffi::OsStrExt as _,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use fi_store::{Commit, Places};
use git2::{
    IndexEntryExtendedFlag, Repository, Status, StatusEntry, StatusOptions, SubmoduleIgnore,
    SubmoduleStatus,
};
use tokio::{sync::oneshot, time};
use tracing::{debug, warn};

mod snapshot;

pub use snapshot::{Changed, Hunk, Kind, Line, Review, ReviewError, Sign};

#[cfg(test)]
pub(crate) mod tests;

/// How long one answer may take.
const PATIENCE: Duration = Duration::from_secs(2);

/// The mode of a submodule in the index.
const SUBMODULE: u32 = 0o160_000;

/// What git says of a submodule that has a change, untracked files aside.
const CHANGED_SUBMODULE: SubmoduleStatus = SubmoduleStatus::INDEX_ADDED
    .union(SubmoduleStatus::INDEX_DELETED)
    .union(SubmoduleStatus::INDEX_MODIFIED)
    .union(SubmoduleStatus::WD_ADDED)
    .union(SubmoduleStatus::WD_DELETED)
    .union(SubmoduleStatus::WD_MODIFIED)
    .union(SubmoduleStatus::WD_INDEX_MODIFIED)
    .union(SubmoduleStatus::WD_WD_MODIFIED);

/// How many languages a project is tagged with.
const LANGUAGES: usize = 3;

/// The directory a session works in and the variables its commands get.
#[derive(Clone)]
pub struct Workspace {
    directory: PathBuf,
    env: Vec<(String, String)>,
    /// An answer took too long. Clones share it.
    slow: Arc<AtomicBool>,
}

// Without the variables, which may hold secrets.
impl fmt::Debug for Workspace {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Workspace")
            .field("directory", &self.directory)
            .finish_non_exhaustive()
    }
}

impl Workspace {
    /// `directory`, an absolute path, where commands get the variables of `env` and no other.
    #[must_use]
    pub fn new(directory: &Path, env: impl IntoIterator<Item = (String, String)>) -> Self {
        Self {
            directory: directory.to_owned(),
            env: env.into_iter().collect(),
            slow: Arc::default(),
        }
    }

    /// The directory.
    #[must_use]
    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    pub(crate) fn env(&self) -> impl Iterator<Item = (String, String)> {
        self.env.iter().cloned()
    }

    /// What tells which project the directory is of. Nothing outside a repository.
    pub async fn places(&self) -> Places {
        let places = self.answer(|repository| {
            let common = fs::canonicalize(repository.commondir()).ok()?;
            let origin = repository.find_remote("origin").ok();
            Some(Places {
                directory: main_directory(&common),
                remote: origin.and_then(|origin| remote(origin.url().ok()?)),
            })
        });
        places.await.unwrap_or_default()
    }

    /// The languages of most of the tracked files of the repository, at most [`LANGUAGES`].
    pub(crate) async fn languages(&self) -> Vec<&'static str> {
        let languages = self.answer(|repository| {
            let index = repository.index().ok()?;
            Some(languages(index.iter().map(|entry| entry.path)))
        });
        languages.await.unwrap_or_default()
    }

    /// What is checked out. Nothing outside a repository, or before its first commit.
    pub(crate) async fn commit(&self) -> Option<Commit> {
        self.answer(|repository| checked_out(repository).ok().flatten())
            .await
    }

    /// What `ask` finds in the repository of the directory, unless it takes too long, or an answer
    /// did before.
    async fn answer<T: Send + 'static>(
        &self,
        ask: impl FnOnce(&Repository) -> Option<T> + Send + 'static,
    ) -> Option<T> {
        if self.slow.load(Ordering::Relaxed) {
            return None;
        }
        let (sender, answer) = oneshot::channel();
        let directory = self.directory.clone();
        // Nothing can stop it. It has its own thread because fi would wait for one of tokio's
        // before it ends.
        let asked = thread::Builder::new()
            .name("git".to_owned())
            .spawn(move || {
                let found = match Repository::discover(directory) {
                    Ok(repository) => ask(&repository),
                    Err(error) => {
                        debug!(class = ?error.class(), code = ?error.code(), "no repository");
                        None
                    }
                };
                // Nobody waits any more for an answer that comes too late.
                drop(sender.send(found));
            });
        asked.ok()?;
        if let Ok(answered) = time::timeout(PATIENCE, answer).await {
            answered.ok().flatten()
        } else {
            self.slow.store(true, Ordering::Relaxed);
            warn!("the git repository is slow: it is not read again in this session");
            None
        }
    }
}

/// The main directory of the repository whose common git directory is `common`: that which holds
/// it, when it is named `.git`, else itself, as that of a submodule or of a bare repository. Every
/// worktree has the same.
fn main_directory(common: &Path) -> Option<String> {
    let main = match common.parent() {
        Some(parent) if common.file_name() == Some(OsStr::new(".git")) => parent,
        _ => common,
    };
    main.to_str().map(str::to_owned)
}

/// What `repository` has checked out. Nothing for a bare one.
fn checked_out(repository: &Repository) -> Result<Option<Commit>, git2::Error> {
    if repository.is_bare() {
        return Ok(None);
    }
    let commit = repository.head()?.peel_to_commit()?;
    let head = repository.find_reference("HEAD")?;
    let branch = head
        .symbolic_target()?
        .and_then(|name| name.strip_prefix("refs/heads/"));
    Ok(Some(Commit {
        hash: commit.id().to_string(),
        subject: String::from_utf8_lossy(commit.summary_bytes().unwrap_or_default()).into_owned(),
        branch: branch.map(str::to_owned),
        dirty: dirty(repository)?,
    }))
}

/// Whether a tracked file of `repository` or of one of its submodules has a change.
fn dirty(repository: &Repository) -> Result<bool, git2::Error> {
    let index = repository.index()?;
    // libgit2 says that the files a sparse checkout leaves out are deleted.
    let left_out = |entry: &StatusEntry<'_>| {
        entry.status() == Status::WT_DELETED
            && index
                .get_path(Path::new(OsStr::from_bytes(entry.path_bytes())), 0)
                .is_some_and(|entry| {
                    IndexEntryExtendedFlag::from_bits_retain(entry.flags_extended)
                        .is_skip_worktree()
                })
    };
    let mut options = StatusOptions::new();
    // It would count the untracked files of a submodule.
    options
        .include_untracked(false)
        .include_ignored(false)
        .exclude_submodules(true);
    let files = repository.statuses(Some(&mut options))?;
    if files.iter().any(|entry| !left_out(&entry)) {
        return Ok(true);
    }
    Ok(index
        .iter()
        .filter(|entry| entry.mode == SUBMODULE)
        .filter_map(|entry| String::from_utf8(entry.path).ok())
        .filter_map(|path| {
            repository
                .submodule_status(&path, SubmoduleIgnore::Untracked)
                .ok()
        })
        .any(|status| status.intersects(CHANGED_SUBMODULE)))
}

/// The remote that `written` names, as [`Workspace::places`] gives it: a URL that git reads, or
/// `host/owner/repo`. Nothing for a local path.
#[must_use]
pub fn remote_of(written: &str) -> Option<String> {
    if written.contains(':') {
        remote(written)
    } else if written.starts_with(['/', '.']) {
        None
    } else {
        remote(&format!("https://{written}"))
    }
}

/// A remote as `host/owner/repo`, or nothing for a local path. It never holds a user or a
/// password.
fn remote(url: &str) -> Option<String> {
    let (host, path) = if let Some((scheme, rest)) = url.split_once("://") {
        let known = |byte: u8| byte.is_ascii_alphanumeric() || b"+-.:".contains(&byte);
        if scheme == "file" || !scheme.bytes().all(known) {
            return None;
        }
        // A query or a fragment can hold a token.
        let (authority, path) = rest.split(['?', '#']).next()?.split_once('/')?;
        (without_port(after_user(authority))?, path)
    } else {
        // As git reads it: `host:path`, unless a slash comes first, which makes it a local path.
        // Two colons call a helper, whose argument can be anything.
        let (authority, path) = url.split_once(':')?;
        if authority.contains('/') || path.starts_with(':') {
            return None;
        }
        (after_user(authority), path)
    };
    let path = path.trim_matches('/');
    let path = path
        .strip_suffix(".git")
        .unwrap_or(path)
        .trim_end_matches('/');
    // An `@` in the path may end a password that has a slash or a colon.
    (!host.is_empty() && !path.is_empty() && !path.contains('@'))
        .then(|| format!("{}/{path}", host.to_ascii_lowercase()))
}

/// The host of an authority of a URL, with its port.
fn after_user(authority: &str) -> &str {
    authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host)
}

/// `host` without its port. Nothing when what follows its last colon is not one.
fn without_port(host: &str) -> Option<&str> {
    match host.rsplit_once(':') {
        // The colons of an address in brackets are not that of a port.
        Some((name, port)) if !port.ends_with(']') => port
            .bytes()
            .all(|byte| byte.is_ascii_digit())
            .then_some(name),
        _ => Some(host),
    }
}

/// The languages of most of `files`, the most used first.
fn languages(files: impl IntoIterator<Item: AsRef<[u8]>>) -> Vec<&'static str> {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    let known = files.into_iter().filter_map(|file| {
        Path::new(OsStr::from_bytes(file.as_ref()))
            .extension()
            .and_then(OsStr::to_str)
            .and_then(language)
    });
    for language in known {
        let count = counts.entry(language).or_default();
        *count = count.saturating_add(1);
    }
    let mut counted: Vec<(&str, usize)> = counts.into_iter().collect();
    // The sort is stable: as many files leave them in the order of their names.
    counted.sort_by_key(|&(_, count)| Reverse(count));
    counted
        .into_iter()
        .take(LANGUAGES)
        .map(|(language, _)| language)
        .collect()
}

/// The language of a file with this extension, among those a project is tagged with.
fn language(extension: &str) -> Option<&'static str> {
    Some(match extension {
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hh" | "hpp" => "cpp",
        "cs" => "csharp",
        "go" => "go",
        "java" => "java",
        "cjs" | "js" | "jsx" | "mjs" => "javascript",
        "kt" | "kts" => "kotlin",
        "lua" => "lua",
        "nu" => "nushell",
        "php" => "php",
        "py" => "python",
        "rb" => "ruby",
        "rs" => "rust",
        "bash" | "sh" => "shell",
        "swift" => "swift",
        "ts" | "tsx" => "typescript",
        "zig" => "zig",
        _ => return None,
    })
}
