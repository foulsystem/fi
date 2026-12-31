// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The system prompt of a new session: fi's prompt or the `SYSTEM.md` that replaces it, the
//! `APPEND_SYSTEM.md`, the instructions, the list of skills, and the working directory. From the project, only what the
//! user trusts.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use ignore::WalkBuilder;

use crate::{
    skills::{self, Owner, SkillError},
    trust::Trust,
};

/// fi's own prompt.
const PROMPT: &str = include_str!("prompt.md");

/// The directory of a project that has files for fi.
pub(crate) const PROJECT_DIRECTORY: &str = ".fi";

/// The name of the file that replaces fi's prompt.
pub(crate) const SYSTEM: &str = "SYSTEM.md";

/// The name of the file that is added after it.
pub(crate) const APPEND: &str = "APPEND_SYSTEM.md";

/// The names of a file of instructions, the one that wins first.
const INSTRUCTIONS: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];

/// The most files of instructions below the working directory that the prompt names.
const MOST_NESTED: usize = 100;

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

/// What the prompt of a new session was made of.
#[derive(Debug, Default)]
pub struct Loaded {
    /// The files whose text is in it, in its order.
    pub context: Vec<PathBuf>,
    /// The names of the skills it lists.
    pub skills: Vec<String>,
    /// What was left out of it.
    pub left: Vec<LeftOut>,
}

/// What a new session left out of its prompt, that the user may expect in it.
#[derive(Debug)]
pub enum LeftOut {
    /// A file of a trusted project that is a link to what is not trusted.
    Link {
        /// The file in the project.
        file: PathBuf,
        /// Where it leads, which was checked.
        real: PathBuf,
    },
    /// A skill that cannot be used.
    Skill {
        /// Its `SKILL.md`, or the directory that cannot be looked into.
        path: PathBuf,
        /// Why not.
        reason: SkillError,
    },
}

/// The system prompt of a session in `cwd`, and what it was made of. `user` is the user's
/// directory, `skills` the user's places of skills. Nothing in it changes during the day, such
/// as a date: it would cost the cache.
pub(crate) fn prompt(
    cwd: &Path,
    user: &Path,
    skills: &[PathBuf],
    trust: &Trust,
) -> Result<(String, Loaded), SystemError> {
    let trusts =
        |directory: &Path| fs::canonicalize(directory).is_ok_and(|real| trust.covers(&real));
    // The directories of the project that fi takes files from, from `cwd` up.
    let trusted: Vec<&Path> = project(cwd)
        .into_iter()
        .filter(|directory| trusts(directory))
        .collect();
    let mut left: Vec<LeftOut> = Vec::new();
    // Each file is checked too: a link in a trusted project may lead anywhere.
    let mut take = |file: &Path, real: &Path| {
        let taken = trust.covers(real);
        if !taken {
            left.push(LeftOut::Link {
                file: file.to_owned(),
                real: real.to_owned(),
            });
        }
        taken
    };
    let mut context: Vec<PathBuf> = Vec::new();
    let mut parts: Vec<String> = Vec::new();
    for (name, otherwise) in [(SYSTEM, Some(PROMPT)), (APPEND, None)] {
        let found = nearest(name, &trusted, user, &mut take)?;
        let text = found.as_ref().map(|found| found.1.as_str());
        parts.extend(text.or(otherwise).map(|text| text.trim_end().to_owned()));
        context.extend(found.map(|found| found.0));
    }
    let mut files: Vec<(PathBuf, PathBuf)> = instructions(user)?.into_iter().collect();
    for directory in trusted.iter().rev() {
        if let Some((file, real)) = instructions(directory)?
            && take(&file, &real)
        {
            files.push((file, real));
        }
    }
    for (file, real) in files {
        if let Some(text) = read(&real)? {
            let (path, text) = (file.display(), text.trim_end());
            parts.push(format!(
                "<instructions path=\"{path}\">\n{text}\n</instructions>"
            ));
            context.push(file);
        }
    }
    if trusts(cwd) {
        let mut below = nested(cwd)?;
        below.retain(|found| found.0.parent().is_some_and(trusts) && take(&found.0, &found.1));
        parts.extend(list(cwd, &below));
    }
    let places = skills
        .iter()
        .map(|place| (place.clone(), Owner::User))
        .chain(trusted.iter().rev().map(|directory| {
            let place = directory.join(skills::PROJECT_SKILLS);
            (place, Owner::Trusted)
        }));
    let found = skills::find(places, |owner, real| {
        owner == Owner::User || trust.covers(real)
    });
    parts.extend(skills::list(&found.listed));
    left.extend(
        found
            .broken
            .into_iter()
            .map(|(path, reason)| LeftOut::Skill { path, reason }),
    );
    parts.push(format!("Working directory: {}", cwd.display()));
    let loaded = Loaded {
        context,
        skills: found.listed.into_iter().map(|skill| skill.name).collect(),
        left,
    };
    Ok((parts.join("\n\n"), loaded))
}

