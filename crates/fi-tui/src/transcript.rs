// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The conversation: its blocks, what of it is in the window, and the text of a part of it.
//!
//! Rows are made only for the blocks that are looked at, so a long conversation costs what a short
//! one does.

use std::{iter, time::Instant};

use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

use crate::{
    block::{Block, Body, Look},
    text::{Joint, Row},
    tools::State,
};

/// A row of the conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Position {
    pub(crate) block: usize,
    pub(crate) row: usize,
}

/// A column of a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Point {
    pub(crate) at: Position,
    pub(crate) column: usize,
}

/// The blocks and the place in them.
#[derive(Debug, Default)]
pub(crate) struct Transcript {
    blocks: Vec<Block>,
    look: Look,
    /// The first row of the window, `None` to stay at the end.
    top: Option<Position>,
}

impl Transcript {
    pub(crate) fn blocks(&self) -> &[Block] {
        &self.blocks
    }

    pub(crate) fn blocks_mut(&mut self) -> &mut Vec<Block> {
        &mut self.blocks
    }

    pub(crate) fn push(&mut self, body: Body) {
        self.blocks.push(Block::new(body));
    }

    pub(crate) fn clear(&mut self) {
        self.blocks.clear();
        self.top = None;
    }

    pub(crate) fn look(&self) -> Look {
        self.look
    }

    /// Changes how blocks are drawn. The place stays.
    pub(crate) fn set_look(&mut self, look: Look) {
        if look != self.look {
            self.look = look;
            self.blocks.iter_mut().for_each(Block::stale);
            self.refold();
        }
    }

    /// Hides the work of the folded turns. A top row that gets hidden gives way to the line of
    /// its turn.
    fn refold(&mut self) {
        let mut open = true;
        let mut line = 0;
        for (index, block) in self.blocks.iter_mut().enumerate() {
            if let Body::Fold { opened, .. } = block.body {
                open = self.look.opens(opened);
                line = index;
            }
            block.hidden = block.work && !open;
            if block.hidden && self.top.is_some_and(|top| top.block == index) {
                self.top = Some(Position {
                    block: line,
                    row: 0,
                });
            }
        }
    }

    /// Puts `line` after the message in the block `message`, above the rest of its turn, which it
    /// hides but for the blocks `kept`. The turn stays open if a window of `height` that is
    /// scrolled up would move otherwise.
    pub(crate) fn fold(
        &mut self,
        message: usize,
        line: String,
        kept: &[usize],
        height: usize,
        now: Instant,
    ) {
        let at = message + 1;
        for (index, block) in self.blocks.iter_mut().enumerate().skip(at) {
            block.work = !kept.contains(&index) && !matches!(block.body, Body::Command(_));
        }
        let fold = Block::new(Body::Fold { line, opened: None });
        self.blocks.insert(at, fold);
        if let Some(ref mut top) = self.top
            && top.block >= at
        {
            top.block += 1;
        }
        let read = self.top.and_then(|top| self.blocks.get(top.block));
        if read.is_some_and(|block| block.work) {
            self.open(at, true);
            return;
        }
        self.refold();
        if let Some(top) = self.top
            && self.down_from(top, height, now).len() < height
        {
            self.open(at, true);
        }
    }

    /// Opens or closes the report in the block `line`, or the turn whose line it is.
    fn open(&mut self, line: usize, open: bool) {
        if let Some(block) = self.blocks.get_mut(line)
            && let Some(opened) = block.body.opened()
        {
            *opened = Some(open);
            block.stale();
        }
        self.refold();
    }

    /// Opens the report at `at`, or the turn whose line is there, if it is closed, or closes it. The
    /// window of `height` keeps its top row. Whether one is there.
    pub(crate) fn toggle(&mut self, at: Position, height: usize, now: Instant) -> bool {
        let block = self.blocks.get_mut(at.block);
        let Some(&mut opened) = block.and_then(|block| block.body.opened()) else {
            return false;
        };
        // The empty row above is not it.
        if at.row == 0 {
            return false;
        }
        self.top = self.view(height, now).first().copied();
        self.open(at.block, !self.look.opens(opened));
        true
    }

    /// Leaves every turn and report as [`Look::detail`] says.
    pub(crate) fn forget_clicks(&mut self) {
        for block in &mut self.blocks {
            if let Some(opened) = block.body.opened() {
                *opened = None;
                block.stale();
            }
        }
    }

