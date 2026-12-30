// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The skills: the directories that hold a `SKILL.md`, below the places skills come from, and
//! their list in the system prompt.

use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, Read as _},
    path::{Path, PathBuf},
    str,
};

use serde_json::Value;

/// The place of the skills of a directory of a project.
pub(crate) const PROJECT_SKILLS: &str = ".agents/skills";

/// The file that makes its directory a skill.
const FILE: &str = "SKILL.md";
/// How far below a place a skill is looked for. It ends links that lead to a directory above.
const DEPTH: usize = 8;
/// The most bytes of a file that its head may take.
const HEAD: u16 = 16_384;
/// What the model is told of the list.
const INTRODUCTION: &str = "Skills are instructions for some kinds of task. When a task matches \
    a description, read the file before you start, and again if its text is no longer in your \
    context. Paths in a skill start at its directory.";

/// Why a skill is not used.
#[derive(Debug, thiserror::Error)]
pub enum SkillError {
    /// Its file cannot be found or read.
    #[error("cannot read it: {0}")]
    Read(#[from] io::Error),
    /// It leads to what is not trusted.
    #[error("it links to {}, which is not trusted", .0.display())]
    Untrusted(PathBuf),
    /// Its file has no head.
    #[error("it does not start with a line `---`")]
    NoStart,
    /// Its head is open or too long.
    #[error("no line `---` ends its head within 16 KiB")]
    NoEnd,
    /// Its head is not UTF-8.
    #[error("its head is not UTF-8")]
    NotUtf8(#[from] str::Utf8Error),
    /// Its head is not YAML, or more than a head needs.
    #[error("{0}")]
    Yaml(String),
    /// A key of its head holds something else than a text.
    #[error("`{0}` is not a text")]
    NotText(&'static str),
    /// `disable-model-invocation` holds something else.
    #[error("`disable-model-invocation` is neither true nor false")]
    NotBool,
    /// Its head does not say what it is for.
    #[error("it has no description")]
    NoDescription,
}

/// Whose skills a place holds, which decides what may be taken from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Owner {
    User,
    /// A trusted directory of the project.
    Trusted,
    /// A directory of the project without a decision.
    Undecided,
}

/// A skill of the list.
#[derive(Debug)]
pub(crate) struct Skill {
    pub(crate) name: String,
    description: String,
    file: PathBuf,
    pub(crate) owner: Owner,
}

/// What the places hold.
#[derive(Debug, Default)]
pub(crate) struct Skills {
    /// The skills to tell the model about, the first of each name.
    pub(crate) listed: Vec<Skill>,
    /// What cannot be used, and why.
    pub(crate) broken: Vec<(PathBuf, SkillError)>,
}

/// What the head of a skill says.
struct Head {
    /// Empty when it has none.
    name: String,
    description: String,
}

/// The skills below `places`, the one that wins first. `take` says whether the directory or the
/// file at a real path may be used.
pub(crate) fn find(
    places: impl IntoIterator<Item = (PathBuf, Owner)>,
    mut take: impl FnMut(Owner, &Path) -> bool,
) -> Skills {
    let mut skills = Skills::default();
    // The real directories walked: one reached twice counts once.
    let mut walked: HashSet<PathBuf> = HashSet::new();
    let mut names: HashSet<String> = HashSet::new();
    for (place, owner) in places {
        for file in files(
            &place,
            |real| take(owner, real),
            &mut walked,
            &mut skills.broken,
        ) {
            match load(&file, |real| take(owner, real)) {
                Ok(Some(Head {
                    mut name,
                    description,
                })) => {
                    if name.is_empty()
                        && let Some(directory) = file.parent().and_then(Path::file_name)
                    {
                        name = directory.to_string_lossy().into_owned();
                    }
                    if names.insert(name.clone()) {
                        skills.listed.push(Skill {
                            name,
                            description,
                            file,
                            owner,
                        });
                    }
                }
                Ok(None) => {}
                Err(reason) => skills.broken.push((file, reason)),
            }
        }
    }
    skills
}

/// The part of the system prompt that lists `skills`, when there are some.
pub(crate) fn list(skills: &[Skill]) -> Option<String> {
    if skills.is_empty() {
        return None;
    }
    let lines: Vec<String> = skills
        .iter()
        .map(|skill| {
            let file = skill.file.display();
            format!("- {}: {} ({file})", skill.name, skill.description)
        })
        .collect();
    Some(format!("{INTRODUCTION}\n\n{}", lines.join("\n")))
}

/// The `SKILL.md` of the skills below `place`, in the order of their paths. A directory that is not
/// taken is not looked into: a link in a project may lead to a whole disk.
fn files(
    place: &Path,
    mut take: impl FnMut(&Path) -> bool,
    walked: &mut HashSet<PathBuf>,
    broken: &mut Vec<(PathBuf, SkillError)>,
) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    let mut level: Vec<PathBuf> = Vec::new();
    if let Some(real) = real_directory(place) {
        if !take(&real) {
            broken.push((place.to_owned(), SkillError::Untrusted(real)));
        } else if walked.insert(real) {
            level.push(place.to_owned());
        }
    }
    // Level by level, so that a directory is walked by its shortest path.
    for _ in 0..DEPTH {
        let mut below: Vec<PathBuf> = Vec::new();
        for directory in level {
            let children = match children(&directory) {
                Ok(children) => children,
                Err(error) => {
                    broken.push((directory, error.into()));
                    continue;
                }
            };
            for child in children {
                let Some(real) = real_directory(&child) else {
                    continue;
                };
                if !take(&real) {
                    broken.push((child, SkillError::Untrusted(real)));
                    continue;
                }
                if !walked.insert(real) {
                    continue;
                }
                let file = child.join(FILE);
                // A link that leads nowhere is a skill too, and a broken one.
                if fs::symlink_metadata(&file).is_ok() {
                    found.push(file);
                } else {
                    below.push(child);
                }
            }
        }
        level = below;
    }
    found.sort();
    found
}

/// The real path of the directory at `path`, if there is one.
fn real_directory(path: &Path) -> Option<PathBuf> {
    fs::canonicalize(path).ok().filter(|real| real.is_dir())
}

/// What of `directory` may be or hold a skill, in the order of the names.
fn children(directory: &Path) -> io::Result<Vec<PathBuf>> {
    let mut children: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        if !name.as_encoded_bytes().starts_with(b".") && name != "node_modules" {
            children.push(entry.path());
        }
    }
    children.sort();
    Ok(children)
}