/// From `cwd` up to the root of the repository. Without one, `cwd` alone.
pub(crate) fn project(cwd: &Path) -> Vec<&Path> {
    let depth = cwd
        .ancestors()
        .position(|directory| directory.join(".git").exists());
    cwd.ancestors()
        .take(depth.unwrap_or(0).saturating_add(1))
        .collect()
}

/// The nearest file `name` of the project that is taken, else that of the user, and its text.
fn nearest(
    name: &str,
    trusted: &[&Path],
    user: &Path,
    take: &mut impl FnMut(&Path, &Path) -> bool,
) -> Result<Option<(PathBuf, String)>, SystemError> {
    for directory in trusted {
        let file = directory.join(PROJECT_DIRECTORY).join(name);
        // The real path is what is checked and what is read.
        if let Some(real) = real(&file)?
            && take(&file, &real)
            && let Some(text) = written(&real)?
        {
            return Ok(Some((file, text)));
        }
    }
    let file = user.join(name);
    Ok(written(&file)?.map(|text| (file, text)))
}

/// The `AGENTS.md` of `directory`, or its `CLAUDE.md` when it has none, and its real path.
pub(crate) fn instructions(directory: &Path) -> Result<Option<(PathBuf, PathBuf)>, SystemError> {
    for name in INSTRUCTIONS {
        let path = directory.join(name);
        if let Some(real) = real(&path)? {
            return Ok(Some((path, real)));
        }
    }
    Ok(None)
}

/// The instructions of the directories below `cwd`, those nearest to it first, and their real
/// paths. What git ignores is left out. None without a repository, which could be a whole disk.
pub(crate) fn nested(cwd: &Path) -> Result<Vec<(PathBuf, PathBuf)>, SystemError> {
    if !project(cwd)
        .last()
        .is_some_and(|root| root.join(".git").exists())
    {
        return Ok(Vec::new());
    }
    let mut directories: Vec<PathBuf> = WalkBuilder::new(cwd)
        .hidden(false)
        .filter_entry(|entry| entry.file_name() != ".git")
        .build()
        .filter_map(Result::ok)
        .filter(|entry| INSTRUCTIONS.iter().any(|name| entry.file_name() == *name))
        .filter_map(|entry| entry.path().parent().map(Path::to_owned))
        .filter(|directory| directory != cwd)
        .collect();
    directories.sort_by_cached_key(|path| (path.components().count(), path.clone()));
    directories.dedup();
    let mut files: Vec<(PathBuf, PathBuf)> = Vec::new();
    for directory in directories {
        files.extend(instructions(&directory)?);
    }
    Ok(files)
}

/// The part of the system prompt that names the `nested` instructions, when there are some.
fn list(cwd: &Path, nested: &[(PathBuf, PathBuf)]) -> Option<String> {
    if nested.is_empty() {
        return None;
    }
    let mut lines: Vec<String> = nested
        .iter()
        .take(MOST_NESTED)
        .map(|found| {
            let file = found.0.strip_prefix(cwd).unwrap_or(&found.0);
            format!("- {}", file.display())
        })
        .collect();
    if let Some(more) = nested.get(MOST_NESTED..).filter(|more| !more.is_empty()) {
        lines.push(format!("- and {} more, further down", more.len()));
    }
    Some(format!(
        "Some directories have instructions of their own. Before you work on files in one, read \
         those of it and of the directories above it:\n\n{}",
        lines.join("\n")
    ))
}

