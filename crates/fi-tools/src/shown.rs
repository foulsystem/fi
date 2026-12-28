// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the model has seen of files: the lines that are in its context, with their numbers.
//!
//! Only what a stored entry holds changes it, and no file is looked at, so the same entries always
//! give the same state. Every line of it is text of an earlier entry, except those an `edit`
//! pieced together, which [`read`](crate::read) therefore never leaves out. A wrong state may cost
//! a longer `read` or a refused `write`, and never hides a line.

use std::{
    collections::{BTreeMap, HashSet},
    iter, mem,
    num::NonZeroUsize,
    ops::Range,
    path::{Path, PathBuf},
};

use crate::{
    edit::{self, Edit},
    note::{self, Note},
    status::Status,
};

/// The `offset` and `limit` of a `read`.
pub(crate) type Asked = (Option<NonZeroUsize>, Option<NonZeroUsize>);

/// A line the model has seen.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Line {
    /// With its end.
    text: String,
    /// Whether exactly this is in an earlier entry. A line that an `edit` pieced together is not.
    quotable: bool,
}

/// Lines that one result showed together.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Run {
    /// The number of the first one.
    first: usize,
    lines: Vec<Line>,
}

/// What is known of one file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct File {
    /// In the order of their numbers, which they do not share.
    runs: Vec<Run>,
    /// Whether all of it was known at some time. From then on only an equal file is unchanged: a
    /// line put between two runs would not be noticed otherwise.
    pub(crate) whole: bool,
    /// Changed, and what it holds now was not all given.
    pub(crate) marked: bool,
    /// What the last `read` asked for, when it left lines out and nothing happened to the file
    /// since.
    pub(crate) repeat: Option<Asked>,
}

/// What the model has seen, by absolute path.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shown {
    files: BTreeMap<PathBuf, File>,
}

/// The lines of `text`, all of them in an earlier entry.
fn quoted(text: &str) -> Vec<Line> {
    text.split_inclusive('\n')
        .map(|line| Line {
            text: line.to_owned(),
            quotable: true,
        })
        .collect()
}

impl Run {
    /// The lines that have a number in `numbers`, if any.
    fn part(&self, numbers: Range<usize>) -> Option<Self> {
        let first = self.first.max(numbers.start);
        let end = self.first.saturating_add(self.lines.len()).min(numbers.end);
        let start = first.checked_sub(self.first)?;
        let lines = self.lines.get(start..end.checked_sub(self.first)?)?;
        (!lines.is_empty()).then(|| Self {
            first,
            lines: lines.to_vec(),
        })
    }

    fn text(&self) -> String {
        self.lines.iter().map(|line| line.text.as_str()).collect()
    }
}

impl File {
    /// The lines of each run.
    pub(crate) fn runs(&self) -> impl Iterator<Item = Vec<&str>> {
        self.runs
            .iter()
            .map(|run| run.lines.iter().map(|line| line.text.as_str()).collect())
    }

    /// The known lines, in the order of their numbers.
    pub(crate) fn lines(&self) -> impl Iterator<Item = &str> {
        self.runs
            .iter()
            .flat_map(|run| run.lines.iter().map(|line| line.text.as_str()))
    }

    /// The lines that may be left out of a reply: each with its run and its number.
    pub(crate) fn quotable(&self) -> impl Iterator<Item = (usize, usize, &str)> {
        self.runs.iter().enumerate().flat_map(|(index, run)| {
            (run.first..)
                .zip(&run.lines)
                .filter(|&(_, line)| line.quotable)
                .map(move |(number, line)| (index, number, line.text.as_str()))
        })
    }

    /// The `count` lines from number `first`, when one run holds them all.
    fn span(&self, first: usize, count: usize) -> Option<&[Line]> {
        self.runs.iter().find_map(|run| {
            let start = first.checked_sub(run.first)?;
            run.lines.get(start..start.checked_add(count)?)
        })
    }

    /// Takes the lines that one result showed from number `first` of a file of `total` lines.
    /// They replace what was known at their numbers and after the end of the file.
    fn put(&mut self, first: usize, lines: Vec<Line>, total: usize) {
        let end = first.saturating_add(lines.len());
        let old = mem::take(&mut self.runs);
        for run in old {
            self.runs.extend(run.part(1..first));
            self.runs.extend(run.part(end..total.saturating_add(1)));
        }
        if !lines.is_empty() {
            self.runs.push(Run { first, lines });
        }
        self.runs.sort_by_key(|run| run.first);
        // Whether every line of the file has its number in a run.
        let covered = self.runs.iter().try_fold(1_usize, |next, run| {
            (run.first == next).then(|| next.saturating_add(run.lines.len()))
        }) == Some(total.saturating_add(1));
        if covered {
            let lines = mem::take(&mut self.runs)
                .into_iter()
                .flat_map(|run| run.lines)
                .collect();
            self.runs.push(Run { first: 1, lines });
        }
        self.whole |= covered;
        self.marked &= self.whole && !covered;
    }

