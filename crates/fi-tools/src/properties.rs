// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::{
    collections::{HashMap, HashSet},
    fs,
    num::NonZeroUsize,
    path::Path,
};

use proptest::prelude::*;

use crate::{Contents, Edit, Looks, Shown, edit, notes, read, status::Status, unseen};

proptest! {
    #[test]
    fn following_the_offsets_gives_back_the_file(
        runs in prop::collection::vec(("[^\n]{0,60}\r?", 1_usize..300), 1..6),
        ended in any::<bool>(),
        limit in prop::option::of(1_usize..400),
    ) {
        let mut lines: Vec<&str> = Vec::new();
        for &(ref line, times) in &runs {
            lines.extend(std::iter::repeat_n(line.as_str(), times));
        }
        let mut text = lines.join("\n");
        if ended {
            text.push('\n');
        }
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("file");
        fs::write(&path, &text).unwrap();
        let mut read_back = String::new();
        let mut offset: usize = 1;
        loop {
            let limit = limit.and_then(NonZeroUsize::new);
            let contents = read(&path, NonZeroUsize::new(offset), limit, None).unwrap();
            let Contents::Text { status, text } = contents else {
                return Err(TestCaseError::fail("not text"));
            };
            read_back.push_str(&text);
            let Some((_, next)) = status.split_once("continue at offset ") else {
                break;
            };
            offset = next.parse().unwrap();
        }
        prop_assert_eq!(read_back, text);
    }

    #[test]
    fn edits_give_what_replacing_from_the_end_gives(
        pieces in prop::collection::vec(("[a \n]{0,5}", "[a \n]{0,5}", "[b \n]{0,5}", any::<bool>()), 1..8),
        always in any::<prop::sample::Index>(),
        first in any::<prop::sample::Index>(),
    ) {
        // Each piece is between marks that hold its number, so it is in the text once.
        let mut text = String::new();
        let mut chosen: Vec<(usize, Edit)> = Vec::new();
        // One piece is always taken: proptest gives up when it has to drop too many cases.
        let always = always.index(pieces.len());
        for (number, (before, body, new, taken)) in pieces.into_iter().enumerate() {
            text.push_str(&before);
            let old = format!("<{number}:{body}>");
            if taken || number == always {
                chosen.push((text.len(), Edit { old: old.clone(), new }));
            }
            text.push_str(&old);
        }
        let mut expected = text.clone();
        for &(start, ref edit) in chosen.iter().rev() {
            expected.replace_range(start..start + edit.old.len(), &edit.new);
        }
        let mut edits: Vec<Edit> = chosen.into_iter().map(|(_, edit)| edit).collect();
        // The order of the edits does not matter.
        let turned = first.index(edits.len());
        edits.rotate_left(turned);
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("file");
        fs::write(&path, &text).unwrap();
        edit(&path, &edits).unwrap();
        prop_assert_eq!(fs::read_to_string(&path).unwrap(), expected);
    }
}

/// The two files of a session.
const NAMES: [&str; 2] = ["a", "b"];

/// What happens to one of the two files.
#[derive(Clone, Debug)]
enum Step {
    Read {
        file: usize,
        offset: Option<usize>,
        limit: Option<usize>,
    },
    Write {
        file: usize,
        content: String,
    },
    /// Replaces the characters `from..from + length`, when they are there once.
    Edit {
        file: usize,
        from: prop::sample::Index,
        length: usize,
        new: String,
    },
    /// A change from outside: `remove` lines give place to `insert`.
    Outside {
        file: usize,
        at: prop::sample::Index,
        remove: usize,
        insert: String,
    },
    Notes,
}

/// Lines that repeat, lines that do not, and lines that look like fi's own.
fn line() -> impl Strategy<Value = String> {
    prop_oneof![
        4 => (0..40_u8).prop_map(|number| format!("line number {number}\n")),
        1 => Just("\n".to_owned()),
        1 => Just("}\n".to_owned()),
        1 => Just("}\r\n".to_owned()),
        1 => Just("[lines 1-5 already shown]\n".to_owned()),
        1 => Just("lines 1-9 of 9\n".to_owned()),
    ]
}

