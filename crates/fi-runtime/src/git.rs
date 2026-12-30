// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What git says of the working directory of a session: its project and what is checked out. Each
//! answer is one or more runs of `git`, which may take [`PATIENCE`] together. After one that takes
//! longer, git is not asked again.

use std::{
    cmp::Reverse,
    collections::BTreeMap,
    ffi::OsStr,
    fmt,
    os::unix::ffi::OsStrExt as _,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use fi_store::{Commit, Places};
use tokio::{process::Command, time};
use tracing::warn;

#[cfg(test)]
pub(crate) mod tests;

/// How long git may take for one answer.
const PATIENCE: Duration = Duration::from_secs(2);

/// How many languages a project is tagged with.
const LANGUAGES: usize = 3;

/// The directory a session works in and the variables its commands get, with which git is run.
#[derive(Clone)]
pub struct Workspace {
    directory: PathBuf,
    env: Vec<(String, String)>,
    /// An answer of git took too long. Clones share it.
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
        let places = async {
            let common = self
                .line(&["rev-parse", "--path-format=absolute", "--git-common-dir"])
                .await?;
            let url = self.line(&["remote", "get-url", "origin"]).await;
            Some(Places {
                directory: Some(main_directory(&common)?),
                remote: url.as_deref().and_then(remote),
            })
        };
        self.answer(places).await.unwrap_or_default()
    }

    /// The languages of most of the tracked files of the repository, at most [`LANGUAGES`].
    pub(crate) async fn languages(&self) -> Vec<&'static str> {
        let files = async { self.run(&["ls-files", "-z", "--", ":/"]).await };
        self.answer(files)
            .await
            .map_or_else(Vec::new, |files| languages(&files))
    }

    /// What is checked out. Nothing outside a repository, or before its first commit.
    pub(crate) async fn commit(&self) -> Option<Commit> {
        let commit = async {
            let status = self
                .run(&[
                    "status",
                    "--porcelain=v2",
                    "--branch",
                    "--untracked-files=no",
                    "--ignore-submodules=untracked",
                ])
                .await?;
            let head = head(&status)?;
            let subject = self
                .run(&[
                    "log",
                    "-1",
                    "--no-show-signature",
                    "--format=%s",
                    &head.hash,
                ])
                .await?;
            Some(Commit {
                subject: String::from_utf8_lossy(&subject).trim_end().to_owned(),
                hash: head.hash,
                branch: head.branch,
                dirty: head.dirty,
            })
        };
        self.answer(commit).await
    }

    /// `answer`, unless it takes too long, or one did before.
    async fn answer<T>(&self, answer: impl Future<Output = Option<T>>) -> Option<T> {
        if self.slow.load(Ordering::Relaxed) {
            return None;
        }
        if let Ok(answered) = time::timeout(PATIENCE, answer).await {
            answered
        } else {
            self.slow.store(true, Ordering::Relaxed);
            warn!("git took too long: it is not asked again in this session");
            None
        }
    }

    /// What `git` prints with `arguments`, if it succeeds.
    async fn run(&self, arguments: &[&str]) -> Option<Vec<u8>> {
        // It writes nothing, and `core.fsmonitor` could start a program.
        let output = Command::new("git")
            .args(["--no-optional-locks", "-c", "core.fsmonitor=false"])
            .args(arguments)
            .env_clear()
            .envs(self.env())
            .current_dir(&self.directory)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output()
            .await
            .ok()?;
        output.status.success().then_some(output.stdout)
    }

    /// The same as text, without the end of its last line.
    async fn line(&self, arguments: &[&str]) -> Option<String> {
        let mut text = String::from_utf8(self.run(arguments).await?).ok()?;
        if text.ends_with('\n') {
            text.pop();
        }
        Some(text)
    }
}

/// The main directory of the repository whose common git directory is `common`: that which holds
/// it, when it is named `.git`, else itself, as that of a submodule or of a bare repository. Every
/// worktree has the same.
fn main_directory(common: &str) -> Option<String> {
    let path = Path::new(common);
    // A git too old for `--path-format` prints it back.
    if !path.is_absolute() {
        return None;
    }
    let main = match path.parent() {
        Some(parent) if path.file_name() == Some(OsStr::new(".git")) => parent,
        _ => path,
    };
    main.to_str().map(str::to_owned)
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

/// What `git status` says of the head.
struct Head {
    hash: String,
    branch: Option<String>,
    dirty: bool,
}

/// The head of `status`, as `git status --porcelain=v2 --branch` prints it. Nothing before the
/// first commit.
fn head(status: &[u8]) -> Option<Head> {
    let mut hash: Option<String> = None;
    let mut branch: Option<String> = None;
    let mut dirty = false;
    // Only a path may not be UTF-8, and no path is kept.
    for line in String::from_utf8_lossy(status).lines() {
        if let Some(oid) = line.strip_prefix("# branch.oid ") {
            hash = (oid != "(initial)").then(|| oid.to_owned());
        } else if let Some(name) = line.strip_prefix("# branch.head ") {
            branch = (name != "(detached)").then(|| name.to_owned());
        } else {
            // Every other line that starts with no `#` is a file that changed.
            dirty |= !line.starts_with('#');
        }
    }
    Some(Head {
        hash: hash?,
        branch,
        dirty,
    })
}

/// The languages of most of `files`, names that each end with a zero byte, the most used first.
fn languages(files: &[u8]) -> Vec<&'static str> {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    let extensions = files.split(|byte| *byte == 0).filter_map(|file| {
        Path::new(OsStr::from_bytes(file))
            .extension()
            .and_then(OsStr::to_str)
    });
    for language in extensions.filter_map(language) {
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