    /// Replaces each `old` of `edits` in the known lines, and moves the lines after. `None` when
    /// one is not there exactly once, or two overlap.
    fn edit(&mut self, edits: &[Edit]) -> Option<()> {
        let texts: Vec<String> = self.runs.iter().map(Run::text).collect();
        let borrowed: Vec<&str> = texts.iter().map(String::as_str).collect();
        let mut spans: Vec<Vec<edit::Span>> =
            iter::repeat_with(Vec::new).take(texts.len()).collect();
        for (number, edit) in (1..).zip(edits) {
            let (run, span) = edit::only(&borrowed, number, edit)?;
            spans.get_mut(run)?.push(span);
        }
        let (mut added, mut removed): (usize, usize) = (0, 0);
        for ((run, text), mut spans) in self.runs.iter_mut().zip(&texts).zip(spans) {
            run.first = run.first.saturating_add(added).saturating_sub(removed);
            if spans.is_empty() {
                continue;
            }
            let changed = edit::applied(text, &mut spans).ok()?;
            // A line is in an earlier entry if it was, or if it is a line of a `new`.
            let known: HashSet<&str> = run
                .lines
                .iter()
                .filter(|line| line.quotable)
                .map(|line| line.text.as_str())
                .chain(edits.iter().flat_map(|edit| edit.new.split_inclusive('\n')))
                .collect();
            let lines: Vec<Line> = changed
                .split_inclusive('\n')
                .map(|line| Line {
                    text: line.to_owned(),
                    quotable: known.contains(line),
                })
                .collect();
            added = added.saturating_add(lines.len());
            removed = removed.saturating_add(run.lines.len());
            run.lines = lines;
        }
        self.runs.retain(|run| !run.lines.is_empty());
        self.repeat = None;
        Some(())
    }
}

/// The lines of a reply: those of `text`, and for each range the status leaves out those `file`
/// has at the numbers it names. `None` when they do not fit.
fn composed(file: Option<&File>, status: &Status, text: &str) -> Option<Vec<Line>> {
    let mut pieces = text.split_inclusive('\n');
    let mut skipped = status.skipped.iter().peekable();
    let mut lines: Vec<Line> = Vec::new();
    let mut number = status.first;
    while number <= status.last {
        let piece = pieces.next()?;
        if let Some(skip) = skipped.next_if(|skip| skip.first == number) {
            if piece.strip_suffix('\n').unwrap_or(piece) != skip.placeholder() {
                return None;
            }
            lines.extend_from_slice(file?.span(skip.at, skip.lines)?);
            number = number.saturating_add(skip.lines);
        } else {
            lines.extend(quoted(piece));
            number = number.saturating_add(1);
        }
    }
    let fits = pieces.next().is_none()
        && skipped.next().is_none()
        && number == status.last.saturating_add(1);
    fits.then_some(lines)
}

impl Shown {
    pub(crate) fn file(&self, path: &Path) -> Option<&File> {
        self.files.get(path)
    }

    pub(crate) fn files(&self) -> impl Iterator<Item = (&PathBuf, &File)> {
        self.files.iter()
    }

    /// Takes the result of a `read` of `path` that asked for `offset` and `limit`. A result that
    /// does not fit what is known makes the file forgotten.
    pub fn saw(
        &mut self,
        path: &Path,
        offset: Option<NonZeroUsize>,
        limit: Option<NonZeroUsize>,
        status: &str,
        text: &str,
    ) {
        let taken = Status::parse(status).and_then(|status| {
            let lines = composed(self.files.get(path), &status, text)?;
            Some((status, lines))
        });
        let Some((status, lines)) = taken else {
            self.forget(path);
            return;
        };
        let file = self.files.entry(path.to_owned()).or_default();
        file.put(status.first, lines, status.total);
        file.repeat = (!status.skipped.is_empty()).then_some((offset, limit));
    }

    /// Takes a `write` that gave `path` the content `content`.
    pub fn wrote(&mut self, path: &Path, content: &str) {
        let mut file = File::default();
        let lines = quoted(content);
        let total = lines.len();
        file.put(1, lines, total);
        self.files.insert(path.to_owned(), file);
    }

    /// Takes an `edit` that succeeded. When an `old` is not exactly once within the known lines,
    /// they are forgotten. So is the file, unless it was known whole or is marked: it changed
    /// without the model seeing it, and cannot be written until it is read.
    pub fn edited(&mut self, path: &Path, edits: &[Edit]) {
        if let Some(file) = self.files.get_mut(path)
            && file.edit(edits).is_none()
        {
            if file.whole || file.marked {
                file.runs.clear();
                file.repeat = None;
            } else {
                self.forget(path);
            }
        }
    }

    /// Takes the texts of [notes](crate::notes), in the order they are stored, with paths below
    /// `cwd` relative to it. A text that names no known file is passed over.
    pub fn noted(&mut self, cwd: &Path, texts: &[&str]) {
        let mut texts = texts.iter();
        while let Some(text) = texts.next() {
            let Some((path, note)) = note::parse(&self.files, cwd, text) else {
                continue;
            };
            match note {
                Note::Read(status) => match texts.next() {
                    Some(content) => self.saw(&path, None, None, status, content),
                    None => self.forget(&path),
                },
                Note::Changed => {
                    if let Some(file) = self.files.get_mut(&path) {
                        file.marked = true;
                        file.repeat = None;
                    }
                }
                Note::Deleted => self.forget(&path),
            }
        }
    }

    /// Knows nothing of `path` any more.
    pub fn forget(&mut self, path: &Path) {
        self.files.remove(path);
    }
}
