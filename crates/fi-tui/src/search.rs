// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The search in the conversation.

use std::time::Instant;

use crate::{
    text::{clean, truncate},
    transcript::{Point, Position, Transcript},
};

/// A search that is open.
#[derive(Debug, Default)]
pub(crate) struct Search {
    query: String,
    matches: Vec<(Point, Point)>,
    /// The match that is gone to.
    current: usize,
    /// The conversation changed since the matches were found.
    outdated: bool,
}

impl Search {
    pub(crate) fn query_mut(&mut self) -> &mut String {
        &mut self.query
    }

    /// Whether there is something to look for.
    pub(crate) fn is_typed(&self) -> bool {
        !self.query.is_empty()
    }

    pub(crate) fn outdated(&mut self) {
        self.outdated = true;
    }

    /// Finds the matches anew.
    pub(crate) fn run(&mut self, transcript: &mut Transcript, now: Instant) {
        self.matches = transcript.find(&self.query, now);
        self.current = self.current.min(self.matches.len().saturating_sub(1));
        self.outdated = false;
    }

    /// Finds the matches anew if the conversation changed.
    pub(crate) fn refresh(&mut self, transcript: &mut Transcript, now: Instant) {
        if self.outdated {
            self.run(transcript, now);
        }
    }

    /// Goes to the first match from `top` on, or to the last one. Gives its row.
    pub(crate) fn first_from(&mut self, top: Option<Position>) -> Option<Position> {
        let below = self
            .matches
            .iter()
            .position(|&(start, _)| Some(start.at) >= top);
        self.current = below.unwrap_or(self.matches.len().saturating_sub(1));
        self.matches.get(self.current).map(|&(start, _)| start.at)
    }

    /// Goes to the next match, or to the one before. Gives its row.
    pub(crate) fn step(&mut self, back: bool) -> Option<Position> {
        let count = self.matches.len();
        if count == 0 {
            return None;
        }
        let step = if back { count - 1 } else { 1 };
        self.current = (self.current + step) % count;
        self.matches.get(self.current).map(|&(start, _)| start.at)
    }

    /// The matches that are partly in the row at `at`, each with whether it is the current one.
    pub(crate) fn on(&self, at: Position) -> impl Iterator<Item = (Point, Point, bool)> {
        let first = self.matches.partition_point(|&(_, end)| end.at < at);
        self.matches
            .iter()
            .enumerate()
            .skip(first)
            .take_while(move |&(_, &(start, _))| start.at <= at)
            .map(|(index, &(start, end))| (start, end, index == self.current))
    }

    /// What the line of the search says in `width` columns. A long query is cut, not the count.
    pub(crate) fn line(&self, width: usize) -> String {
        let count = self.matches.len();
        let found = match (self.query.is_empty(), count) {
            (true, _) => String::new(),
            (false, 0) => "  no match".to_owned(),
            (false, _) => format!("  {}/{count}", self.current + 1),
        };
        let query = clean(&format!("search: {}", self.query));
        let query = truncate(&query, width.saturating_sub(found.len()));
        format!("{query}{found}")
    }
}
