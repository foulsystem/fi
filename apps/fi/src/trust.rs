// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `trust.json`: what the user decided about projects, and the question about a new one.

use std::{
    collections::BTreeMap,
    fs,
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
};

use fi_runtime::{Trust, TrustError, Undecided};
use tempfile::NamedTempFile;

/// The name of the file in the user's directory.
pub(crate) const FILE: &str = "trust.json";

/// Why the file could not be read or saved.
#[derive(Debug, thiserror::Error)]
pub(crate) enum TrustFileError {
    #[error("cannot read {}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("cannot parse {}", path.display())]
    Parse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("cannot use {}", path.display())]
    Entry {
        path: PathBuf,
        #[source]
        source: TrustError,
    },
    #[error("cannot save {}", path.display())]
    Save {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("cannot save a path that is not UTF-8: {}", .0.display())]
    NotUnicode(PathBuf),
}

/// What the user answers about a project.
enum Answer<'a> {
    Always,
    /// Yes, and all of this directory.
    Parent(&'a Path),
    Once,
    Never,
    /// No answer: no, this time.
    NotNow,
}

/// What the file at `path` says. No file says nothing.
pub(crate) fn load(path: &Path, home: Option<&Path>) -> Result<Trust, TrustFileError> {
    Trust::new(entries(path)?, home).map_err(|source| TrustFileError::Entry {
        path: path.to_owned(),
        source,
    })
}

/// Decides about `undecided`: by asking on `output` and reading `input`, or without an input by
/// saying that nothing of it is used. A yes goes into `trust`, and what is to be kept into the
/// file at `path`. Returns why it could not be kept there.
pub(crate) fn settle(
    trust: &mut Trust,
    undecided: &Undecided,
    path: &Path,
    home: Option<&Path>,
    input: Option<impl BufRead>,
    mut output: impl Write,
) -> io::Result<Option<TrustFileError>> {
    let root: &Path = &undecided.root;
    let holdings: Vec<String> = holdings(undecided);
    let Some(input) = input else {
        let entry = Trust::entry(root).unwrap_or_else(|| root.display().to_string());
        writeln!(
            output,
            "not used, because {} is not trusted: {}; to use them, add {}: true to {}",
            root.display(),
            holdings.join(", "),
            serde_json::Value::from(entry),
            path.display(),
        )?;
        return Ok(None);
    };
    let home: Option<PathBuf> = home.and_then(|home| fs::canonicalize(home).ok());
    // All of `/` or of the home directory is not offered.
    let parent: Option<&Path> = root
        .parent()
        .filter(|parent| parent.parent().is_some() && Some(*parent) != home.as_deref());
    let saved = match ask(root, &holdings, parent, input, output)? {
        Answer::Always => {
            trust.allow(root);
            save(path, root, true)
        }
        Answer::Parent(parent) => {
            trust.allow(parent);
            save(path, parent, true)
        }
        Answer::Once => {
            trust.allow(root);
            Ok(())
        }
        Answer::Never => save(path, root, false),
        Answer::NotNow => Ok(()),
    };
    Ok(saved.err())
}

/// Asks until the answer is one of those shown, or there is none.
fn ask<'a>(
    root: &Path,
    holdings: &[String],
    parent: Option<&'a Path>,
    mut input: impl BufRead,
    mut output: impl Write,
) -> io::Result<Answer<'a>> {
    writeln!(
        output,
        "{} has {}. Trust it?",
        root.display(),
        listed(holdings)
    )?;
    match parent {
        Some(parent) => writeln!(
            output,
            "  y  yes            p  yes, and all of {}",
            parent.display()
        )?,
        None => writeln!(output, "  y  yes")?,
    }
    writeln!(output, "  o  yes, this time n  no")?;
    let mut line: Vec<u8> = Vec::new();
    loop {
        write!(output, "> ")?;
        output.flush()?;
        line.clear();
        if input.read_until(b'\n', &mut line)? == 0 {
            // Ends the line of the prompt.
            writeln!(output)?;
            return Ok(Answer::NotNow);
        }
        match (line.trim_ascii(), parent) {
            (b"y", _) => return Ok(Answer::Always),
            (b"p", Some(parent)) => return Ok(Answer::Parent(parent)),
            (b"o", _) => return Ok(Answer::Once),
            (b"n", _) => return Ok(Answer::Never),
            (b"", _) => return Ok(Answer::NotNow),
            _ => {}
        }
    }
}