/// Up to `most` lines, the last one with or without its end.
fn content(most: usize) -> impl Strategy<Value = String> {
    (prop::collection::vec(line(), 0..most), any::<bool>()).prop_map(|(lines, ended)| {
        let mut text = lines.concat();
        if !ended {
            text.pop();
        }
        text
    })
}

fn step() -> impl Strategy<Value = Step> {
    let file = 0..NAMES.len();
    let range = (prop::option::of(1_usize..30), prop::option::of(1_usize..30));
    prop_oneof![
        5 => (file.clone(), range).prop_map(|(file, (offset, limit))| Step::Read {
            file,
            offset,
            limit,
        }),
        1 => (file.clone(), content(30)).prop_map(|(file, content)| Step::Write { file, content }),
        2 => (file.clone(), any::<prop::sample::Index>(), 1_usize..40, content(4)).prop_map(
            |(file, from, length, new)| Step::Edit {
                file,
                from,
                length,
                new,
            }
        ),
        2 => (file, any::<prop::sample::Index>(), 0_usize..4, content(4)).prop_map(
            |(file, at, remove, insert)| Step::Outside {
                file,
                at,
                remove,
                insert,
            }
        ),
        1 => Just(Step::Notes),
    ]
}

/// The lines that are in the entries of a session.
#[derive(Default)]
struct Entries(HashSet<String>);

impl Entries {
    fn holds(&mut self, text: &str) {
        self.0.extend(text.split_inclusive('\n').map(str::to_owned));
    }

    /// The text of a result, without the lines that stand for others.
    fn replied(&mut self, status: &Status, text: &str) {
        let mut number = status.first;
        for piece in text.split_inclusive('\n') {
            if let Some(skip) = status.skipped.iter().find(|skip| skip.first == number) {
                number += skip.lines;
            } else {
                self.holds(piece);
                number += 1;
            }
        }
    }
}

/// Reads `path`, and checks that the reply and what was known before give the lines of the file.
fn checked_read(
    shown: &mut Shown,
    entries: &mut Entries,
    path: &Path,
    offset: Option<NonZeroUsize>,
    limit: Option<NonZeroUsize>,
) -> Result<(), TestCaseError> {
    let Ok(contents) = read(path, offset, limit, Some(shown)) else {
        return Ok(());
    };
    let Contents::Text { status, text } = contents else {
        return Err(TestCaseError::fail("not text"));
    };
    let file = fs::read_to_string(path).unwrap();
    let lines: Vec<&str> = file.split_inclusive('\n').collect();
    let known: HashMap<usize, String> = shown.file(path).map_or_else(HashMap::new, |known| {
        known
            .quotable()
            .map(|(_, number, line)| (number, line.to_owned()))
            .collect()
    });
    let parsed = Status::parse(&status).unwrap();
    prop_assert_eq!(parsed.total, lines.len(), "{}", status);
    let mut pieces = text.split_inclusive('\n');
    let mut number = parsed.first;
    while number <= parsed.last {
        let piece = pieces.next().unwrap();
        if let Some(skip) = parsed.skipped.iter().find(|skip| skip.first == number) {
            prop_assert!(skip.lines >= 5, "{}", status);
            prop_assert_eq!(piece.trim_end_matches('\n'), skip.placeholder());
            for place in 0..skip.lines {
                let line = lines[number + place - 1];
                prop_assert_eq!(
                    known.get(&(skip.at + place)).map(String::as_str),
                    Some(line)
                );
                prop_assert!(entries.0.contains(line), "{:?} was in no entry", line);
            }
            number += skip.lines;
        } else {
            prop_assert_eq!(piece, lines[number - 1]);
            number += 1;
        }
    }
    prop_assert_eq!(pieces.next(), None);
    entries.replied(&parsed, &text);
    shown.saw(path, offset, limit, &status, &text);
    // The result fits: the file is now known at the numbers of the reply.
    let now: HashMap<usize, &str> = shown
        .file(path)
        .unwrap()
        .quotable()
        .map(|(_, number, line)| (number, line))
        .collect();
    for number in parsed.first..=parsed.last {
        // A line an `edit` pieced together stays one when it is left out of nothing.
        prop_assert_eq!(now.get(&number), Some(&lines[number - 1]), "{}", status);
    }
    Ok(())
}

