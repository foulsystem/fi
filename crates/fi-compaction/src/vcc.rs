// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Everything that was said, verbatim, and one line for each of the latest calls. What the user
//! said is kept first, and the oldest of the rest is left out first.

use std::{borrow::Cow, collections::BTreeSet};

use crate::{Item, Kind};

/// How much is shown of the name of a call, and of its input.
const CALL_BYTES: usize = 200;

/// How many calls are shown, the latest ones. Older ones are rarely of use again, and in a long
/// session they would take the room of what was said.
const MOST_CALLS: usize = 100;

/// An item as it is shown.
struct Block<'a> {
    /// The number of its entry.
    id: i64,
    role: &'static str,
    body: Cow<'a, str>,
}

impl<'a> Block<'a> {
    fn new(item: &Item<'a>, max_text: usize) -> Self {
        let (role, body) = match item.kind {
            Kind::User(text) => ("user", cut_middle(text, max_text)),
            Kind::Assistant(text) => ("assistant", cut_middle(text, max_text)),
            Kind::Call {
                name,
                input,
                failed,
            } => {
                let failed = if failed { " (failed)" } else { "" };
                let line = format!("{} {}{failed}", one_line(name), one_line(input));
                ("assistant", Cow::Owned(line))
            }
            Kind::Output(text) => ("output", cut_middle(text, max_text)),
        };
        Self {
            id: item.id,
            role,
            body,
        }
    }
}

/// Renders `items` in order, without the calls before the last [`MOST_CALLS`]. When they take more than `max_bytes`, room goes to the first message
/// of the user, the last one, the outputs, the other messages of the user, then the rest, each
/// from the newest back. It stops at the first that does not fit. The first message of the user is
/// always there. A `max_bytes` of at least 4 KiB is never passed.
#[must_use]
pub fn view(items: &[Item<'_>], max_bytes: usize) -> String {
    let max_text = max_bytes / 4;
    let blocks: Vec<Block<'_>> = items
        .iter()
        .map(|item| Block::new(item, max_text))
        .collect();
    let mut shown: BTreeSet<usize> = BTreeSet::new();
    let mut used = between(&blocks, None, None).len();
    for (rank, at) in by_rank(items) {
        let Some(block) = blocks.get(at) else { break };
        let previous = shown.range(..at).next_back().copied();
        let next = shown.range(at..).next().copied();
        let more = between(&blocks, previous, Some(at)).len()
            + block.body.len()
            + 1
            + between(&blocks, Some(at), next).len();
        let size = used - between(&blocks, previous, next).len() + more;
        if rank > 0 && size > max_bytes {
            break;
        }
        used = size;
        shown.insert(at);
    }

    let mut view = String::with_capacity(used);
    let mut previous = None;
    for at in shown {
        view.push_str(&between(&blocks, previous, Some(at)));
        if let Some(block) = blocks.get(at) {
            view.push_str(&block.body);
            view.push('\n');
        }
        previous = Some(at);
    }
    view.push_str(&between(&blocks, previous, None));
    view
}

/// The indexes of the `items` that may be shown, each with its rank, in the order in which they get
/// room.
fn by_rank(items: &[Item<'_>]) -> Vec<(u8, usize)> {
    let is_user = |item: &Item<'_>| matches!(item.kind, Kind::User(_));
    let first = items.iter().position(is_user);
    let last = items.iter().rposition(is_user);
    let mut calls: usize = 0;
    let mut ranked: Vec<(u8, usize)> = items
        .iter()
        .enumerate()
        .rev()
        .filter(|&(_, item)| {
            let is_call = matches!(item.kind, Kind::Call { .. });
            calls += usize::from(is_call);
            !is_call || calls <= MOST_CALLS
        })
        .map(|(at, item)| {
            let rank = match item.kind {
                Kind::User(_) if first == Some(at) => 0,
                Kind::User(_) if last == Some(at) => 1,
                Kind::Output(_) => 2,
                Kind::User(_) => 3,
                Kind::Assistant(_) | Kind::Call { .. } => 4,
            };
            (rank, at)
        })
        .collect();
    // The order within a rank stays.
    ranked.sort_by_key(|&(rank, _)| rank);
    ranked
}

/// What is written between two blocks shown one after the other, or one of them and an end of the
/// view: the line of what is left out there, then the heading of `next`, unless it goes on under
/// that of `previous`.
fn between(blocks: &[Block<'_>], previous: Option<usize>, next: Option<usize>) -> String {
    let from = previous.map_or(0, |at| at + 1);
    let left_out = blocks
        .get(from..next.unwrap_or(blocks.len()))
        .unwrap_or_default();
    let blank = if previous.is_some() { "\n" } else { "" };
    let mut text = String::new();
    if let Some(first) = left_out.first()
        && let Some(last) = left_out.last()
    {
        let to = if first.id == last.id {
            String::new()
        } else {
            format!(" to #{}", last.id)
        };
        text = format!("{blank}[left out: #{}{to}]\n", first.id);
    }
    if let Some(next) = next.and_then(|at| blocks.get(at)) {
        let same = previous
            .and_then(|at| blocks.get(at))
            .is_some_and(|previous| (previous.id, previous.role) == (next.id, next.role));
        if !text.is_empty() {
            text.push('\n');
        } else if same {
            return text;
        } else {
            text.push_str(blank);
        }
        let heading = format!("#{} {}\n", next.id, next.role);
        text.push_str(&heading);
    }
    text
}

/// `text`, or its start and its end when it is longer than `max` bytes.
fn cut_middle(text: &str, max: usize) -> Cow<'_, str> {
    if text.len() <= max {
        return Cow::Borrowed(text);
    }
    let start = text.floor_char_boundary(max / 2);
    let end = text.ceil_char_boundary(text.len() - max / 2);
    let head = text.get(..start).unwrap_or_default();
    let tail = text.get(end..).unwrap_or_default();
    Cow::Owned(format!("{head}\n[{} bytes left out]\n{tail}", end - start))
}

/// `text` with each run of white space as one space, cut after [`CALL_BYTES`].
fn one_line(text: &str) -> String {
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
        if line.len() > CALL_BYTES {
            line.truncate(line.floor_char_boundary(CALL_BYTES));
            line.push('…');
            break;
        }
    }
    line
}
