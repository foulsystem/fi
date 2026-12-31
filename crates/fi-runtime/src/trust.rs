// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Which projects the user trusts, from the entries of `trust.json`, and what a project without a
//! decision would give. Nothing here reads or writes that file.

use std::{
    fs,
    path::{Path, PathBuf},
};

use globset::{GlobBuilder, GlobMatcher};

use crate::{
    skills::{self, Owner},
    system,
};

/// Why the entries could not be used.
#[derive(Debug, thiserror::Error)]
pub enum TrustError {
    /// An entry is relative.
    #[error("`{0}` is neither absolute nor starts with ~/")]
    Relative(String),
    /// An entry starts with `~/`, and there is no home directory.
    #[error("cannot find the home directory for `{0}`")]
    NoHome(String),
    /// The wildcards of an entry do not parse.
    #[error("`{entry}` is not a pattern")]
    Pattern {
        /// The entry.
        entry: String,
        /// What is wrong with it.
        #[source]
        source: globset::Error,
    },
    /// An entry with wildcards leads through a link to a path that they cannot be added to.
    #[error("the real path of `{0}` is not UTF-8")]
    NotUnicode(String),
}

/// What the user decided about directories and all that is below them.
#[derive(Debug, Clone, Default)]
pub struct Trust {
    entries: Vec<(Pattern, bool)>,
}

/// The directories an entry names, by their real paths.
#[derive(Debug, Clone)]
enum Pattern {
    Plain(PathBuf),
    Wildcard(GlobMatcher),
}

impl Trust {
    /// From the entries, each a path or a pattern with whether it is trusted. `home` replaces a
    /// leading `~`.
    ///
    /// # Errors
    ///
    /// When an entry is relative or its wildcards do not parse.
    pub fn new(
        entries: impl IntoIterator<Item = (String, bool)>,
        home: Option<&Path>,
    ) -> Result<Self, TrustError> {
        let entries = entries
            .into_iter()
            .map(|(entry, trusted)| Ok((pattern(&entry, home)?, trusted)))
            .collect::<Result<_, TrustError>>()?;
        Ok(Self { entries })
    }

    /// What is decided for `real`, a real path: by the entries that name it, else by those of the
    /// nearest directory above that some entry names. At one directory, a plain path wins over
    /// wildcards, and `false` over `true`.
    #[must_use]
    pub fn decision(&self, real: &Path) -> Option<bool> {
        real.ancestors().find_map(|directory| {
            self.entries
                .iter()
                .filter_map(|&(ref pattern, trusted)| match *pattern {
                    Pattern::Plain(ref path) => (path == directory).then_some((false, trusted)),
                    Pattern::Wildcard(ref glob) => {
                        glob.is_match(directory).then_some((true, trusted))
                    }
                })
                // A plain path sorts before a wildcard, and `false` before `true`.
                .min()
                .map(|(_, trusted)| trusted)
        })
    }

    /// Whether the real path `real` is trusted.
    pub(crate) fn covers(&self, real: &Path) -> bool {
        self.decision(real) == Some(true)
    }

    /// Trusts `real`, a real path, for as long as this value lives.
    pub fn allow(&mut self, real: &Path) {
        self.entries.push((Pattern::Plain(real.to_owned()), true));
    }

    /// The entry that names `path` and no other, or `None` when it is not UTF-8.
    #[must_use]
    pub fn entry(path: &Path) -> Option<String> {
        path.to_str().map(escape)
    }
}

/// `path` with its wildcards made plain.
fn escape(path: &str) -> String {
    // `globset::escape` leaves `\`, which would make the next character plain.
    globset::escape(path).replace('\\', "[\\]")
}