proptest! {
    #[test]
    fn no_line_is_left_out_that_no_entry_holds(
        start in [content(30), content(30)],
        steps in prop::collection::vec(step(), 1..25),
    ) {
        let directory = tempfile::tempdir().unwrap();
        let cwd = directory.path();
        for (name, content) in NAMES.iter().zip(&start) {
            fs::write(cwd.join(name), content).unwrap();
        }
        let (mut shown, mut looks) = (Shown::default(), Looks::default());
        let mut entries = Entries::default();
        // Whether the model had all of the file at some time.
        let mut whole = [false; NAMES.len()];
        for step in steps {
            match step {
                Step::Read { file, offset, limit } => {
                    let path = cwd.join(NAMES[file]);
                    whole[file] |= offset.is_none() && limit.is_none();
                    let offset = offset.and_then(NonZeroUsize::new);
                    let limit = limit.and_then(NonZeroUsize::new);
                    checked_read(&mut shown, &mut entries, &path, offset, limit)?;
                }
                Step::Write { file, content } => {
                    let path = cwd.join(NAMES[file]);
                    fs::write(&path, &content).unwrap();
                    whole[file] = true;
                    entries.holds(&content);
                    shown.wrote(&path, &content);
                }
                Step::Edit { file, from, length, new } => {
                    let path = cwd.join(NAMES[file]);
                    let text = fs::read_to_string(&path).unwrap();
                    if text.is_empty() {
                        continue;
                    }
                    let old: String = text.chars().skip(from.index(text.len())).take(length).collect();
                    let edits = [Edit { old, new }];
                    if edit(&path, &edits).is_ok() {
                        entries.holds(&edits[0].new);
                        shown.edited(&path, &edits);
                    }
                }
                Step::Outside { file, at, remove, insert } => {
                    let path = cwd.join(NAMES[file]);
                    let text = fs::read_to_string(&path).unwrap();
                    let mut lines: Vec<&str> = text.split_inclusive('\n').collect();
                    let at = at.index(lines.len() + 1);
                    let end = lines.len().min(at + remove);
                    lines.splice(at..end, [insert.as_str()]);
                    fs::write(&path, lines.concat()).unwrap();
                }
                Step::Notes => {
                    let told = notes(&shown, &mut looks, cwd, true);
                    let mut texts = told.iter();
                    while let Some(header) = texts.next() {
                        if let Some((_, status)) = header.split_once(" changed: ") {
                            let status = Status::parse(status).unwrap();
                            entries.replied(&status, texts.next().unwrap());
                        }
                    }
                    let told: Vec<&str> = told.iter().map(String::as_str).collect();
                    shown.noted(cwd, &told);
                }
            }
            for (path, file) in shown.files() {
                for (_, _, line) in file.quotable() {
                    prop_assert!(entries.0.contains(line), "{:?} of {:?}", line, path);
                }
            }
            // Such a file can only be written when the model knows what it holds.
            for (name, _) in NAMES.iter().zip(whole).filter(|&(_, whole)| whole) {
                let path = cwd.join(name);
                if unseen(&shown, cwd, &path, true).is_none() {
                    let known: Option<String> = shown.file(&path).map(|file| file.lines().collect());
                    prop_assert_eq!(known, Some(fs::read_to_string(&path).unwrap()));
                }
            }
        }
    }
}
