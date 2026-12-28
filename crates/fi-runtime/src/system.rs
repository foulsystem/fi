//! The system prompt of a new session: fi's prompt or the `SYSTEM.md` that replaces it, the
//! instructions, and the working directory.

use std::{
    fs, io, iter,
    path::{Path, PathBuf},
};

/// fi's own prompt.
const PROMPT: &str = include_str!("prompt.md");

/// Why the system prompt could not be built.
#[derive(Debug, thiserror::Error)]
pub enum SystemError {
    /// A file of the prompt exists and cannot be read.
    #[error("cannot read {}", path.display())]
    Read {
        /// The file.
        path: PathBuf,
        /// What the system says.
        #[source]
        source: io::Error,
    },
}

/// A `.fi/SYSTEM.md` left out, because no entry of `trust` covers it.
#[derive(Debug, PartialEq, Eq)]
pub struct Untrusted {
    /// The file that was not opened.
    pub file: PathBuf,
    /// The root of its repository, which `trust` would have to list.
    pub root: PathBuf,
}

/// The system prompt of a session in `cwd`, and the `SYSTEM.md` left out of it. `user` is the
/// user's directory. Nothing in it changes during the day, such as a date: it would cost the
/// cache.
pub(crate) fn prompt(
    cwd: &Path,
    user: &Path,
    trust: &[PathBuf],
) -> Result<(String, Option<Untrusted>), SystemError> {
    let project = project(cwd);
    let (base, untrusted) = base(&project, user, trust)?;
    let untrusted = untrusted.map(|file| Untrusted {
        file,
        root: project.last().copied().unwrap_or(cwd).to_owned(),
    });
    let mut parts: Vec<String> = vec![base.trim_end().to_owned()];
    for directory in iter::once(user).chain(project.into_iter().rev()) {
        if let Some((path, text)) = instructions(directory)? {
            let (path, text) = (path.display(), text.trim_end());
            parts.push(format!(
                "<instructions path=\"{path}\">\n{text}\n</instructions>"
            ));
        }
    }
    parts.push(format!("Working directory: {}", cwd.display()));
    Ok((parts.join("\n\n"), untrusted))
}

/// From `cwd` up to the root of the repository. Without one, `cwd` alone.
fn project(cwd: &Path) -> Vec<&Path> {
    let depth = cwd
        .ancestors()
        .position(|directory| directory.join(".git").exists());
    cwd.ancestors()
        .take(depth.unwrap_or(0).saturating_add(1))
        .collect()
}

/// The nearest `SYSTEM.md` of the project if trusted, else that of the user, else fi's prompt.
/// Also returns the one of the project that is not trusted.
fn base(
    project: &[&Path],
    user: &Path,
    trust: &[PathBuf],
) -> Result<(String, Option<PathBuf>), SystemError> {
    let mut untrusted: Option<PathBuf> = None;
    for directory in project {
        let file = directory.join(".fi/SYSTEM.md");
        // The real path is what is checked and what is read.
        let real = match fs::canonicalize(&file) {
            Ok(real) => real,
            Err(error) if absent(&error) => continue,
            Err(source) => return Err(SystemError::Read { path: file, source }),
        };
        if !trusted(&real, trust) {
            untrusted = Some(file);
            break;
        }
        if let Some(text) = written(&real)? {
            return Ok((text, None));
        }
    }
    let text = written(&user.join("SYSTEM.md"))?;
    Ok((text.unwrap_or_else(|| PROMPT.to_owned()), untrusted))
}

/// Whether the real path `file` is below the real path of an entry of `trust`.
fn trusted(file: &Path, trust: &[PathBuf]) -> bool {
    trust
        .iter()
        .any(|entry| fs::canonicalize(entry).is_ok_and(|entry| file.starts_with(entry)))
}

/// The `AGENTS.md` of `directory`, or its `CLAUDE.md` when it has none.
fn instructions(directory: &Path) -> Result<Option<(PathBuf, String)>, SystemError> {
    for name in ["AGENTS.md", "CLAUDE.md"] {
        let path = directory.join(name);
        if let Some(text) = read(&path)? {
            return Ok(Some((path, text)));
        }
    }
    Ok(None)
}

/// The text of the file at `path`, unless it is absent or blank.
fn written(path: &Path) -> Result<Option<String>, SystemError> {
    Ok(read(path)?.filter(|text| !text.trim().is_empty()))
}

/// The text of the file at `path`, or `None` when there is none.
fn read(path: &Path) -> Result<Option<String>, SystemError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if absent(&error) => Ok(None),
        Err(source) => Err(SystemError::Read {
            path: path.to_owned(),
            source,
        }),
    }
}