/// Parses an entry. The names before its first wildcard are followed through their links, as
/// the paths it is compared to are.
fn pattern(entry: &str, home: Option<&Path>) -> Result<Pattern, TrustError> {
    let (top, below) = match entry.strip_prefix("~/") {
        Some(below) => match home {
            Some(home) => (home, below),
            None => return Err(TrustError::NoHome(entry.to_owned())),
        },
        None if entry.starts_with('/') => (Path::new("/"), entry),
        None => return Err(TrustError::Relative(entry.to_owned())),
    };
    let mut names = below
        .split('/')
        .filter(|name| !matches!(*name, "" | "."))
        .peekable();
    let mut literal: PathBuf = top.to_owned();
    while let Some(name) = names.peek().and_then(|name| plain(name)) {
        literal.push(name);
        names.next();
    }
    // What does not exist stays as written, and matches nothing.
    let literal = fs::canonicalize(&literal).unwrap_or(literal);
    let wildcards: Vec<&str> = names.collect();
    if wildcards.is_empty() {
        return Ok(Pattern::Plain(literal));
    }
    let Some(literal) = literal.to_str() else {
        return Err(TrustError::NotUnicode(entry.to_owned()));
    };
    let literal = escape(literal);
    let glob = format!("{}/{}", literal.trim_end_matches('/'), wildcards.join("/"));
    let glob = GlobBuilder::new(&glob)
        .literal_separator(true)
        .build()
        .map_err(|source| TrustError::Pattern {
            entry: entry.to_owned(),
            source,
        })?;
    Ok(Pattern::Wildcard(glob.compile_matcher()))
}

/// The one name that `name` matches, unless it holds a wildcard.
fn plain(name: &str) -> Option<String> {
    let mut literal = String::with_capacity(name.len());
    let mut characters = name.chars();
    while let Some(character) = characters.next() {
        match character {
            '\\' => literal.push(characters.next()?),
            // A class of one character, as `escape` writes them.
            '[' => match (characters.next()?, characters.next()?) {
                (only, ']') if !matches!(only, '!' | '^') => literal.push(only),
                _ => return None,
            },
            '*' | '?' | '{' | '}' => return None,
            other => literal.push(other),
        }
    }
    Some(literal)
}

/// What a new session would take from its project, were it trusted.
#[derive(Debug, PartialEq, Eq)]
pub struct Undecided {
    /// The real path of the root of the repository.
    pub root: PathBuf,
    /// Its `SYSTEM.md`, `APPEND_SYSTEM.md` and instructions, relative to the root.
    pub files: Vec<PathBuf>,
    /// How many directories below the working directory have instructions of their own.
    pub nested: usize,
    /// How many of its skills the list would get.
    pub skills: usize,
}