/// What trusting would give, as the question names it.
fn holdings(undecided: &Undecided) -> Vec<String> {
    let skills = match undecided.skills {
        0 => None,
        1 => Some("1 skill".to_owned()),
        count => Some(format!("{count} skills")),
    };
    let nested = match undecided.nested {
        0 => None,
        1 => Some("instructions in 1 subdirectory".to_owned()),
        count => Some(format!("instructions in {count} subdirectories")),
    };
    undecided
        .files
        .iter()
        .map(|file| file.display().to_string())
        .chain(nested)
        .chain(skills)
        .collect()
}

/// `a`, `a and b`, `a, b and c`.
fn listed(names: &[String]) -> String {
    match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => names.concat(),
    }
}

/// The entries of the file at `path`, or none when there is no file.
fn entries(path: &Path) -> Result<BTreeMap<String, bool>, TrustFileError> {
    match fs::read(path) {
        Ok(text) => serde_json::from_slice(&text).map_err(|source| TrustFileError::Parse {
            path: path.to_owned(),
            source,
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(source) => Err(TrustFileError::Read {
            path: path.to_owned(),
            source,
        }),
    }
}

/// Adds what is decided about the real path `directory` to the file at `path`. The file is read
/// again, so that what another run saved stays.
fn save(path: &Path, directory: &Path, trusted: bool) -> Result<(), TrustFileError> {
    let Some(entry) = Trust::entry(directory) else {
        return Err(TrustFileError::NotUnicode(directory.to_owned()));
    };
    let mut saved = entries(path)?;
    saved.insert(entry, trusted);
    replace(path, &saved).map_err(|source| TrustFileError::Save {
        path: path.to_owned(),
        source,
    })
}

/// Replaces the file at `path` in one step. A link stays one: what it leads to is replaced.
fn replace(path: &Path, entries: &BTreeMap<String, bool>) -> io::Result<()> {
    let mut target: PathBuf = path.to_owned();
    // A rename would replace a link itself.
    while let Ok(link) = fs::read_link(&target) {
        target.pop();
        target.push(link);
    }
    let Some(parent) = target.parent() else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    fs::create_dir_all(parent)?;
    let mut file = NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut file, entries)?;
    file.write_all(b"\n")?;
    if let Ok(metadata) = fs::metadata(&target) {
        file.as_file().set_permissions(metadata.permissions())?;
    }
    file.persist(&target).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{error::Error as _, fs, os::unix::fs::symlink, path::PathBuf};

    use fi_runtime::{Trust, Undecided};
    use tempfile::TempDir;

    use super::{TrustFileError, holdings, listed, load, settle};

    /// A repository in a directory of projects, and a `trust.json` that is not there yet.
    struct Project {
        scratch: TempDir,
        /// The real path of the scratch directory.
        top: PathBuf,
    }

    impl Project {
        fn new(root: &str) -> Self {
            let scratch = TempDir::new().unwrap();
            let top = fs::canonicalize(scratch.path()).unwrap();
            fs::create_dir_all(top.join("src").join(root)).unwrap();
            Self { scratch, top }
        }

        fn root(&self) -> PathBuf {
            fs::read_dir(self.top.join("src"))
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path()
        }

        fn file(&self) -> PathBuf {
            self.scratch.path().join("config/fi/trust.json")
        }

        /// Settles with `input`: what was written, the trust that results from no entry, and
        /// why it was not saved.
        fn settle(&self, input: Option<&str>) -> (String, Trust, Option<TrustFileError>) {
            let undecided = Undecided {
                root: self.root(),
                files: vec!["AGENTS.md".into(), ".fi/SYSTEM.md".into()],
                nested: 0,
                skills: 0,
            };
            let mut trust = Trust::default();
            let mut output: Vec<u8> = Vec::new();
            let home = self.top.join("home");
            let input = input.map(str::as_bytes);
            let file = self.file();
            let failed = settle(
                &mut trust,
                &undecided,
                &file,
                Some(&home),
                input,
                &mut output,
            )
            .unwrap();
            (String::from_utf8(output).unwrap(), trust, failed)
        }

        /// The text of the file, with `$SRC` for the directory of the projects.
        fn saved(&self) -> Option<String> {
            let text = fs::read_to_string(self.file()).ok()?;
            let source = self.top.join("src");
            Some(text.replace(source.to_str().unwrap(), "$SRC"))
        }
    }

    #[test]
    fn the_question_names_the_root_what_it_has_and_the_parent() {
        let project = Project::new("repo");
        let (shown, ..) = project.settle(Some("n\n"));
        let source = project.top.join("src");
        assert_eq!(
            shown,
            format!(
                "{root} has AGENTS.md and .fi/SYSTEM.md. Trust it?\n  \
                 y  yes            p  yes, and all of {source}\n  \
                 o  yes, this time n  no\n> ",
                root = project.root().display(),
                source = source.display(),
            )
        );
    }

    #[test]
    fn each_answer_decides_and_saves_as_it_says() {
        let yes = "{\n  \"$SRC/repo\": true\n}\n";
        let parent = "{\n  \"$SRC\": true\n}\n";
        let no = "{\n  \"$SRC/repo\": false\n}\n";
        for (input, trusted, saved, prompts) in [
            ("y\n", true, Some(yes), 1),
            (" y \r\n", true, Some(yes), 1),
            ("p\n", true, Some(parent), 1),
            ("o\n", true, None, 1),
            ("n\n", false, Some(no), 1),
            // Without the end of a line.
            ("y", true, Some(yes), 1),
            ("\n", false, None, 1),
            ("", false, None, 1),
            ("yes\nY\ny\n", true, Some(yes), 3),
            ("?\n\n", false, None, 2),
            ("x\n", false, None, 2),
        ] {
            let project = Project::new("repo");
            let (shown, trust, failed) = project.settle(Some(input));
            assert!(failed.is_none(), "{failed:?}");
            let decision = trust.decision(&project.root());
            assert_eq!(decision, trusted.then_some(true), "{input:?}");
            assert_eq!(project.saved().as_deref(), saved, "{input:?}");
            assert_eq!(shown.matches("> ").count(), prompts, "{input:?}");
        }
    }

    #[test]
    fn all_of_the_home_directory_or_of_root_is_not_offered() {
        for (root, home) in [
            ("/", "/home/a"),
            ("/repo", "/home/a"),
            (env!("CARGO_MANIFEST_DIR"), ""),
        ] {
            let root = fs::canonicalize(root).unwrap_or_else(|_| root.into());
            // The home directory of the last case is the parent of the root.
            let home = if home.is_empty() {
                root.parent().unwrap().to_owned()
            } else {
                home.into()
            };
            let undecided = Undecided {
                root,
                files: vec!["AGENTS.md".into()],
                nested: 0,
                skills: 0,
            };
            let mut output: Vec<u8> = Vec::new();
            settle(
                &mut Trust::default(),
                &undecided,
                "/nowhere/trust.json".as_ref(),
                Some(&home),
                Some(&b"p\n\n"[..]),
                &mut output,
            )
            .unwrap();
            let shown = String::from_utf8(output).unwrap();
            assert!(shown.contains("\n  y  yes\n  o  yes, this time n  no\n"));
            assert_eq!(shown.matches("> ").count(), 2, "{shown}");
        }
    }

    #[test]
    fn without_an_input_it_says_what_to_add() {
        let project = Project::new("a[b]");
        let (shown, trust, failed) = project.settle(None);
        assert!(failed.is_none(), "{failed:?}");
        assert_eq!(trust.decision(&project.root()), None);
        assert_eq!(project.saved(), None);
        let root = project.root().display().to_string();
        let entry = format!("\"{}\"", root.replace('[', "[[]").replace("b]", "b[]]"));
        assert_eq!(
            shown,
            format!(
                "not used, because {root} is not trusted: AGENTS.md, .fi/SYSTEM.md; to use \
                 them, add {entry}: true to {}\n",
                project.file().display()
            )
        );
    }

    #[test]
    fn a_saved_answer_holds_in_the_next_run_and_the_other_entries_stay() {
        let project = Project::new("a[b]");
        fs::create_dir_all(project.file().parent().unwrap()).unwrap();
        fs::write(project.file(), r#"{"~/z": false, "/z/*": true}"#).unwrap();
        project.settle(Some("y\n"));
        let saved = project.saved().unwrap();
        assert_eq!(
            saved,
            "{\n  \"$SRC/a[[]b[]]\": true,\n  \"/z/*\": true,\n  \"~/z\": false\n}\n"
        );
        let home = project.top.join("home");
        let trust = load(&project.file(), Some(&home)).unwrap();
        assert_eq!(trust.decision(&project.root()), Some(true));
        assert_eq!(trust.decision(&project.top.join("src/ab")), None);
        assert_eq!(trust.decision(&home.join("z")), Some(false));
    }

    #[test]
    fn a_link_to_the_file_stays_a_link() {
        let project = Project::new("repo");
        let elsewhere = project.top.join("dotfiles/trust.json");
        fs::create_dir_all(project.file().parent().unwrap()).unwrap();
        // Relative, and to a file that is not there yet.
        symlink("../../dotfiles/trust.json", project.file()).unwrap();
        for answer in ["y\n", "n\n"] {
            let (_, _, failed) = project.settle(Some(answer));
            assert!(failed.is_none(), "{failed:?}");
            assert!(fs::symlink_metadata(project.file()).unwrap().is_symlink());
            assert_eq!(
                fs::read_to_string(&elsewhere).ok(),
                fs::read_to_string(project.file()).ok()
            );
        }
        assert!(project.saved().unwrap().contains("false"));
    }

    #[test]
    fn a_failed_save_is_returned_and_the_answer_holds() {
        let project = Project::new("repo");
        // A file where its directory goes.
        fs::write(project.scratch.path().join("config"), "").unwrap();
        let (_, trust, failed) = project.settle(Some("y\n"));
        assert_eq!(trust.decision(&project.root()), Some(true));
        let failed = failed.unwrap().to_string();
        assert!(failed.ends_with("trust.json"), "{failed}");
    }

    #[test]
    fn no_file_says_nothing_and_a_wrong_one_is_an_error_with_its_path() {
        let project = Project::new("repo");
        let trust = load(&project.file(), None).unwrap();
        assert_eq!(trust.decision(&project.root()), None);
        fs::create_dir_all(project.file().parent().unwrap()).unwrap();
        for (text, named) in [
            ("", "EOF"),
            ("[]", "map"),
            (r#"{"/a": "yes"}"#, "boolean"),
            (r#"{"/a": null}"#, "boolean"),
            (r#"{"src/a": true}"#, "`src/a`"),
            (r#"{"/a/[": true}"#, "`/a/[`"),
        ] {
            fs::write(project.file(), text).unwrap();
            let error = load(&project.file(), None).unwrap_err();
            let outer = error.to_string();
            assert!(outer.ends_with("trust.json"), "{outer}");
            let cause = error.source().unwrap().to_string();
            assert!(cause.contains(named), "{cause}");
        }
        fs::remove_file(project.file()).unwrap();
        fs::create_dir(project.file()).unwrap();
        let error = load(&project.file(), None).unwrap_err();
        assert!(matches!(error, TrustFileError::Read { .. }), "{error:?}");
    }

    #[test]
    fn the_rest_is_counted_after_the_files() {
        for (files, nested, skills, expected) in [
            (&["AGENTS.md"][..], 0, 3, "AGENTS.md and 3 skills"),
            (&[], 0, 1, "1 skill"),
            (&["a", "b"], 0, 0, "a and b"),
            (&[], 1, 0, "instructions in 1 subdirectory"),
            (
                &["a"],
                2,
                1,
                "a, instructions in 2 subdirectories and 1 skill",
            ),
        ] {
            let undecided = Undecided {
                root: "/repo".into(),
                files: files.iter().map(PathBuf::from).collect(),
                nested,
                skills,
            };
            assert_eq!(listed(&holdings(&undecided)), expected);
        }
    }

    #[test]
    fn a_list_ends_with_and() {
        let names = ["a", "b", "c"].map(str::to_owned);
        for (count, expected) in [(1, "a"), (2, "a and b"), (3, "a, b and c")] {
            assert_eq!(listed(&names[..count]), expected);
        }
    }
}