    /// Keeps open the turns of which a row is at one of `rows`, if the window is scrolled up.
    pub(crate) fn keep_open(&mut self, rows: &[Position]) {
        if self.top.is_none() {
            return;
        }
        for at in rows {
            let above = self.blocks.get(..=at.block).unwrap_or_default();
            if above.last().is_some_and(|block| block.work)
                && let Some(line) = above
                    .iter()
                    .rposition(|block| matches!(block.body, Body::Fold { .. }))
            {
                self.open(line, true);
            }
        }
    }

    /// Makes the running commands show their time.
    pub(crate) fn tick(&mut self) {
        for block in &mut self.blocks {
            let state = match block.body {
                Body::Call(ref call) => &call.state,
                Body::Command(ref run) => &run.state,
                Body::User(_)
                | Body::Thinking(_)
                | Body::Answer(_)
                | Body::Report { .. }
                | Body::Fold { .. }
                | Body::Notice(_)
                | Body::Error(_) => continue,
            };
            if matches!(*state, State::Running(_)) {
                block.stale();
            }
        }
    }

    /// The row at `at`, once its block was looked at.
    pub(crate) fn row(&self, at: Position) -> Option<&Row> {
        self.blocks.get(at.block)?.rows().get(at.row)
    }

    /// The number of rows of the block at `index`.
    fn height(&mut self, index: usize, now: Instant) -> usize {
        let look = self.look;
        self.blocks.get_mut(index).map_or(0, |block| {
            block.draw(look, now);
            block.rows().len()
        })
    }

    /// The first row of the block at `index` or of a later one.
    fn first_from(&mut self, index: usize, now: Instant) -> Option<Position> {
        (index..self.blocks.len())
            .find(|&block| self.height(block, now) > 0)
            .map(|block| Position { block, row: 0 })
    }

    /// The last row of the blocks before `index`.
    fn last_before(&mut self, index: usize, now: Instant) -> Option<Position> {
        (0..index.min(self.blocks.len())).rev().find_map(|block| {
            let height = self.height(block, now);
            let row = height.checked_sub(1)?;
            Some(Position { block, row })
        })
    }

    fn next(&mut self, at: Position, now: Instant) -> Option<Position> {
        if at.row + 1 < self.height(at.block, now) {
            return Some(Position {
                row: at.row + 1,
                ..at
            });
        }
        self.first_from(at.block + 1, now)
    }

    fn previous(&mut self, at: Position, now: Instant) -> Option<Position> {
        match at.row.checked_sub(1) {
            Some(row) => Some(Position { row, ..at }),
            None => self.last_before(at.block, now),
        }
    }

    /// `at`, or the nearest row if its block now has fewer.
    fn clamp(&mut self, at: Position, now: Instant) -> Option<Position> {
        match self.height(at.block, now).checked_sub(1) {
            Some(last) => Some(Position {
                row: at.row.min(last),
                ..at
            }),
            None => self.first_from(at.block, now),
        }
    }

    /// The rows from `top` on, at most `height`.
    fn down_from(&mut self, top: Position, height: usize, now: Instant) -> Vec<Position> {
        iter::successors(Some(top), |&at| self.next(at, now))
            .take(height)
            .collect()
    }

    /// The last `height` rows.
    fn end(&mut self, height: usize, now: Instant) -> Vec<Position> {
        let mut rows = Vec::new();
        let mut at = self.last_before(self.blocks.len(), now);
        while rows.len() < height
            && let Some(row) = at
        {
            rows.push(row);
            at = self.previous(row, now);
        }
        rows.reverse();
        rows
    }

    /// The rows of a window of `height`.
    pub(crate) fn view(&mut self, height: usize, now: Instant) -> Vec<Position> {
        if let Some(top) = self.top {
            self.top = self.clamp(top, now);
        }
        if let Some(top) = self.top {
            let rows = self.down_from(top, height, now);
            if rows.len() == height {
                return rows;
            }
            // There is room for more than what follows.
            self.top = None;
        }
        self.end(height, now)
    }

    /// Moves a window of `height` by `rows`, up if negative.
    pub(crate) fn scroll(&mut self, rows: isize, height: usize, now: Instant) {
        let Some(&(mut top)) = self.view(height, now).first() else {
            return;
        };
        for _ in 0..rows.unsigned_abs() {
            let moved = if rows.is_negative() {
                self.previous(top, now)
            } else {
                self.next(top, now)
            };
            let Some(moved) = moved else {
                break;
            };
            top = moved;
        }
        // At the end, new text is followed again.
        let at_end = self.down_from(top, height + 1, now).len() <= height;
        self.top = (!at_end).then_some(top);
    }

