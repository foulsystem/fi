// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `fi import`: the sessions of pi.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File},
    io::{self, BufReader, Read as _},
    path::{Path, PathBuf},
};

use fi_pi::{Header, PiError, ReadError, Summary};
use fi_runtime::Workspace;
use fi_store::{Ending, Imported, Places, Source, Store, StoreError};
use serde::Deserialize;

/// `session.origin` of what is imported.
const ORIGIN: &str = "pi";

/// The most bytes read for the header of the session that another one is a fork of.
const HEADER: u64 = 1 << 20;

/// What `fi import` imports.
#[derive(Debug, clap::Args)]
pub(crate) struct ImportArgs {
    /// Session files, or folders with all below them.
    #[arg(required = true)]
    paths: Vec<PathBuf>,
    /// A JSON list of {"cwd": …, "remote": …}, for directories that are gone.
    #[arg(long, value_name = "FILE")]
    projects: Option<PathBuf>,
}

/// Why nothing could be imported, or not all could be finished.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ImportError {
    #[error("cannot read {}", .0.display())]
    Projects(PathBuf, #[source] io::Error),
    #[error("{} is not a list of {{\"cwd\": …, \"remote\": …}}", .0.display())]
    Format(PathBuf, #[source] serde_json::Error),
    #[error("the remote of {0} in --projects names no repository")]
    Remote(String),
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// Why one file was not imported. None of them quotes what the file holds.
#[derive(Debug, thiserror::Error)]
enum FileError {
    #[error("cannot read it")]
    Read(#[source] io::Error),
    #[error(transparent)]
    Pi(#[from] PiError),
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// What became of the files.
#[derive(Debug, Default)]
pub(crate) struct Tally {
    imported: usize,
    replaced: usize,
    skipped: usize,
    kept: usize,
    failed: usize,
    /// How many lines of each type are left out.
    left_out: BTreeMap<String, usize>,
    /// The sessions that are forks.
    forks: Vec<Fork>,
}

/// A session that is a fork of another.
#[derive(Debug)]
struct Fork {
    /// Its id.
    child: String,
    /// The file of the one it is a fork of.
    parent: PathBuf,
}

impl Tally {
    /// Whether a file or a folder could not be imported.
    pub(crate) fn failed(&self) -> bool {
        self.failed > 0
    }

    /// A line for each thing.
    pub(crate) fn report(&self) -> String {
        let sessions = [
            ("imported", self.imported),
            ("replaced", self.replaced),
            ("skipped", self.skipped),
            ("continued by fi, left as they are", self.kept),
            ("failed", self.failed),
        ];
        let sessions = sessions
            .iter()
            .map(|&(what, count)| format!("{what}: {count}\n"));
        let left_out = self
            .left_out
            .iter()
            .map(|(kind, count)| format!("left out, {kind}: {count}\n"));
        sessions.chain(left_out).collect()
    }

    fn fail(&mut self, path: &Path, error: &FileError) {
        add(&mut self.failed, 1);
        eprintln!("error: {}: {}", path.display(), crate::described(error));
    }
}

fn add(count: &mut usize, by: usize) {
    *count = count.saturating_add(by);
}

/// Where the files are imported to, and what tells their projects.
struct Importer<'a> {
    store: &'a Store,
    /// The remote of each directory of `--projects`.
    remotes: HashMap<String, String>,
    /// The variables git gets.
    env: Vec<(String, String)>,
    /// The places of each directory that was asked about.
    places: HashMap<String, Places>,
    tally: Tally,
}

/// Imports the sessions of `args`, one after the other: one that fails does not stop the others.
/// `env` holds the variables git gets.
pub(crate) async fn import(
    store: &Store,
    args: &ImportArgs,
    env: Vec<(String, String)>,
) -> Result<Tally, ImportError> {
    let mut importer = Importer {
        store,
        remotes: args
            .projects
            .as_deref()
            .map_or_else(|| Ok(HashMap::new()), remotes)?,
        env,
        places: HashMap::new(),
        tally: Tally::default(),
    };
    let files: Vec<PathBuf> = files(&args.paths, &mut importer.tally);
    for (index, file) in files.iter().enumerate() {
        eprintln!(
            "{}/{}: {}",
            index.saturating_add(1),
            files.len(),
            file.display()
        );
        if let Err(error) = importer.file(file).await {
            importer.tally.fail(file, &error);
        }
    }
    // Once all are stored, so that the order of the files does not matter.
    for fork in &importer.tally.forks {
        if let Some(parent) = id_of(&fork.parent) {
            store.link(ORIGIN, &fork.child, &parent)?;
        }
    }
    Ok(importer.tally)
}

impl Importer<'_> {
    async fn file(&mut self, path: &Path) -> Result<(), FileError> {
        let file = File::open(path).map_err(FileError::Read)?;
        let mut session = fi_pi::Session::open(BufReader::new(file))?;
        let header: Header = session.header().clone();
        let places: Places = self.places(&header.cwd).await;
        let source = Source {
            origin: ORIGIN,
            id: &header.id,
            cwd: &header.cwd,
            created_at: header.created_at,
            places: &places,
        };
        let mut summary = Summary::default();
        let imported = self.store.import(&source, |emit| {
            summary = session.read(emit).map_err(|error| match error {
                ReadError::Read(source) => FileError::Read(source),
                ReadError::Emit(source) => FileError::Store(source),
            })?;
            Ok::<Ending, FileError>(Ending {
                head: summary.head,
                latest: summary.latest,
            })
        })?;
        match imported {
            Imported::Added(_) => add(&mut self.tally.imported, 1),
            Imported::Replaced(_) => add(&mut self.tally.replaced, 1),
            Imported::Unchanged(_) => add(&mut self.tally.skipped, 1),
            Imported::Kept(number) => {
                add(&mut self.tally.kept, 1);
                eprintln!(
                    "{}: session {number} is left as it is: fi continued it",
                    path.display()
                );
            }
        }
        for line in summary.broken {
            eprintln!(
                "warning: {}: line {line} is broken and left out",
                path.display()
            );
        }
        for (kind, count) in summary.left_out {
            add(self.tally.left_out.entry(kind).or_default(), count);
        }
        if let Some(parent) = header.parent_session {
            self.tally.forks.push(Fork {
                child: header.id,
                parent: parent.into(),
            });
        }
        Ok(())
    }

    /// What tells the project of `cwd`: git when the directory is there, else `--projects`.
    async fn places(&mut self, cwd: &str) -> Places {
        if let Some(known) = self.places.get(cwd) {
            return known.clone();
        }
        let directory = Path::new(cwd);
        let places: Places = if directory.is_absolute() && directory.is_dir() {
            Workspace::new(directory, self.env.clone()).places().await
        } else {
            Places {
                directory: None,
                remote: self.remotes.get(cwd).cloned(),
            }
        };
        self.places.insert(cwd.to_owned(), places.clone());
        places
    }
}

/// The remote of each directory that the file of `--projects` names.
fn remotes(path: &Path) -> Result<HashMap<String, String>, ImportError> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Project {
        cwd: String,
        remote: String,
    }

    let text: String = fs::read_to_string(path)
        .map_err(|source| ImportError::Projects(path.to_owned(), source))?;
    let projects: Vec<Project> = serde_json::from_str(&text)
        .map_err(|source| ImportError::Format(path.to_owned(), source))?;
    projects
        .into_iter()
        .map(|project| match fi_runtime::remote_of(&project.remote) {
            Some(remote) => Ok((project.cwd, remote)),
            None => Err(ImportError::Remote(project.cwd)),
        })
        .collect()
}

/// Each file of `paths`, and those of sessions below each folder of them.
fn files(paths: &[PathBuf], tally: &mut Tally) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = Vec::new();
    let mut walked: HashSet<PathBuf> = HashSet::new();
    for path in paths {
        if path.is_dir() {
            walk(path, &mut walked, &mut files, tally);
        } else {
            files.push(path.clone());
        }
    }
    files
}

/// Adds to `files` those in `directory` and below whose names end with `.jsonl`. A folder is
/// walked once, so that links make no circle.
fn walk(
    directory: &Path,
    walked: &mut HashSet<PathBuf>,
    files: &mut Vec<PathBuf>,
    tally: &mut Tally,
) {
    let listed: io::Result<Vec<PathBuf>> = fs::canonicalize(directory).and_then(|real| {
        if !walked.insert(real) {
            return Ok(Vec::new());
        }
        fs::read_dir(directory)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect()
    });
    let mut listed = match listed {
        Ok(listed) => listed,
        Err(source) => return tally.fail(directory, &FileError::Read(source)),
    };
    listed.sort();
    for path in listed {
        if path.is_dir() {
            walk(&path, walked, files, tally);
        } else if path
            .extension()
            .is_some_and(|extension| extension == "jsonl")
            && path.is_file()
        {
            files.push(path);
        }
    }
}

/// The id of the session of `path`, when it is one.
fn id_of(path: &Path) -> Option<String> {
    // Opening a pipe would wait for its writer.
    if !path.is_file() {
        return None;
    }
    let file = File::open(path).ok()?;
    let mut first = BufReader::new(file).take(HEADER);
    fi_pi::header(&mut first).ok().map(|header| header.id)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::id_of;

    #[test]
    fn only_a_session_file_has_an_id() {
        let directory = tempfile::tempdir().unwrap();
        let session = directory.path().join("s.jsonl");
        let head = r#"{"type":"session","version":3,"id":"s1","cwd":"/w","timestamp":"2026-01-02T12:00:00Z"}"#;
        fs::write(&session, head).unwrap();
        assert_eq!(id_of(&session).as_deref(), Some("s1"));
        let other = directory.path().join("other.jsonl");
        fs::write(&other, "{}").unwrap();
        assert_eq!(id_of(&other), None);
        assert_eq!(id_of(directory.path()), None);
    }
}