/// What a new session in `cwd` would take, once trusted, from the directories of its project that
/// `trust` has no decision for. `None` when there is nothing of that. `user_skills` are the
/// user's places of skills, whose names the project cannot take.
#[must_use]
pub fn undecided(cwd: &Path, user_skills: &[PathBuf], trust: &Trust) -> Option<Undecided> {
    let project: Vec<&Path> = system::project(cwd);
    let top: &Path = project.last()?;
    let root = fs::canonicalize(top).ok()?;
    let decided = |directory: &Path| {
        let real = fs::canonicalize(directory).ok()?;
        trust.decision(&real)
    };
    // Whether trusting the root would get this file taken.
    let would = |real: &Path| {
        trust
            .decision(real)
            .unwrap_or_else(|| real.starts_with(&root))
    };
    let mut files: Vec<PathBuf> = Vec::new();
    // Of each, only the nearest that is taken counts.
    for name in [system::SYSTEM, system::APPEND] {
        for directory in &project {
            let file = directory.join(system::PROJECT_DIRECTORY).join(name);
            let Ok(real) = fs::canonicalize(&file) else {
                continue;
            };
            match decided(directory) {
                Some(true) if trust.covers(&real) => break,
                None if would(&real) => {
                    files.push(file);
                    break;
                }
                Some(_) | None => {}
            }
        }
    }
    for directory in project.iter().rev() {
        // What cannot be looked at fails the session later, if it is trusted.
        if decided(directory).is_none()
            && let Ok(Some((file, real))) = system::instructions(directory)
            && would(&real)
        {
            files.push(file);
        }
    }
    let files: Vec<PathBuf> = files
        .into_iter()
        .map(|file| file.strip_prefix(top).map(Path::to_owned).unwrap_or(file))
        .collect();
    // What is decided about `cwd` holds below it.
    let nested = if decided(cwd).is_none() {
        let files = system::nested(cwd).unwrap_or_default();
        files.iter().filter(|found| would(&found.1)).count()
    } else {
        0
    };
    let places = user_skills
        .iter()
        .map(|place| (place.clone(), Owner::User))
        .chain(project.iter().rev().filter_map(|directory| {
            let owner = match decided(directory) {
                Some(true) => Owner::Trusted,
                Some(false) => return None,
                None => Owner::Undecided,
            };
            Some((directory.join(skills::PROJECT_SKILLS), owner))
        }));
    let found = skills::find(places, |owner, real| match owner {
        Owner::User => true,
        Owner::Trusted => trust.covers(real),
        Owner::Undecided => would(real),
    });
    let skills = found
        .listed
        .iter()
        .filter(|skill| skill.owner == Owner::Undecided)
        .count();
    (!files.is_empty() || nested > 0 || skills > 0).then_some(Undecided {
        root,
        files,
        nested,
        skills,
    })
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use super::{Trust, TrustError, Undecided, undecided};
    use crate::scratch::Scratch;

    /// The trust of one entry, with `home` for `~`.
    fn one(entry: &str, home: &Path) -> Trust {
        Trust::new([(entry.to_owned(), true)], Some(home)).unwrap()
    }

    #[test]
    fn an_entry_covers_what_is_below_the_directories_it_names() {
        let scratch = Scratch::new("trust-entries");
        for directory in ["a/b/c", "a/bc", "w/x/fi", "w/y/z/fi"] {
            scratch.directory(directory);
        }
        scratch.link("to-a", "a");
        let root = scratch.root().to_str().unwrap();
        for (entry, path, covered) in [
            ("a", "a/b/c", true),
            ("a/b", "a/bc", false),
            ("a/b/", "a/b/c", true),
            ("to-a", "a/b", true),
            ("to-a/b", "a/b/c", true),
            ("gone", "a", false),
            ("gone/*", "a", false),
            ("w/*/fi", "w/x/fi", true),
            ("w/*/fi", "w/y/z/fi", false),
            ("w/**/fi", "w/y/z/fi", true),
            ("w/?", "w/x/fi", true),
            ("w/{x,q}/fi", "w/x/fi", true),
            ("w/[qy]/z", "w/y/z/fi", true),
            ("w/[qy]/z", "w/x/fi", false),
            ("to-a/*/c", "a/b/c", true),
            ("to-*/b", "a/b", false),
            ("w/*", "w", false),
            ("w/**", "w", false),
            ("w/**", "w/y/z", true),
        ] {
            let trust = one(&format!("{root}/{entry}"), scratch.root());
            let decision = trust.decision(&scratch.path(path));
            assert_eq!(decision, covered.then_some(true), "{entry} {path}");
            // The same from the home directory.
            let trust = one(&format!("~/{entry}"), scratch.root());
            let decision = trust.decision(&scratch.path(path));
            assert_eq!(decision, covered.then_some(true), "~/{entry} {path}");
        }
        // The home directory goes through its links too, and its name is no pattern.
        let trust = one("~/b", &scratch.path("to-a"));
        assert_eq!(trust.decision(&scratch.path("a/b")), Some(true));
        scratch.directory("[h]/b");
        let trust = one("~/*", &scratch.path("[h]"));
        assert_eq!(trust.decision(&scratch.path("[h]/b")), Some(true));
    }

    #[test]
    fn the_nearest_directory_decides_then_a_plain_path_then_false() {
        let scratch = Scratch::new("trust-nearest");
        scratch.directory("a/b/c");
        scratch.link("to-b", "a/b");
        for (entries, decided) in [
            (&[("a", true), ("a/b", false)][..], false),
            (&[("a", false), ("a/b", true)], true),
            // A wildcard nearer than a plain path.
            (&[("a", true), ("a/*", false)], false),
            (&[("a/b", true), ("a/*", false)], true),
            (&[("a/*", true), ("a/b", false)], false),
            (&[("a/*", true), ("a/?", false)], false),
            (&[("a/?", false), ("a/*", true)], false),
            (&[("a/b", true), ("to-b", false)], false),
            (&[("to-b", false), ("a/b", true)], false),
        ] {
            let trust = scratch.trust(entries);
            let decision = trust.decision(&scratch.path("a/b/c"));
            assert_eq!(decision, Some(decided), "{entries:?}");
        }
    }

    #[test]
    fn an_entry_that_is_relative_or_does_not_parse_is_quoted() {
        let new = |entry: &str, home: Option<&Path>| {
            Trust::new([(entry.to_owned(), true)], home).unwrap_err()
        };
        let home = Path::new("/home/a");
        for entry in ["src/a", "~", "~other/a", "", "*"] {
            let error = new(entry, Some(home));
            assert!(matches!(error, TrustError::Relative(_)), "{error:?}");
            assert!(error.to_string().contains(&format!("`{entry}`")), "{error}");
        }
        for entry in [
            "/a/[", "/a/[!]", "/a/[^]", "/a/{x", "/a/x}", "/a/[z-a]", "~/a\\",
        ] {
            let error = new(entry, Some(home));
            assert!(matches!(error, TrustError::Pattern { .. }), "{error:?}");
            assert!(error.to_string().contains(&format!("`{entry}`")), "{error}");
        }
        let error = new("~/a", None);
        assert!(matches!(error, TrustError::NoHome(_)), "{error:?}");
    }

    #[test]
    fn a_saved_path_names_itself_and_no_other() {
        let scratch = Scratch::new("trust-escape");
        for (name, other) in [
            ("a*", "ab"),
            ("a?", "ac"),
            ("[d]", "d"),
            ("{e}", "e"),
            ("f\\g", "fg"),
            ("[!h]", "i"),
            ("j]", "j"),
            ("k[", "k"),
            ("[\\", "\\"),
        ] {
            scratch.directory(name);
            scratch.directory(other);
            let entry = Trust::entry(&scratch.path(name)).unwrap();
            let trust = one(&entry, scratch.root());
            assert_eq!(trust.decision(&scratch.path(name)), Some(true), "{entry}");
            assert_eq!(trust.decision(&scratch.path(other)), None, "{entry}");
            // Plain, so it wins over a wildcard.
            let root = Trust::entry(scratch.root()).unwrap();
            for trusted in [true, false] {
                let both = [(entry.clone(), trusted), (format!("{root}/*"), !trusted)];
                let trust = Trust::new(both, None).unwrap();
                let decision = trust.decision(&scratch.path(name));
                assert_eq!(decision, Some(trusted), "{entry}");
            }
        }
    }

    #[test]
    fn what_is_allowed_holds_for_all_below_it() {
        let mut trust = Trust::default();
        trust.allow(Path::new("/a"));
        assert_eq!(trust.decision(Path::new("/a/b")), Some(true));
        assert_eq!(trust.decision(Path::new("/b")), None);
    }

    const NOTHING: [&str; 0] = [];

    /// The files `undecided` names in `cwd` of `scratch`.
    fn waiting(scratch: &Scratch, cwd: &str, entries: &[(&str, bool)]) -> Vec<String> {
        let places = [scratch.path("user/skills")];
        let found = undecided(&scratch.path(cwd), &places, &scratch.trust(entries));
        let Some(Undecided {
            root,
            files,
            nested,
            skills,
        }) = found
        else {
            return Vec::new();
        };
        assert_eq!(root, scratch.path("repo"));
        let mut named: Vec<String> = files
            .iter()
            .map(|file| file.display().to_string())
            .collect();
        if nested > 0 {
            named.push(format!("{nested} nested"));
        }
        if skills > 0 {
            named.push(format!("{skills} skills"));
        }
        named
    }

    #[test]
    fn a_project_without_a_decision_names_what_it_would_give() {
        let scratch = Scratch::new("trust-undecided");
        scratch.directory("repo/.git");
        scratch.directory("repo/a/b");
        assert_eq!(
            undecided(&scratch.path("repo/a/b"), &[], &Trust::default()),
            None
        );
        // Above the root, and the user's own.
        scratch.write("AGENTS.md", "above");
        scratch.write("user/AGENTS.md", "mine");
        assert_eq!(
            undecided(&scratch.path("repo/a/b"), &[], &Trust::default()),
            None
        );

        scratch.write("repo/AGENTS.md", "root");
        assert_eq!(waiting(&scratch, "repo/a/b", &[]), ["AGENTS.md"]);
        scratch.write("repo/a/CLAUDE.md", "a");
        scratch.write("repo/.fi/SYSTEM.md", "system");
        let all = [".fi/SYSTEM.md", "AGENTS.md", "a/CLAUDE.md"];
        assert_eq!(waiting(&scratch, "repo/a/b", &[]), all);

        // From the root, those below are counted.
        let below = [".fi/SYSTEM.md", "AGENTS.md", "1 nested"];
        assert_eq!(waiting(&scratch, "repo", &[]), below);
        let entries = [("repo/a", false)];
        assert_eq!(waiting(&scratch, "repo", &entries), below[..2]);

        // Decided either way, at the root or above.
        for entry in ["repo", ""] {
            for trusted in [true, false] {
                let entries = [(entry, trusted)];
                assert_eq!(waiting(&scratch, "repo/a/b", &entries), NOTHING);
            }
        }
        // What is decided below the root is not asked about.
        for trusted in [true, false] {
            let entries = [("repo/a", trusted)];
            let rest = [".fi/SYSTEM.md", "AGENTS.md"];
            assert_eq!(waiting(&scratch, "repo/a/b", &entries), rest);
        }
        // A `SYSTEM.md` that is taken already hides those above it.
        scratch.write("repo/a/.fi/SYSTEM.md", "nearest");
        let entries = [("repo/a", true)];
        assert_eq!(waiting(&scratch, "repo/a/b", &entries), ["AGENTS.md"]);
        // An `APPEND_SYSTEM.md` is looked for apart from it.
        scratch.write("repo/.fi/APPEND_SYSTEM.md", "more");
        let rest = [".fi/APPEND_SYSTEM.md", "AGENTS.md"];
        assert_eq!(waiting(&scratch, "repo/a/b", &entries), rest);
    }

    #[test]
    fn instructions_below_are_enough_to_ask() {
        let scratch = Scratch::new("trust-undecided-nested");
        scratch.directory("repo/.git");
        scratch.write("repo/a/AGENTS.md", "a");
        assert_eq!(waiting(&scratch, "repo", &[]), ["1 nested"]);
        assert_eq!(waiting(&scratch, "repo", &[("repo", false)]), NOTHING);
    }

    #[test]
    fn the_skills_that_the_list_would_get_are_counted() {
        let scratch = Scratch::new("trust-undecided-skills");
        scratch.directory("repo/.git");
        scratch.directory("repo/a");
        let skill = |name: &str, head: &str| {
            let text = format!("---\n{head}\n---\n");
            scratch.write(&format!("{name}/SKILL.md"), text);
        };
        // The user's, hidden and broken ones give nothing to ask about.
        skill("user/skills/mine", "description: d");
        skill("repo/.agents/skills/mine", "description: d");
        skill(
            "repo/.agents/skills/hidden",
            "disable-model-invocation: true",
        );
        skill("repo/.agents/skills/broken", "name: n");
        assert_eq!(waiting(&scratch, "repo/a", &[]), NOTHING);

        skill("repo/.agents/skills/b", "description: d");
        skill("repo/a/.agents/skills/c", "description: d");
        assert_eq!(waiting(&scratch, "repo/a", &[]), ["2 skills"]);
        assert_eq!(
            waiting(&scratch, "repo/a", &[("repo/a", true)]),
            ["1 skills"]
        );
        assert_eq!(waiting(&scratch, "repo/a", &[("repo", false)]), NOTHING);
    }

    #[test]
    fn a_system_md_that_leads_out_of_a_project_hides_none_above_it() {
        let scratch = Scratch::new("trust-undecided-system");
        scratch.directory("repo/.git");
        scratch.write("elsewhere.md", "outside");
        scratch.link("repo/a/.fi/SYSTEM.md", "elsewhere.md");
        assert_eq!(waiting(&scratch, "repo/a", &[]), NOTHING);
        scratch.write("repo/.fi/SYSTEM.md", "root");
        for entries in [&[][..], &[("repo/a", true)]] {
            assert_eq!(waiting(&scratch, "repo/a", entries), [".fi/SYSTEM.md"]);
        }
    }

    #[test]
    fn a_link_that_leads_out_of_a_project_is_not_something_trust_would_give() {
        let scratch = Scratch::new("trust-undecided-link");
        scratch.directory("repo/.git");
        scratch.write("elsewhere.md", "outside");
        scratch.link("repo/AGENTS.md", "elsewhere.md");
        assert_eq!(waiting(&scratch, "repo", &[]), NOTHING);
        // Unless the place it leads to is trusted: the project still has to be.
        let entries = [("elsewhere.md", true)];
        assert_eq!(waiting(&scratch, "repo", &entries), ["AGENTS.md"]);
        // A link within the project.
        fs::remove_file(scratch.path("repo/AGENTS.md")).unwrap();
        scratch.write("repo/docs/agents.md", "inside");
        scratch.link("repo/AGENTS.md", "repo/docs/agents.md");
        assert_eq!(waiting(&scratch, "repo", &[]), ["AGENTS.md"]);
    }
}