/// The real path of the file at `path`, or `None` when there is none.
fn real(path: &Path) -> Result<Option<PathBuf>, SystemError> {
    found(path, fs::canonicalize(path))
}

/// The text of the file at `path`, unless it is absent or blank.
fn written(path: &Path) -> Result<Option<String>, SystemError> {
    Ok(read(path)?.filter(|text| !text.trim().is_empty()))
}

/// The text of the file at `path`, or `None` when there is none.
fn read(path: &Path) -> Result<Option<String>, SystemError> {
    found(path, fs::read_to_string(path))
}

/// What was read of the file at `path`, or `None` when there is none there: also when a parent
/// is a file.
fn found<T>(path: &Path, result: io::Result<T>) -> Result<Option<T>, SystemError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(source) => Err(SystemError::Read {
            path: path.to_owned(),
            source,
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
    };

    use fi_core::Effort;
    use fi_extension::Extensions;
    use fi_store::Store;
    use serde_json::Value;

    use super::{LeftOut, PROMPT, list, prompt};
    use crate::{NewSession, SkillError, Trust, scratch::Scratch, start};

    /// The prompt of a session in `cwd`, with these entries of trust.
    fn built(scratch: &Scratch, cwd: &str, entries: &[(&str, bool)]) -> (String, Vec<LeftOut>) {
        let trust = scratch.trust(entries);
        let places = [scratch.path("user/skills"), scratch.path("home/skills")];
        let (cwd, user) = (scratch.path(cwd), scratch.path("user"));
        let (prompt, loaded) = prompt(&cwd, &user, &places, &trust).unwrap();
        (prompt, loaded.left)
    }

    /// The links left out of a prompt, as the file and where it leads.
    fn links(left: Vec<LeftOut>) -> Vec<(PathBuf, PathBuf)> {
        left.into_iter()
            .map(|left| match left {
                LeftOut::Link { file, real } => (file, real),
                LeftOut::Skill { path, reason } => panic!("{}: {reason}", path.display()),
            })
            .collect()
    }

    /// The prompt that holds `base`, then the instructions of `files`.
    fn expected(scratch: &Scratch, base: &str, files: &[(&str, &str)], cwd: &str) -> String {
        let mut parts = vec![base.trim_end().to_owned()];
        parts.extend(files.iter().map(|&(name, text)| {
            let path = scratch.path(name);
            format!(
                "<instructions path=\"{}\">\n{text}\n</instructions>",
                path.display()
            )
        }));
        parts.push(format!(
            "Working directory: {}",
            scratch.path(cwd).display()
        ));
        parts.join("\n\n")
    }

    /// All of the scratch directory is trusted.
    const ALL: &[(&str, bool)] = &[("", true)];

    #[test]
    fn the_instructions_go_from_the_user_to_the_working_directory() {
        let scratch = Scratch::new("instructions");
        let text = |cwd: &str| built(&scratch, cwd, ALL).0;
        let both = |cwd: &str, entries: &[(&str, bool)]| {
            let (prompt, left) = built(&scratch, cwd, entries);
            (prompt, links(left))
        };
        // Above the root of the repository.
        scratch.write("AGENTS.md", "above");
        // `.git` is a file in a worktree.
        scratch.write("repo/.git", "gitdir: elsewhere");
        scratch.directory("repo/a/b");
        let none = expected(&scratch, PROMPT, &[], "repo/a/b");
        assert_eq!(both("repo/a/b", ALL), (none, Vec::new()));

        scratch.write("user/CLAUDE.md", "mine\n");
        let users = [("user/CLAUDE.md", "mine")];
        let users = expected(&scratch, PROMPT, &users, "repo/a/b");
        assert_eq!(text("repo/a/b"), users);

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
        let nested = expected(&scratch, PROMPT, &files, "repo/a/b");
        assert_eq!(text("repo/a/b"), nested);
        // Without trust, the user's alone.
        let users = expected(&scratch, PROMPT, &files[..1], "repo/a/b");
        assert_eq!(both("repo/a/b", &[]), (users, Vec::new()));

        scratch.write("repo/linked/AGENTS.md", "once");
        scratch.link("repo/linked/CLAUDE.md", "repo/linked/AGENTS.md");
        let files = [
            ("user/AGENTS.md", "mine too"),
            ("repo/AGENTS.md", "root"),
            ("repo/linked/AGENTS.md", "once"),
        ];
        let linked = expected(&scratch, PROMPT, &files, "repo/linked");
        assert_eq!(text("repo/linked"), linked);

        // Without `.git`, only the working directory counts.
        scratch.write("plain/AGENTS.md", "not this");
        scratch.write("plain/x/AGENTS.md", "here");
        let files = [
            ("user/AGENTS.md", "mine too"),
            ("plain/x/AGENTS.md", "here"),
        ];
        let alone = expected(&scratch, PROMPT, &files, "plain/x");
        assert_eq!(text("plain/x"), alone);
    }

    #[test]
    fn system_md_is_the_trusted_project_s_else_the_user_s() {
        let scratch = Scratch::new("system");
        scratch.write("repo/.git/HEAD", "");
        scratch.directory("repo/a");
        // Above the root of the repository, so never looked for.
        scratch.write(".fi/SYSTEM.md", "above");
        let base = |entries: &[(&str, bool)]| {
            let (prompt, left) = built(&scratch, "repo/a", entries);
            (prompt, links(left))
        };
        let holds = |text: &str| (expected(&scratch, text, &[], "repo/a"), Vec::new());

        assert_eq!(base(ALL), holds(PROMPT));
        scratch.write("user/SYSTEM.md", " \n");
        assert_eq!(base(ALL), holds(PROMPT));
        scratch.write("user/SYSTEM.md", "the user's\n");
        assert_eq!(base(ALL), holds("the user's"));

        scratch.write("repo/.fi/SYSTEM.md", "the root's");
        assert_eq!(base(&[]), holds("the user's"));
        assert_eq!(base(&[("repo", false)]), holds("the user's"));
        assert_eq!(base(ALL), holds("the root's"));

        scratch.write("repo/a/.fi/SYSTEM.md", "\n");
        assert_eq!(base(ALL), holds("the root's"));
        scratch.write("repo/a/.fi/SYSTEM.md", "the nearest");
        assert_eq!(base(ALL), holds("the nearest"));
        // Nothing comes from a directory that is not trusted.
        assert_eq!(base(&[("", true), ("repo/a", false)]), holds("the root's"));
        assert_eq!(base(&[("", false), ("repo/a", true)]), holds("the nearest"));
    }

    #[test]
    fn append_system_md_comes_after_the_prompt_that_is_used() {
        let scratch = Scratch::new("append");
        scratch.write("repo/.git/HEAD", "");
        scratch.directory("repo/a");
        // Above the root of the repository, so never looked for.
        scratch.write(".fi/APPEND_SYSTEM.md", "above");
        scratch.write("repo/AGENTS.md", "agents");
        let text = |entries: &[(&str, bool)]| built(&scratch, "repo/a", entries).0;
        let holds = |base: &str, added: &str| {
            let base = format!("{}\n\n{added}", base.trim_end());
            expected(&scratch, &base, &[("repo/AGENTS.md", "agents")], "repo/a")
        };

        scratch.write("user/APPEND_SYSTEM.md", " \n");
        let none = expected(&scratch, PROMPT, &[("repo/AGENTS.md", "agents")], "repo/a");
        assert_eq!(text(ALL), none);
        scratch.write("user/APPEND_SYSTEM.md", "the user's\n");
        assert_eq!(text(ALL), holds(PROMPT, "the user's"));

        // Only the nearest, with whichever `SYSTEM.md`.
        scratch.write("repo/.fi/APPEND_SYSTEM.md", "the root's");
        assert_eq!(text(ALL), holds(PROMPT, "the root's"));
        scratch.write("user/SYSTEM.md", "short");
        assert_eq!(text(ALL), holds("short", "the root's"));
        scratch.write("repo/a/.fi/APPEND_SYSTEM.md", "the nearest");
        assert_eq!(text(ALL), holds("short", "the nearest"));
        let entries = [("", true), ("repo/a", false)];
        assert_eq!(text(&entries), holds("short", "the root's"));
        let users = expected(&scratch, "short\n\nthe user's", &[], "repo/a");
        assert_eq!(text(&[]), users);
    }

    #[test]
    fn each_file_of_a_project_needs_trust() {
        let files = [
            ("repo/AGENTS.md", "agents"),
            ("repo/CLAUDE.md", "claude"),
            ("repo/.fi/SYSTEM.md", "system"),
            ("repo/.fi/APPEND_SYSTEM.md", "append"),
        ];
        for (file, text) in files {
            let scratch = Scratch::new("kinds");
            scratch.directory("repo/.git");
            let taken = |entries: &[(&str, bool)]| {
                let (prompt, left) = built(&scratch, "repo", entries);
                assert_eq!(links(left), []);
                prompt.contains(text)
            };
            assert!(!taken(ALL), "{file}");
            scratch.write(file, text);
            assert!(taken(ALL), "{file}");
            assert!(!taken(&[]), "{file}");
            assert!(!taken(&[("repo", false)]), "{file}");
        }
    }

    #[test]
    fn a_link_that_leads_out_of_what_is_trusted_is_left_out_and_reported() {
        let scratch = Scratch::new("links");
        scratch.directory("repo/.git");
        scratch.write("outside/agents.md", "outside agents");
        scratch.write("outside/system.md", "outside system");
        scratch.link("repo/AGENTS.md", "outside/agents.md");
        scratch.link("repo/.fi/SYSTEM.md", "outside/system.md");
        let none = expected(&scratch, PROMPT, &[], "repo");
        let link = |file: &str, real: &str| (scratch.path(file), scratch.path(real));
        let both = |entries: &[(&str, bool)]| {
            let (prompt, left) = built(&scratch, "repo", entries);
            (prompt, links(left))
        };
        let left = vec![
            link("repo/.fi/SYSTEM.md", "outside/system.md"),
            link("repo/AGENTS.md", "outside/agents.md"),
        ];
        assert_eq!(both(&[("repo", true)]), (none.clone(), left));
        // Both ends are trusted.
        let entries = [("repo", true), ("outside", true)];
        let (prompt, left) = built(&scratch, "repo", &entries);
        assert!(prompt.starts_with("outside system\n"), "{prompt}");
        assert!(prompt.contains("outside agents"), "{prompt}");
        assert_eq!(links(left), []);
        // The place it leads to is, the project is not.
        assert_eq!(both(&[("outside", true)]), (none, Vec::new()));
    }

    #[test]
    fn the_instructions_below_the_working_directory_are_named() {
        let scratch = Scratch::new("nested");
        scratch.write("repo/.git/AGENTS.md", "git's");
        scratch.write("repo/.gitignore", "built/\n");
        for name in [
            "repo/AGENTS.md",
            "repo/b/AGENTS.md",
            "repo/b/CLAUDE.md",
            "repo/a/deep/CLAUDE.md",
            "repo/.github/AGENTS.md",
            "repo/built/AGENTS.md",
            "repo/no/AGENTS.md",
            "outside/AGENTS.md",
        ] {
            scratch.write(name, name);
        }
        scratch.link("repo/out/AGENTS.md", "outside/AGENTS.md");
        let listed = |cwd: &str, entries: &[(&str, bool)]| {
            let (prompt, left) = built(&scratch, cwd, entries);
            let names: Vec<String> = prompt
                .lines()
                .filter_map(|line| line.strip_prefix("- "))
                .map(str::to_owned)
                .collect();
            assert_eq!(names.is_empty(), !prompt.contains("Some directories"));
            (names, links(left))
        };
        let out = (
            scratch.path("repo/out/AGENTS.md"),
            scratch.path("outside/AGENTS.md"),
        );
        let near = [".github/AGENTS.md", "b/AGENTS.md", "a/deep/CLAUDE.md"];
        let (names, left) = listed("repo", &[("repo", true), ("repo/no", false)]);
        assert_eq!(names, near);
        assert_eq!(left, [out]);
        assert_eq!(listed("repo/a", ALL).0, ["deep/CLAUDE.md"]);
        assert_eq!(listed("repo/b", ALL).0, [""; 0]);
        assert_eq!(listed("repo", &[]), (Vec::new(), Vec::new()));
        // Not a repository.
        assert_eq!(listed("", ALL).0, [""; 0]);
        // Their text is not in the prompt, and they come before the skills.
        scratch.write("user/skills/s/SKILL.md", "---\ndescription: d\n---\n");
        let prompt = built(&scratch, "repo", ALL).0;
        assert!(!prompt.contains("repo/b/AGENTS.md\n</"), "{prompt}");
        assert!(prompt.find("Some directories") < prompt.find("Skills are"));
        assert!(prompt.find("</instructions>") < prompt.find("Some directories"));
    }

    #[test]
    fn only_the_nearest_instructions_are_named_when_there_are_many() {
        for (count, last) in [
            (100_u8, "- d099/AGENTS.md"),
            (102, "- and 2 more, further down"),
        ] {
            let files: Vec<(PathBuf, PathBuf)> = (0..count)
                .map(|number| (format!("/r/d{number:03}/AGENTS.md").into(), PathBuf::new()))
                .collect();
            let list = list(Path::new("/r"), &files).unwrap();
            assert_eq!(list.lines().last(), Some(last));
            assert_eq!(list.matches("/AGENTS.md").count(), 100);
        }
    }

    /// Starts a session in `scratch`, which is also its working directory.
    async fn session(
        scratch: &Path,
        trust: &Trust,
    ) -> Result<fi_store::Session, crate::StartError> {
        let store = Store::open(&scratch.join("data")).unwrap();
        let user = scratch.join("user");
        let new = NewSession {
            workspace: &crate::Workspace::new(scratch, []),
            user: &user,
            skills: &[scratch.join("user/skills")],
            trust,
            specs: &[],
            effort: Effort::High,
            call: None,
        };
        let started = start(store, new, &Extensions::default()).await;
        started.map(|started| started.0)
    }

    #[test]
    fn the_skills_go_after_the_instructions_from_the_user_s_places_and_the_project() {
        let scratch = Scratch::new("prompt-skills");
        scratch.directory("repo/.git");
        scratch.directory("repo/a");
        scratch.write("repo/AGENTS.md", "root");
        let skill = |directory: &str, description: &str| {
            let text = format!("---\ndescription: {description}\n---\n");
            scratch.write(&format!("{directory}/SKILL.md"), text);
        };
        // Made out of the order of the list.
        skill("repo/a/.agents/skills/near", "near");
        skill("repo/.agents/skills/far", "far");
        skill("repo/.agents/skills/mine", "not this");
        skill("home/skills/shared", "shared");
        skill("home/skills/mine", "not this");
        skill("user/skills/mine", "mine");
        let listed = |entries: &[(&str, bool)]| {
            let (prompt, left) = built(&scratch, "repo/a", entries);
            assert_eq!(links(left), []);
            let names: Vec<String> = prompt
                .lines()
                .filter_map(|line| line.strip_prefix("- ")?.split_once(':'))
                .map(|(name, _)| name.to_owned())
                .collect();
            (names, prompt)
        };
        let (names, prompt) = listed(ALL);
        assert_eq!(names, ["mine", "shared", "far", "near"]);
        let parts: Vec<&str> = prompt.split("\n\n").collect();
        let [.., instructions, introduction, list, directory] = *parts else {
            panic!("{prompt}");
        };
        assert!(instructions.ends_with("</instructions>"), "{prompt}");
        assert!(introduction.starts_with("Skills are "), "{prompt}");
        assert_eq!(list.lines().count(), 4, "{prompt}");
        assert!(directory.starts_with("Working directory: "), "{prompt}");
        // A `SYSTEM.md` does not remove the list.
        scratch.write("user/SYSTEM.md", "short");
        assert_eq!(listed(ALL).0, names);
        // Without trust, the user's alone.
        assert_eq!(listed(&[]).0, ["mine", "shared"]);
        assert_eq!(
            listed(&[("repo", true), ("repo/a", false)]).0,
            ["mine", "shared", "far"]
        );
    }

    #[test]
    fn a_skill_of_a_project_that_cannot_be_used_is_left_out_with_its_reason() {
        let scratch = Scratch::new("prompt-skills-left");
        scratch.directory("repo/.git");
        scratch.write("outside/SKILL.md", "---\ndescription: d\n---\n");
        scratch.link("repo/.agents/skills/linked", "outside");
        let (prompt, left) = built(&scratch, "repo", &[("repo", true)]);
        assert_eq!(prompt, expected(&scratch, PROMPT, &[], "repo"));
        let file = scratch.path("repo/.agents/skills/linked");
        assert!(
            matches!(
                *left,
                [LeftOut::Skill { ref path, reason: SkillError::Untrusted(_) }] if *path == file
            ),
            "{left:?}"
        );
    }

    #[test]
    fn what_was_loaded_is_named_in_the_order_of_the_prompt() {
        let scratch = Scratch::new("loaded");
        let (cwd, user) = (scratch.path("repo"), scratch.path("user"));
        let places = [scratch.path("user/skills")];
        let loaded = || {
            let trust = scratch.trust(&[("repo", true)]);
            let (_, loaded) = prompt(&cwd, &user, &places, &trust).unwrap();
            (loaded.context, loaded.skills)
        };
        scratch.directory("repo/.git");
        assert_eq!(loaded(), (Vec::new(), Vec::new()));
        for file in [
            "user/SYSTEM.md",
            "repo/.fi/APPEND_SYSTEM.md",
            "user/AGENTS.md",
            "repo/CLAUDE.md",
        ] {
            scratch.write(file, "text");
        }
        scratch.write("user/skills/s/SKILL.md", "---\ndescription: d\n---\n");
        // The prompt names it, and does not hold its text.
        scratch.write("repo/below/AGENTS.md", "text");
        let context = [
            "user/SYSTEM.md",
            "repo/.fi/APPEND_SYSTEM.md",
            "user/AGENTS.md",
            "repo/CLAUDE.md",
        ];
        let context = context.map(|file| scratch.path(file)).to_vec();
        assert_eq!(loaded(), (context, vec!["s".to_owned()]));
    }

    #[tokio::test]
    async fn the_prompt_is_stored_once() {
        let scratch = Scratch::new("stored");
        scratch.write("AGENTS.md", "before");
        let skill = "user/skills/a/SKILL.md";
        scratch.write(skill, "---\ndescription: listed before\n---\n");
        let session = session(scratch.root(), &scratch.trust(ALL)).await.unwrap();
        scratch.write("AGENTS.md", "after");
        scratch.write(skill, "---\ndescription: listed after\n---\n");
        let mut stored: Vec<u8> = Vec::new();
        let store = Store::open(&scratch.root().join("data")).unwrap();
        store.export(session.id(), &mut stored).unwrap();
        let file = String::from_utf8(stored).unwrap();
        let header: Value = serde_json::from_str(file.lines().next().unwrap()).unwrap();
        let system = header["system"].as_str().unwrap();
        assert_eq!(system, session.preamble().system);
        assert!(system.contains("listed before"), "{system}");
        assert!(
            system.contains("before") && !file.contains("after"),
            "{file}"
        );
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_read_leaves_no_session() {
        let scratch = Scratch::new("unreadable");
        let trust = scratch.trust(ALL);
        let agents = scratch.path("AGENTS.md");
        fs::create_dir_all(&agents).unwrap();
        let error = session(scratch.root(), &trust).await.map(drop).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("cannot read {}", agents.display())
        );
        fs::remove_dir(&agents).unwrap();
        // A link to itself.
        let own = scratch.path(".fi/SYSTEM.md");
        scratch.link(".fi/SYSTEM.md", ".fi/SYSTEM.md");
        let error = session(scratch.root(), &trust).await.map(drop).unwrap_err();
        assert_eq!(error.to_string(), format!("cannot read {}", own.display()));
        fs::remove_file(&own).unwrap();
        assert_eq!(session(scratch.root(), &trust).await.unwrap().id(), 1);
    }
}
