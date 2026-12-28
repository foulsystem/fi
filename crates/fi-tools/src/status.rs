// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The line that says what a `read` gave, written by `read` and read back from stored entries.
//!
//! `lines 1-900 of 900; already shown: 1-10, 12-500 (as 11-499), continue at offset 901`

use std::fmt;

/// Lines left out of a reply because they were shown before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Skip {
    /// The number of the first one.
    pub(crate) first: usize,
    /// How many, at least 1.
    pub(crate) lines: usize,
    /// The number the first one had when it was shown.
    pub(crate) at: usize,
}

/// The numbers of the lines of a reply.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Status {
    /// The first line. 1 when the file is empty.
    pub(crate) first: usize,
    /// The last line. 0 when the file is empty.
    pub(crate) last: usize,
    /// The number of lines of the file.
    pub(crate) total: usize,
    /// What the reply leaves out, in order.
    pub(crate) skipped: Vec<Skip>,
}

impl Skip {
    fn last(self) -> usize {
        self.first.saturating_add(self.lines.saturating_sub(1))
    }

    /// The line that stands for them in the text, without its end.
    pub(crate) fn placeholder(self) -> String {
        format!("[lines {}-{} already shown]", self.first, self.last())
    }
}

impl fmt::Display for Skip {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}-{}", self.first, self.last())?;
        if self.at != self.first {
            let end = self.at.saturating_add(self.lines.saturating_sub(1));
            write!(formatter, " (as {}-{end})", self.at)?;
        }
        Ok(())
    }
}

impl fmt::Display for Status {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.total == 0 {
            return formatter.write_str("empty file");
        }
        write!(
            formatter,
            "lines {}-{} of {}",
            self.first, self.last, self.total
        )?;
        let mut before = "; already shown: ";
        for skip in &self.skipped {
            write!(formatter, "{before}{skip}")?;
            before = ", ";
        }
        if self.last < self.total {
            let next = self.last.saturating_add(1);
            write!(formatter, ", continue at offset {next}")?;
        }
        Ok(())
    }
}

impl Status {
    /// The status of an empty file.
    pub(crate) fn empty() -> Self {
        Self {
            first: 1,
            last: 0,
            total: 0,
            skipped: Vec::new(),
        }
    }

    /// The status `line` is, when it is exactly one that [`Display`](fmt::Display) writes.
    pub(crate) fn parse(line: &str) -> Option<Self> {
        let status = if line == "empty file" {
            Self::empty()
        } else {
            let rest = line.strip_prefix("lines ")?;
            let rest = rest
                .split_once(", continue at offset ")
                .map_or(rest, |(before, _)| before);
            let (shown, skipped) = match rest.split_once("; already shown: ") {
                Some((shown, skipped)) => (shown, Some(skipped)),
                None => (rest, None),
            };
            let (numbers, total) = shown.split_once(" of ")?;
            let (first, last) = range(numbers)?;
            let total: usize = total.parse().ok()?;
            if first == 0 || last > total {
                return None;
            }
            let skipped = skipped
                .into_iter()
                .flat_map(|skipped| skipped.split(", "))
                .map(skip)
                .collect::<Option<Vec<Skip>>>()?;
            Self {
                first,
                last,
                total,
                skipped,
            }
        };
        // What was not looked at above must be as it is written.
        (status.to_string() == line).then_some(status)
    }
}

/// `3-7`, as its two numbers, the second not smaller.
fn range(text: &str) -> Option<(usize, usize)> {
    let (first, last) = text.split_once('-')?;
    let (first, last) = (first.parse().ok()?, last.parse().ok()?);
    (first <= last).then_some((first, last))
}

/// `12-500` or `12-500 (as 11-499)`.
fn skip(text: &str) -> Option<Skip> {
    let (here, there) = match text.split_once(" (as ") {
        Some((here, there)) => (here, Some(there.strip_suffix(')')?)),
        None => (text, None),
    };
    let (first, last) = range(here)?;
    let at = match there {
        Some(there) => range(there)?.0,
        None => first,
    };
    let lines = last.checked_sub(first)?.checked_add(1)?;
    (first > 0 && at > 0).then_some(Skip { first, lines, at })
}