/// The head of the skill at `file`, or `None` when the model is not to be told of it.
fn load(file: &Path, take: impl FnOnce(&Path) -> bool) -> Result<Option<Head>, SkillError> {
    // The real path is what is checked and what is read.
    let real = fs::canonicalize(file)?;
    if !take(&real) {
        return Err(SkillError::Untrusted(real));
    }
    let mut start: Vec<u8> = Vec::new();
    // One byte more tells that there is more.
    File::open(&real)?
        .take(u64::from(HEAD) + 1)
        .read_to_end(&mut start)?;
    head(&start)
}

/// Parses the head of a file from its `start`, of at most one byte more than [`HEAD`].
fn head(start: &[u8]) -> Result<Option<Head>, SkillError> {
    let limit = usize::from(HEAD);
    let cut = start.len() > limit;
    let start = start.get(..limit).unwrap_or(start);
    let start = start.strip_prefix("\u{feff}".as_bytes()).unwrap_or(start);
    let mut lines = start.split_inclusive(|&byte| byte == b'\n');
    let Some(first) = lines.next().filter(|line| fence(line)) else {
        return Err(SkillError::NoStart);
    };
    let mut length: usize = first.len();
    for line in lines {
        // The last line of a cut start may not be whole.
        if fence(line) && (!cut || line.ends_with(b"\n")) {
            // With its first line, so that an error names the line of the file.
            let yaml = start.get(..length).unwrap_or(start);
            return keys(str::from_utf8(yaml)?);
        }
        length += line.len();
    }
    Err(SkillError::NoEnd)
}

/// Whether `line` starts or ends a head.
fn fence(line: &[u8]) -> bool {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line) == b"---"
}