    pub(crate) fn go_to_start(&mut self, now: Instant) {
        self.top = self.first_from(0, now);
    }

    pub(crate) fn follow(&mut self) {
        self.top = None;
    }

    /// Goes to the message of the user before the top of the window, or after it.
    pub(crate) fn jump(&mut self, forward: bool, height: usize, now: Instant) {
        let Some(&top) = self.view(height, now).first() else {
            return;
        };
        let is_message = |block: &Block| matches!(block.body, Body::User(_));
        let index = if forward {
            (top.block + 1..self.blocks.len())
                .find(|&index| self.blocks.get(index).is_some_and(is_message))
        } else {
            // The message above the top, or the top one if it is only partly shown.
            let below = top.block + usize::from(top.row > 0);
            (0..below)
                .rev()
                .find(|&index| self.blocks.get(index).is_some_and(is_message))
        };
        match index {
            Some(block) => self.top = Some(Position { block, row: 0 }),
            None if forward => self.top = None,
            None => {}
        }
    }

    /// Scrolls so that `at` is in a window of `height`.
    pub(crate) fn show(&mut self, at: Position, height: usize, now: Instant) {
        if self.view(height, now).contains(&at) {
            return;
        }
        // A third of the window stays above it.
        let mut top = at;
        for _ in 0..height / 3 {
            let Some(above) = self.previous(top, now) else {
                break;
            };
            top = above;
        }
        self.top = Some(top);
    }

    /// The text from `from` to `to`, both included, as it was before it was wrapped.
    pub(crate) fn text(&mut self, from: Point, to: Point, now: Instant) -> String {
        let mut text = String::new();
        let mut at = Some(from.at);
        while let Some(position) = at
            && position <= to.at
        {
            let next = self.next(position, now);
            if let Some(row) = self.row(position) {
                if position != from.at {
                    text.push_str(row.joint.text());
                }
                let first = if position == from.at { from.column } else { 0 };
                let last = if position == to.at {
                    to.column
                } else {
                    usize::MAX
                };
                for (grapheme, column) in cells(row) {
                    if column + grapheme.width() > first && column <= last {
                        text.push_str(grapheme);
                    }
                }
            }
            at = next;
        }
        text
    }

    /// Where `query` is, in the lines as they were before they were wrapped. The case of letters
    /// does not matter.
    pub(crate) fn find(&mut self, query: &str, now: Instant) -> Vec<(Point, Point)> {
        let query: Vec<char> = query.chars().map(lower).collect();
        let mut matches = Vec::new();
        if query.is_empty() {
            return matches;
        }
        for block in 0..self.blocks.len() {
            let height = self.height(block, now);
            let mut line: Vec<(char, Point)> = Vec::new();
            for row in 0..height {
                let at = Position { block, row };
                let Some(row) = self.row(at) else {
                    continue;
                };
                match row.joint {
                    Joint::Line => {
                        matches_in(&line, &query, &mut matches);
                        line.clear();
                    }
                    Joint::Space => {
                        if let Some(&(_, end)) = line.last() {
                            line.push((' ', end));
                        }
                    }
                    Joint::Glue => {}
                }
                for (grapheme, column) in cells(row) {
                    let point = Point { at, column };
                    line.extend(grapheme.chars().map(|c| (lower(c), point)));
                }
            }
            matches_in(&line, &query, &mut matches);
        }
        matches
    }
}

/// Each grapheme of the text of `row`, with its column.
fn cells(row: &Row) -> impl Iterator<Item = (&str, usize)> {
    let mut column = row.margin();
    row.spans
        .iter()
        .flat_map(|span| span.content.graphemes(true))
        .map(move |grapheme| {
            let at = column;
            column += grapheme.width();
            (grapheme, at)
        })
}

fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn matches_in(line: &[(char, Point)], query: &[char], matches: &mut Vec<(Point, Point)>) {
    // Where the next match may start: matches do not overlap.
    let mut next = 0;
    for (start, found) in line.windows(query.len()).enumerate() {
        if start >= next
            && found.iter().map(|&(c, _)| c).eq(query.iter().copied())
            && let (Some(&(_, first)), Some(&(_, last))) = (found.first(), found.last())
        {
            matches.push((first, last));
            next = start + query.len();
        }
    }
}