/// Whether there is no file there: also when a parent is a file.
fn absent(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

#[cfg(test)]
mod tests {
    use std::{
        env, fs,
        os::unix::fs::symlink,
        path::{Path, PathBuf},
        process,
    };

    use fi_core::Effort;
    use fi_extension::Extensions;
    use fi_store::{Format, Store};
    use serde_json::Value;

    use super::{PROMPT, Untrusted, prompt};
    use crate::{NewSession, start};

    /// A directory that holds `user`, the user's directory, removed when dropped.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let path = env::temp_dir().join(format!("fi-system-{}-{name}", process::id()));
            drop(fs::remove_dir_all(&path));
            fs::create_dir_all(path.join("user")).unwrap();
            Self(path)
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }

        /// Writes `text` to the file `name`, with its directories.
        fn write(&self, name: &str, text: &str) {
            let path = self.path(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        /// The prompt of a session in `cwd`.
        fn prompt(&self, cwd: &str, trust: &[PathBuf]) -> (String, Option<Untrusted>) {
            prompt(&self.path(cwd), &self.path("user"), trust).unwrap()
        }

        /// The prompt that holds `base`, then the instructions of `files`.
        fn expected(&self, base: &str, files: &[(&str, &str)], cwd: &str) -> String {
            let mut parts = vec![base.trim_end().to_owned()];
            parts.extend(files.iter().map(|&(name, text)| {
                let path = self.path(name);
                format!(
                    "<instructions path=\"{}\">\n{text}\n</instructions>",
                    path.display()
                )
            }));
            parts.push(format!("Working directory: {}", self.path(cwd).display()));
            parts.join("\n\n")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            drop(fs::remove_dir_all(&self.0));
        }
    }

    #[test]
    fn the_instructions_go_from_the_user_to_the_working_directory() {
        let scratch = Scratch::new("instructions");
        // Above the root of the repository.
        scratch.write("AGENTS.md", "above");
        // `.git` is a file in a worktree.
        scratch.write("repo/.git", "gitdir: elsewhere");
        fs::create_dir_all(scratch.path("repo/a/b")).unwrap();
        let none = scratch.expected(PROMPT, &[], "repo/a/b");
        assert_eq!(scratch.prompt("repo/a/b", &[]), (none, None));

        scratch.write("user/CLAUDE.md", "mine\n");
        let users = scratch.expected(PROMPT, &[("user/CLAUDE.md", "mine")], "repo/a/b");
        assert_eq!(scratch.prompt("repo/a/b", &[]).0, users);

        scratch.write("user/AGENTS.md", "mine too");
        scratch.write("repo/AGENTS.md", "root");
        scratch.write("repo/a/CLAUDE.md", "claude alone");
        scratch.write("repo/a/b/AGENTS.md", "agents");
        scratch.write("repo/a/b/CLAUDE.md", "not this");
        let files = [
            ("user/AGENTS.md", "mine too"),
            ("repo/AGENTS.md", "root"),
            ("repo/a/CLAUDE.md", "claude alone"),
            ("repo/a/b/AGENTS.md", "agents"),
        ];
        let nested = scratch.expected(PROMPT, &files, "repo/a/b");
        assert_eq!(scratch.prompt("repo/a/b", &[]).0, nested);

        scratch.write("repo/linked/AGENTS.md", "once");
        symlink("AGENTS.md", scratch.path("repo/linked/CLAUDE.md")).unwrap();
        let files = [
            ("user/AGENTS.md", "mine too"),
            ("repo/AGENTS.md", "root"),
            ("repo/linked/AGENTS.md", "once"),
        ];
        let linked = scratch.expected(PROMPT, &files, "repo/linked");
        assert_eq!(scratch.prompt("repo/linked", &[]).0, linked);

        // Without `.git`, only the working directory counts.
        scratch.write("plain/AGENTS.md", "not this");
        scratch.write("plain/x/AGENTS.md", "here");
        let files = [
            ("user/AGENTS.md", "mine too"),
            ("plain/x/AGENTS.md", "here"),
        ];
        let alone = scratch.expected(PROMPT, &files, "plain/x");
        assert_eq!(scratch.prompt("plain/x", &[]).0, alone);
    }

    #[test]
    fn system_md_is_the_trusted_project_s_else_the_user_s() {
        let scratch = Scratch::new("system");
        let trust = [scratch.0.clone()];
        scratch.write("repo/.git/HEAD", "");
        fs::create_dir_all(scratch.path("repo/a")).unwrap();
        // Above the root of the repository, so never looked for.
        scratch.write(".fi/SYSTEM.md", "above");
        let base = |trust: &[PathBuf]| scratch.prompt("repo/a", trust);
        let holds = |text: &str| scratch.expected(text, &[], "repo/a");

        assert_eq!(base(&trust), (holds(PROMPT), None));
        scratch.write("user/SYSTEM.md", " \n");
        assert_eq!(base(&trust), (holds(PROMPT), None));
        scratch.write("user/SYSTEM.md", "the user's\n");
        assert_eq!(base(&trust), (holds("the user's"), None));

        scratch.write("repo/.fi/SYSTEM.md", "the root's");
        let untrusted = Untrusted {
            file: scratch.path("repo/.fi/SYSTEM.md"),
            root: scratch.path("repo"),
        };
        assert_eq!(base(&[]), (holds("the user's"), Some(untrusted)));
        assert_eq!(base(&trust), (holds("the root's"), None));

        scratch.write("repo/a/.fi/SYSTEM.md", "\n");
        assert_eq!(base(&trust), (holds("the root's"), None));
        scratch.write("repo/a/.fi/SYSTEM.md", "the nearest");
        assert_eq!(base(&trust), (holds("the nearest"), None));
    }

    #[test]
    fn trust_covers_what_is_below_its_real_path() {
        let scratch = Scratch::new("trust");
        scratch.write("a/bc/.fi/SYSTEM.md", "theirs");
        fs::create_dir_all(scratch.path("a/b")).unwrap();
        symlink(scratch.path("a"), scratch.path("to-a")).unwrap();
        let used = |entry: &str| {
            let (system, untrusted) = scratch.prompt("a/bc", &[scratch.path(entry)]);
            assert_eq!(system.starts_with("theirs\n"), untrusted.is_none());
            untrusted.is_none()
        };
        for entry in ["a/bc", "a", "to-a", "to-a/bc"] {
            assert!(used(entry), "{entry}");
        }
        for entry in ["a/b", "gone"] {
            assert!(!used(entry), "{entry}");
        }

        // A trusted project whose file leads out of the list.
        scratch.write("outside.md", "outside");
        fs::create_dir_all(scratch.path("a/b/.fi")).unwrap();
        symlink(
            scratch.path("outside.md"),
            scratch.path("a/b/.fi/SYSTEM.md"),
        )
        .unwrap();
        let (system, untrusted) = scratch.prompt("a/b", &[scratch.path("a")]);
        assert_eq!(system, scratch.expected(PROMPT, &[], "a/b"));
        assert_eq!(untrusted.unwrap().file, scratch.path("a/b/.fi/SYSTEM.md"));
    }

    /// Starts a session in `scratch`, which is also its working directory.
    async fn session(scratch: &Path) -> Result<fi_store::Session, crate::StartError> {
        let store = Store::open(&scratch.join("data")).unwrap();
        let user = scratch.join("user");
        let new = NewSession {
            format: Format::Jsonl,
            cwd: scratch,
            user: &user,
            trust: &[],
            specs: &[],
            effort: Effort::High,
        };
        let started = start(store, new, &Extensions::default()).await;
        started.map(|started| started.0)
    }

    #[tokio::test]
    async fn the_prompt_is_stored_once() {
        let scratch = Scratch::new("stored");
        scratch.write("AGENTS.md", "before");
        let session = session(&scratch.0).await.unwrap();
        scratch.write("AGENTS.md", "after");
        let file = fs::read_to_string(session.directory().join("session.jsonl")).unwrap();
        let header: Value = serde_json::from_str(file.lines().next().unwrap()).unwrap();
        let system = header["system"].as_str().unwrap();
        assert_eq!(system, session.preamble().system);
        assert!(
            system.contains("before") && !file.contains("after"),
            "{file}"
        );
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_read_leaves_no_session() {
        let scratch = Scratch::new("unreadable");
        let agents = scratch.path("AGENTS.md");
        fs::create_dir_all(&agents).unwrap();
        let error = session(&scratch.0).await.map(drop).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("cannot read {}", agents.display())
        );
        fs::remove_dir(&agents).unwrap();
        // A link to itself.
        let own = scratch.path(".fi/SYSTEM.md");
        fs::create_dir_all(scratch.path(".fi")).unwrap();
        symlink(&own, &own).unwrap();
        let error = session(&scratch.0).await.map(drop).unwrap_err();
        assert_eq!(error.to_string(), format!("cannot read {}", own.display()));
        fs::remove_file(&own).unwrap();
        assert_eq!(session(&scratch.0).await.unwrap().id(), 1);
    }
}