/// Reads the keys of a head. Other keys than these are of other programs.
fn keys(yaml: &str) -> Result<Option<Head>, SkillError> {
    // A head is a few lines: aliases could make it take seconds.
    let options = serde_saphyr::options! {
        budget: serde_saphyr::budget! {
            max_aliases: 0,
            max_events: 1000,
        },
        with_snippet: false,
        // Else `n`, `no` or `on` would not be a text.
        strict_booleans: true,
    };
    let keys: Value = serde_saphyr::from_str_with_options(yaml, options)
        .map_err(|error| SkillError::Yaml(error.to_string()))?;
    match keys.get("disable-model-invocation") {
        None | Some(&Value::Null | &Value::Bool(false)) => {}
        Some(&Value::Bool(true)) => return Ok(None),
        Some(_) => return Err(SkillError::NotBool),
    }
    let name = text(&keys, "name")?;
    let description = text(&keys, "description")?;
    if description.is_empty() {
        return Err(SkillError::NoDescription);
    }
    Ok(Some(Head { name, description }))
}

/// The text of `key` on one line, empty when there is none.
fn text(keys: &Value, key: &'static str) -> Result<String, SkillError> {
    match keys.get(key) {
        None | Some(&Value::Null) => Ok(String::new()),
        Some(value) => match value.as_str() {
            Some(text) => Ok(text.split_whitespace().collect::<Vec<&str>>().join(" ")),
            None => Err(SkillError::NotText(key)),
        },
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{HEAD, Owner, SkillError, Skills, find, list};
    use crate::scratch::Scratch;

    /// The head of a skill that says `description`.
    fn described(description: &str) -> String {
        format!("---\ndescription: {description}\n---\nbody\n")
    }

    /// The skills of the places `names` of `scratch`, all taken.
    fn found(scratch: &Scratch, names: &[&str]) -> Skills {
        let places = names.iter().map(|name| (scratch.path(name), Owner::User));
        find(places, |_, _| true)
    }

    /// Each listed skill as `name description file`, the file relative to `scratch`.
    fn listed(scratch: &Scratch, skills: &Skills) -> Vec<String> {
        let relative = |file: &Path| file.strip_prefix(scratch.root()).unwrap().to_owned();
        skills
            .listed
            .iter()
            .map(|skill| {
                let file: PathBuf = relative(&skill.file);
                format!("{} {} {}", skill.name, skill.description, file.display())
            })
            .collect()
    }

    #[test]
    fn the_first_skill_of_a_name_wins_in_the_order_of_places_then_paths() {
        let scratch = Scratch::new("skills-order");
        // Made out of order.
        scratch.write("two/b/SKILL.md", described("third"));
        scratch.write("two/a/SKILL.md", "---\nname: b\ndescription: second\n---\n");
        scratch.write("one/z/SKILL.md", "---\nname: a\ndescription: first\n---\n");
        scratch.write(
            "two/c/SKILL.md",
            "---\nname: a\ndescription: not this\n---\n",
        );
        scratch.write("file", "a file where a place is expected");
        let skills = found(&scratch, &["gone", "file", "one", "two"]);
        assert_eq!(
            listed(&scratch, &skills),
            ["a first one/z/SKILL.md", "b second two/a/SKILL.md"]
        );
        assert!(skills.broken.is_empty(), "{:?}", skills.broken);
    }

    #[test]
    fn skills_are_found_at_any_depth_but_not_everywhere() {
        let scratch = Scratch::new("skills-depth");
        let skill = |directory: &str| {
            scratch.write(&format!("{directory}/SKILL.md"), described("d"));
        };
        skill("skills/group/nested");
        skill("skills/whole");
        skill("skills/whole/inside");
        skill("elsewhere/collection/linked");
        scratch.link("skills/collection", "elsewhere/collection");
        skill("skills/1/2/3/4/5/6/7/eight");
        skill("skills/1/2/3/4/5/6/7/8/nine");
        skill("skills/node_modules/package");
        skill("skills/.git/hidden");
        // Itself not a skill.
        skill("skills");
        scratch.link("skills/group/up", "skills");
        scratch.link("skills/group/above", "");
        scratch.link("skills/again", "skills/group/nested");
        let skills = found(&scratch, &["skills"]);
        let mut names: Vec<&str> = skills.listed.iter().map(|skill| &*skill.name).collect();
        names.sort_unstable();
        // `nested` is reached first by the shorter link.
        assert_eq!(names, ["again", "eight", "linked", "whole"]);
        assert!(skills.broken.is_empty(), "{:?}", skills.broken);
    }

    #[test]
    fn a_head_may_have_a_bom_crlf_and_more_keys_and_its_texts_become_one_line() {
        for (head, name, description) in [
            ("\u{feff}---\ndescription: d\n---\n", "dir", "d"),
            ("---\r\nname: n\r\ndescription: d\r\n---\r\nbody", "n", "d"),
            ("---\ndescription: d\n---", "dir", "d"),
            // Booleans in YAML 1.1.
            ("---\nname: n\ndescription: on\n---\n", "n", "on"),
            (
                "---\nname: ' two  words '\ndescription: |\n  a\n  b\n\n  c\n---\n",
                "two words",
                "a b c",
            ),
            (
                "---\nname: ''\ndescription: >\n  a\n  b\n---\n",
                "dir",
                "a b",
            ),
            (
                "---\nlicense: MIT\nmetadata:\n  a: [1]\ndescription: d\n\
                 disable-model-invocation: false\n---\n",
                "dir",
                "d",
            ),
        ] {
            let scratch = Scratch::new("skills-head");
            scratch.write("skills/dir/SKILL.md", head);
            let skills = found(&scratch, &["skills"]);
            let expected = format!("{name} {description} skills/dir/SKILL.md");
            assert_eq!(
                listed(&scratch, &skills),
                [expected],
                "{head:?} {:?}",
                skills.broken
            );
        }
    }

    #[test]
    fn a_broken_skill_gives_its_reason_and_the_others_are_listed() {
        let long = format!(
            "---\ndescription: d\n{}\n---\n",
            "#".repeat(usize::from(HEAD))
        );
        let aliases = "---\na: &a [x, x]\nb: &b [*a, *a]\ndescription: d\n---\n";
        for (head, reason) in [
            (&b"description: d\n"[..], "does not start"),
            (b"", "does not start"),
            (b"--- \ndescription: d\n---\n", "does not start"),
            (b"---\ndescription: d\n", "no line `---` ends"),
            (long.as_bytes(), "no line `---` ends"),
            (b"---\nname: n\n---\n", "no description"),
            (b"---\n---\n", "no description"),
            (b"---\ndescription: '  '\n---\n", "no description"),
            (b"---\ndescription: [a]\n---\n", "`description` is not"),
            (b"---\nname: 1\ndescription: d\n---\n", "`name` is not"),
            (
                b"---\ndescription: d\ndisable-model-invocation: maybe\n---\n",
                "neither true nor false",
            ),
            (b"---\ndescription: Use when: x\n---\n", "line 2"),
            (b"---\ndescription: \xff\n---\n", "not UTF-8"),
            (aliases.as_bytes(), "alias"),
        ] {
            let scratch = Scratch::new("skills-broken");
            scratch.write("skills/a/SKILL.md", head);
            scratch.write("skills/b/SKILL.md", described("d"));
            let skills = found(&scratch, &["skills"]);
            assert_eq!(listed(&scratch, &skills), ["b d skills/b/SKILL.md"]);
            let [(ref path, ref error)] = *skills.broken else {
                panic!("{:?}", skills.broken);
            };
            assert_eq!(*path, scratch.path("skills/a/SKILL.md"));
            let error = error.to_string();
            assert!(error.contains(reason), "{reason}: {error}");
            assert!(!error.contains('\n'), "{error}");
        }
    }

    #[test]
    fn a_head_ends_within_its_limit_even_when_a_character_crosses_it() {
        let scratch = Scratch::new("skills-limit");
        let head = "---\ndescription: d\n---\n";
        // The two bytes of `é` are on both sides of the limit.
        let body = "a".repeat(usize::from(HEAD) - head.len() - 1);
        scratch.write("skills/a/SKILL.md", format!("{head}{body}é"));
        // The closing line ends on the last byte that is read.
        let comment = "#".repeat(usize::from(HEAD) - head.len() - 1);
        let full = format!("---\ndescription: d\n{comment}\n---\nbody");
        scratch.write("skills/b/SKILL.md", &full);
        // The same, one byte further.
        scratch.write("skills/c/SKILL.md", full.replacen('#', "##", 1));
        // The file ends with its closing line, on the last byte that is read.
        let whole = full.replacen('#', "##", 1).replace("\nbody", "");
        assert_eq!(whole.len(), usize::from(HEAD));
        scratch.write("skills/e/SKILL.md", whole);
        // A line that only starts like the closing one, up to the last byte but one.
        scratch.write(
            "skills/d/SKILL.md",
            full.replace("\n---\nbody", "\n---more\n"),
        );
        let skills = found(&scratch, &["skills"]);
        let names: Vec<&str> = skills.listed.iter().map(|skill| &*skill.name).collect();
        assert_eq!(names, ["a", "b", "e"], "{:?}", skills.broken);
        assert!(matches!(
            *skills.broken,
            [(_, SkillError::NoEnd), (_, SkillError::NoEnd)]
        ));
    }

    #[test]
    fn a_hidden_skill_takes_no_name() {
        let scratch = Scratch::new("skills-hidden");
        scratch.write(
            "one/a/SKILL.md",
            "---\ndisable-model-invocation: true\n---\n",
        );
        scratch.write("two/a/SKILL.md", described("d"));
        let skills = found(&scratch, &["one", "two"]);
        assert_eq!(listed(&scratch, &skills), ["a d two/a/SKILL.md"]);
        assert!(skills.broken.is_empty(), "{:?}", skills.broken);
    }

    #[test]
    fn a_directory_that_is_not_taken_is_not_looked_into() {
        let scratch = Scratch::new("skills-outside");
        scratch.write("in/a/SKILL.md", described("d"));
        scratch.write("out/deep/b/SKILL.md", described("d"));
        scratch.link("in/link", "out");
        scratch.link("place", "out");
        let inside = scratch.path("in");
        let mut asked: Vec<PathBuf> = Vec::new();
        let places = ["in", "place"].map(|name| (scratch.path(name), Owner::Undecided));
        let skills = find(places, |_, real| {
            asked.push(real.to_owned());
            real.starts_with(&inside)
        });
        assert_eq!(listed(&scratch, &skills), ["a d in/a/SKILL.md"]);
        let left: Vec<&Path> = skills.broken.iter().map(|left| &*left.0).collect();
        assert_eq!(left, [scratch.path("in/link"), scratch.path("place")]);
        assert!(!asked.contains(&scratch.path("out/deep")), "{asked:?}");
    }

    #[test]
    fn a_file_that_cannot_be_read_or_taken_is_reported() {
        let scratch = Scratch::new("skills-unreadable");
        scratch.directory("skills/a/SKILL.md");
        scratch.link("skills/b/SKILL.md", "gone");
        scratch.write("skills/c/SKILL.md", described("d"));
        let refused = |_: Owner, real: &Path| !real.ends_with("c/SKILL.md");
        let skills = find([(scratch.path("skills"), Owner::Trusted)], refused);
        assert!(skills.listed.is_empty());
        assert!(matches!(
            *skills.broken,
            [
                (_, SkillError::Read(_)),
                (_, SkillError::Read(_)),
                (_, SkillError::Untrusted(_))
            ]
        ));
    }

    #[test]
    fn the_list_names_each_skill_with_its_file() {
        assert_eq!(list(&[]), None);
        let scratch = Scratch::new("skills-list");
        scratch.write("skills/a/SKILL.md", described("Does a."));
        scratch.write("skills/b/SKILL.md", described("Does b."));
        let skills = found(&scratch, &["skills"]);
        let root = scratch.root().display();
        assert_eq!(
            list(&skills.listed).unwrap(),
            format!(
                "Skills are instructions for some kinds of task. When a task matches a \
                 description, read the file before you start, and again if its text is no longer \
                 in your context. Paths in a skill start at its directory.\n\n\
                 - a: Does a. ({root}/skills/a/SKILL.md)\n\
                 - b: Does b. ({root}/skills/b/SKILL.md)"
            )
        );
    }
}
