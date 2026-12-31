// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A conversation as the UI shows it: its blocks, the place in them, what is selected and searched.
//! That of the session is one, and the log of an agent another.

use std::time::{Duration, Instant, SystemTime};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use fi_core::{Content, Entry, Event, Part, Report};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    text::Span,
};

use crate::{
    app::Effect,
    block::{Body, Detail, Look},
    footer::Totals,
    search::Search,
    text::{Row, clean},
    theme,
    tools::{self, Invocation, State, Tool},
    transcript::{Point, Position, Transcript},
    turn::{self, Turn},
};

/// The rows a turn of the wheel scrolls.
pub(crate) const WHEEL: isize = 3;

/// A part of the conversation that the mouse marks.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Selection {
    /// Where the button was pressed.
    anchor: Point,
    /// Where the pointer is.
    head: Point,
    /// The button is still down.
    dragged: bool,
}

impl Selection {
    /// Its first and last point.
    pub(crate) fn ends(self) -> (Point, Point) {
        (self.anchor.min(self.head), self.anchor.max(self.head))
    }

    /// Whether it marks anything.
    pub(crate) fn is_empty(self) -> bool {
        self.anchor == self.head
    }
}

#[derive(Debug, Default)]
pub(crate) struct Conversation {
    pub(crate) transcript: Transcript,
    pub(crate) totals: Totals,
    pub(crate) search: Option<Search>,
    pub(crate) selection: Option<Selection>,
    /// The last turn, until it is folded.
    turn: Option<Turn>,
    /// When the message of that turn was stored, if it was read from there.
    sent: Option<SystemTime>,
    /// Where it was drawn.
    pub(crate) area: Rect,
    detail: Detail,
    thinking_hidden: bool,
}

impl Conversation {
    /// How blocks are drawn in a window of `width`.
    pub(crate) fn look(&self, width: usize) -> Look {
        // A search looks into the output that is not shown.
        let searching = self.search.as_ref().is_some_and(Search::is_typed);
        Look {
            width,
            detail: self.detail,
            searching,
            thinking_hidden: self.thinking_hidden,
        }
    }

    /// Draws blocks anew if what decides their rows changed. A selection is of rows, so it goes.
    pub(crate) fn relook(&mut self, width: usize) {
        let look = self.look(width);
        if look != self.transcript.look() {
            self.transcript.set_look(look);
            self.selection = None;
        }
    }

    fn height(&self) -> usize {
        usize::from(self.area.height)
    }

    pub(crate) fn scroll(&mut self, rows: isize, now: Instant) {
        self.transcript.scroll(rows, self.height(), now);
    }

    fn page(&self) -> isize {
        isize::try_from(self.height().saturating_sub(2).max(1)).unwrap_or(isize::MAX)
    }

    pub(crate) fn notice(&mut self, notice: impl Into<String>) {
        self.transcript.push(Body::Notice(notice.into()));
    }

    /// Shows what went wrong in the conversation.
    pub(crate) fn fail(&mut self, error: String) {
        self.transcript.push(Body::Error(error));
    }

    /// Folds the turn, if it has something to hide.
    fn fold(&mut self, turn: &Turn, now: Instant) {
        let blocks = self.transcript.blocks();
        let turn_blocks = blocks.get(turn.message..).unwrap_or_default();
        if let Some(line) = turn::line(turn_blocks, turn.took) {
            let height = self.height();
            self.transcript
                .fold(turn.message, line, &turn.answer, height, now);
            self.selection = None;
        }
    }

    /// Folds the turn if its last response made no call.
    fn settle(&mut self, now: Instant) {
        if let Some(turn) = self.turn.take_if(|turn| turn.ended) {
            self.fold(&turn, now);
        }
    }

    /// Shows the stored conversation in place of the one shown. Returns what the user asked in it.
    pub(crate) fn entries(&mut self, entries: &[(SystemTime, Entry)], now: Instant) -> Vec<String> {
        self.transcript.clear();
        self.totals = Totals::default();
        self.selection = None;
        self.turn = None;
        self.add(entries, now)
    }

    /// Shows stored entries after what is shown. Returns what the user asked in them.
    pub(crate) fn add(&mut self, entries: &[(SystemTime, Entry)], now: Instant) -> Vec<String> {
        let mut prompts = Vec::new();
        for &(at, ref entry) in entries {
            match *entry {
                Entry::User(ref content) => {
                    // What fi added to the message follows its text, and is not shown.
                    let mut shown = Vec::new();
                    for (index, content) in content.iter().enumerate() {
                        match *content {
                            Content::Text(ref text) if index == 0 => {
                                prompts.push(clean(text));
                                shown.push(text.clone());
                            }
                            Content::Text(_) => {}
                            Content::Media { ref mime, .. } => shown.push(format!("[{mime}]")),
                        }
                    }
                    self.settle(now);
                    let message = self.transcript.blocks().len();
                    self.transcript.push(Body::User(shown.join("\n")));
                    self.turn = Some(Turn::new(message, Duration::ZERO, now));
                    self.sent = Some(at);
                }
                Entry::Assistant {
                    ref parts, usage, ..
                } => {
                    let mut answer = Vec::new();
                    let mut called = false;
                    for part in parts {
                        match *part {
                            Part::Text(ref text) => {
                                answer.push(self.transcript.blocks().len());
                                self.transcript.push(Body::Answer(text.clone()));
                            }
                            Part::Call(ref call) => {
                                called = true;
                                self.call(call, None);
                            }
                        }
                    }
                    if let Some(ref mut turn) = self.turn {
                        let sent = self.sent.unwrap_or(at);
                        let took = at.duration_since(sent).unwrap_or_default();
                        turn.stored(answer, took, !called);
                    }
                    self.totals.add(usage);
                }
                Entry::Results(ref results) => {
                    if let Some(ref mut turn) = self.turn {
                        turn.ended = false;
                    }
                    for result in results {
                        let done = State::Done {
                            output: tools::output(&result.content),
                            failed: result.failed,
                            took: None,
                        };
                        let waits = |call: &Invocation| call.id == result.call;
                        self.finish(waits, |_| done);
                    }
                }
                Entry::Effort(_) => {}
                Entry::Report(ref report) => {
                    if self.report(report.clone(), now) {
                        self.sent = Some(at);
                    }
                }
                Entry::Compaction(_) => {
                    self.settle(now);
                    self.totals.compacted();
                    self.notice("the conversation was compacted");
                }
            }
        }
        self.settle(now);
        prompts
    }

    /// Takes what happens while fi works.
    pub(crate) fn event(&mut self, event: Event, now: Instant) {
        match event {
            Event::Text(text) => self.piece(Body::Answer(text)),
            Event::Thinking(text) => self.piece(Body::Thinking(text)),
            Event::Call(call) => {
                if let Some(ref mut turn) = self.turn {
                    turn.ended = false;
                }
                self.call(&call, Some(now));
            }
            Event::Sent(text) => {
                if let Some(turn) = self.turn.take_if(|turn| turn.live && turn.ended) {
                    self.fold(&turn, now);
                }
                self.close();
                let message = self.transcript.blocks().len();
                self.transcript.push(Body::User(text));
                self.turn = Some(Turn::new(message, Duration::ZERO, now));
            }
            Event::Report(report) => {
                self.report(report, now);
            }
            Event::Ran(output) => {
                let running = |call: &Invocation| matches!(call.state, State::Running(Some(_)));
                self.finish(running, |since| State::Done {
                    output: tools::output(&output.content),
                    failed: output.failed,
                    took: since.map(|since| now.saturating_duration_since(since)),
                });
            }
            Event::Retry { reason, wait } => {
                // Nothing of the failed try is kept.
                self.transcript.blocks_mut().retain(|block| !block.open);
                self.selection = None;
                let seconds = wait.as_millis().div_ceil(1000);
                self.notice(format!("{reason}; trying again in {seconds} s"));
            }
            Event::Usage(usage) => {
                self.totals.add(usage);
                let blocks = self.transcript.blocks().iter().enumerate();
                let answer = blocks
                    .filter(|&(_, block)| block.open && matches!(block.body, Body::Answer(_)))
                    .map(|(index, _)| index)
                    .collect();
                if let Some(ref mut turn) = self.turn {
                    turn.responded(answer, now);
                }
                self.close();
            }
            Event::Compacted { tokens, bytes } => {
                self.totals.compacted();
                let kib = bytes.div_ceil(1024);
                self.notice(format!("compacted {tokens} tokens into {kib} KiB"));
            }
            Event::CacheMiss { reason, tokens } => {
                self.notice(format!("cache lost: {reason}, about {tokens} tokens"));
            }
            Event::Slowed { reason } => {
                self.notice(format!("fast mode is off, at standard speed now: {reason}"));
            }
            Event::Fallback { from, to, category } => {
                let category = category.as_deref().unwrap_or("no category");
                self.notice(format!("{from} declined ({category}), {to} goes on"));
            }
            Event::Refused {
                category,
                explanation,
                busy,
            } => {
                let category = category.as_deref().unwrap_or("no category");
                self.notice(match explanation {
                    Some(explanation) => format!("declined ({category}): {explanation}"),
                    None => format!("declined ({category})"),
                });
                if let Some(busy) = busy {
                    self.notice(format!("{busy} would go on, but is too busy"));
                }
            }
        }
    }

    /// Shows a report. Whether it starts a turn: one between a call and the response to it does not.
    fn report(&mut self, report: Report, now: Instant) -> bool {
        self.settle(now);
        self.close();
        let block = self.transcript.blocks().len();
        self.transcript.push(Body::Report {
            report: Box::new(report),
            opened: None,
        });
        let works = self.turn.as_ref().is_some_and(|turn| {
            let mut blocks = self.transcript.blocks().iter().skip(turn.message);
            blocks.any(|block| matches!(block.body, Body::Call(_)))
        });
        if !works {
            self.turn = Some(Turn::new(block, Duration::ZERO, now));
        }
        !works
    }

    /// Adds a piece of the response to the block it belongs to.
    fn piece(&mut self, piece: Body) {
        // A command of the user may have come in the middle of the response.
        let blocks = self.transcript.blocks_mut().iter_mut();
        let last = blocks
            .rev()
            .find(|block| !matches!(block.body, Body::Command(_)));
        if let Some(block) = last
            && block.open
        {
            match (&mut block.body, &piece) {
                (&mut Body::Answer(ref mut text), &Body::Answer(ref more))
                | (&mut Body::Thinking(ref mut text), &Body::Thinking(ref more)) => {
                    text.push_str(more);
                    block.stale();
                    return;
                }
                _ => {}
            }
        }
        self.transcript.push(piece);
        if let Some(block) = self.transcript.blocks_mut().last_mut() {
            block.open = true;
        }
    }

    /// Ends the response underway: what comes next starts new blocks.
    fn close(&mut self) {
        for block in self.transcript.blocks_mut() {
            block.open = false;
        }
    }

    fn call(&mut self, call: &fi_core::Call, since: Option<Instant>) {
        self.transcript.push(Body::Call(Box::new(Invocation {
            id: call.id.clone(),
            tool: Tool::parse(&call.name, call.input.get()),
            state: State::Running(since),
        })));
    }

    /// Ends the last running call that `matches`, with what `done` makes of its start.
    fn finish(
        &mut self,
        matches: impl Fn(&Invocation) -> bool,
        done: impl FnOnce(Option<Instant>) -> State,
    ) {
        for block in self.transcript.blocks_mut().iter_mut().rev() {
            if let Body::Call(ref mut call) = block.body
                && let State::Running(since) = call.state
                && matches(call)
            {
                call.state = done(since);
                block.stale();
                return;
            }
        }
    }

    /// Ends the calls that will get no result.
    fn interrupt(&mut self, now: Instant) {
        for block in self.transcript.blocks_mut() {
            if let Body::Call(ref mut call) = block.body
                && let State::Running(Some(since)) = call.state
            {
                call.state = State::Done {
                    output: String::new(),
                    failed: true,
                    took: Some(now.saturating_duration_since(since)),
                };
                block.stale();
            }
        }
    }

    /// Puts the output of the oldest command of the user that runs, and starts the clock of the
    /// next one.
    pub(crate) fn shell_ran(&mut self, output: String, failed: bool, now: Instant) {
        let mut ended = Some((output, failed));
        for block in self.transcript.blocks_mut() {
            if let Body::Command(ref mut run) = block.body
                && let State::Running(since) = run.state
            {
                let Some((output, failed)) = ended.take() else {
                    run.state = State::Running(Some(now));
                    block.stale();
                    return;
                };
                run.state = State::Done {
                    output,
                    failed,
                    took: since.map(|since| now.saturating_duration_since(since)),
                };
                block.stale();
            }
        }
    }

    /// Whether a command of the user runs.
    pub(crate) fn shell_runs(&self) -> bool {
        self.transcript.blocks().iter().any(|block| {
            matches!(block.body, Body::Command(ref run) if matches!(run.state, State::Running(_)))
        })
    }

    /// The work ended: nothing of it goes on.
    pub(crate) fn stopped(&mut self, now: Instant) {
        self.close();
        self.interrupt(now);
        if let Some(ref mut turn) = self.turn {
            turn.live = false;
        }
    }

    /// The work ended with an answer: its turn is folded.
    pub(crate) fn finished(&mut self, now: Instant) {
        if let Some(turn) = self.turn.take() {
            self.fold(&turn, now);
        }
    }

    /// What a search found may be elsewhere now.
    pub(crate) fn outdated(&mut self) {
        if let Some(ref mut search) = self.search {
            search.outdated();
        }
    }

    /// Takes a key that moves in the conversation, searches it, or copies from it. `None` if it is
    /// none of those.
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "every other key is for what is around the conversation"
    )]
    pub(crate) fn key(&mut self, key: KeyEvent, now: Instant) -> Option<Vec<Effect>> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Char('f' | 'F') if control && shift => self.open_search(),
            KeyCode::PageUp => self.scroll(-self.page(), now),
            KeyCode::PageDown => self.scroll(self.page(), now),
            KeyCode::Home if control => self.transcript.go_to_start(now),
            KeyCode::End if control => self.transcript.follow(),
            KeyCode::Up if control && shift => self.transcript.jump(false, self.height(), now),
            KeyCode::Down if control && shift => self.transcript.jump(true, self.height(), now),
            KeyCode::Char('o') if control => {
                self.detail = self.detail.next();
                self.transcript.forget_clicks();
            }
            KeyCode::Char('t') if control => self.thinking_hidden = !self.thinking_hidden,
            _ if self.search.is_some() => self.search_key(key, now),
            KeyCode::Char('x') if control => return Some(self.copy_answer()),
            _ => return None,
        }
        Some(Vec::new())
    }

    /// Takes the mouse.
    pub(crate) fn mouse(&mut self, mouse: MouseEvent, now: Instant) -> Vec<Effect> {
        let (column, row) = (mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::ScrollUp => self.scroll(-WHEEL, now),
            MouseEventKind::ScrollDown => self.scroll(WHEEL, now),
            MouseEventKind::Down(MouseButton::Left) => {
                let inside = row >= self.area.y && row < self.area.bottom();
                self.selection =
                    inside
                        .then(|| self.point(column, row, now))
                        .flatten()
                        .map(|point| Selection {
                            anchor: point,
                            head: point,
                            dragged: true,
                        });
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if self.selection.is_some_and(|selection| selection.dragged) {
                    if row <= self.area.y {
                        self.scroll(-1, now);
                    } else if row + 1 >= self.area.bottom() {
                        self.scroll(1, now);
                    }
                    let point = self.point(column, row, now);
                    if let (Some(selection), Some(point)) = (self.selection.as_mut(), point) {
                        selection.head = point;
                    }
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let Some(selection) = self.selection.filter(|selection| selection.dragged) else {
                    return Vec::new();
                };
                if selection.is_empty() {
                    self.selection = None;
                    self.click(selection.anchor.at, row, now);
                    return Vec::new();
                }
                if let Some(selection) = self.selection.as_mut() {
                    selection.dragged = false;
                }
                return self.copy_selection(now);
            }
            MouseEventKind::Down(_)
            | MouseEventKind::Drag(_)
            | MouseEventKind::Up(_)
            | MouseEventKind::Moved
            | MouseEventKind::ScrollLeft
            | MouseEventKind::ScrollRight => {}
        }
        Vec::new()
    }

    /// Copies what the mouse marks. Without text, the clipboard keeps what it has.
    pub(crate) fn copy_selection(&mut self, now: Instant) -> Vec<Effect> {
        let Some(selection) = self.selection.filter(|selection| !selection.is_empty()) else {
            return Vec::new();
        };
        let (from, to) = selection.ends();
        let text = self.transcript.text(from, to, now);
        if text.is_empty() {
            return Vec::new();
        }
        vec![Effect::Copy(text)]
    }

    fn copy_answer(&mut self) -> Vec<Effect> {
        let mut blocks = self.transcript.blocks().iter().rev();
        let answer = blocks.find_map(|block| match block.body {
            Body::Answer(ref text) => Some(clean(text)),
            Body::User(_)
            | Body::Thinking(_)
            | Body::Call(_)
            | Body::Command(_)
            | Body::Report { .. }
            | Body::Fold { .. }
            | Body::Notice(_)
            | Body::Error(_) => None,
        });
        match answer {
            Some(answer) => {
                self.notice("copied the last answer");
                vec![Effect::Copy(answer)]
            }
            None => Vec::new(),
        }
    }

    fn open_search(&mut self) {
        self.search.get_or_insert_default();
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "the search has a few keys of its own, among all there are"
    )]
    fn search_key(&mut self, key: KeyEvent, now: Instant) {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => self.close_search(now),
            KeyCode::Char('c') if control => self.close_search(now),
            KeyCode::Enter => {
                let back = key.modifiers.contains(KeyModifiers::SHIFT);
                self.step_search(back, now);
            }
            KeyCode::Backspace => self.type_search(
                |query| {
                    query.pop();
                },
                now,
            ),
            KeyCode::Char(c) if !control => self.type_search(|query| query.push(c), now),
            _ => {}
        }
    }

    /// Ends the search. The turns it opened that are on screen stay open.
    fn close_search(&mut self, now: Instant) {
        let shown = self.transcript.view(self.height(), now);
        self.transcript.keep_open(&shown);
        self.search = None;
    }

    /// Changes the query, and goes to the first match from the top of the window on.
    pub(crate) fn type_search(&mut self, change: impl FnOnce(&mut String), now: Instant) {
        let top = self.transcript.view(self.height(), now).first().copied();
        let Some(ref mut search) = self.search else {
            return;
        };
        change(search.query_mut());
        self.relook(usize::from(self.area.width));
        if let Some(ref mut search) = self.search {
            search.run(&mut self.transcript, now);
            if let Some(found) = search.first_from(top) {
                self.transcript
                    .show(found, usize::from(self.area.height), now);
            }
        }
    }

    fn step_search(&mut self, back: bool, now: Instant) {
        let height = self.height();
        if let Some(ref mut search) = self.search {
            search.refresh(&mut self.transcript, now);
            if let Some(found) = search.step(back) {
                self.transcript.show(found, height, now);
            }
        }
    }

    /// The point of the conversation under the pointer.
    fn point(&mut self, column: u16, row: u16, now: Instant) -> Option<Point> {
        let rows = self.transcript.view(self.height(), now);
        let index = usize::from(row.saturating_sub(self.area.y));
        let at = rows.get(index).or_else(|| rows.last())?;
        Some(Point {
            at: *at,
            column: usize::from(column),
        })
    }

    /// Opens or closes the report at `at`, or the turn whose line is there, if the button was
    /// released on it.
    fn click(&mut self, at: Position, row: u16, now: Instant) {
        let shown = self.transcript.view(self.height(), now);
        if shown.get(usize::from(row.saturating_sub(self.area.y))) == Some(&at) {
            self.transcript.toggle(at, self.height(), now);
        }
    }

    /// Draws the rows that `area` shows.
    pub(crate) fn draw(&mut self, area: Rect, buffer: &mut Buffer, now: Instant) {
        if area.width != self.area.width {
            self.selection = None;
        }
        self.area = area;
        self.relook(usize::from(area.width));
        self.transcript.tick();
        if let Some(ref mut search) = self.search {
            search.refresh(&mut self.transcript, now);
        }
        let shown = self.transcript.view(usize::from(area.height), now);
        for (y, at) in (area.top()..area.bottom()).zip(shown) {
            let Some(row) = self.transcript.row(at) else {
                continue;
            };
            draw_row(buffer, area, y, row);
            self.highlight(buffer, y, at, row);
        }
    }

    /// Marks what of the row at `at` is selected, or matches the search.
    fn highlight(&self, buffer: &mut Buffer, y: u16, at: Position, row: &Row) {
        let area = self.area;
        let start = row.margin();
        let end = start + row.spans.iter().map(Span::width).sum::<usize>();
        let columns = |from: (Position, usize), to: (Position, usize)| {
            let first = if from.0 == at {
                from.1.max(start)
            } else {
                start
            };
            let after = if to.0 == at { (to.1 + 1).min(end) } else { end };
            // A column past the window has no cell.
            (first..after).filter_map(|column| area.left().checked_add(u16::try_from(column).ok()?))
        };
        if let Some(ref search) = self.search {
            for (from, to, current) in search.on(at) {
                let mut style = Style::new()
                    .bg(theme::SEARCH_MATCH_BG)
                    .fg(theme::SEARCH_MATCH_TEXT);
                if current {
                    style = style.add_modifier(Modifier::REVERSED);
                }
                for x in columns((from.at, from.column), (to.at, to.column)) {
                    if let Some(cell) = buffer.cell_mut((x, y)) {
                        cell.set_style(style);
                    }
                }
            }
        }
        if let Some(selection) = self.selection.filter(|selection| !selection.is_empty()) {
            let (from, to) = selection.ends();
            if from.at <= at && at <= to.at {
                for x in columns((from.at, from.column), (to.at, to.column)) {
                    if let Some(cell) = buffer.cell_mut((x, y)) {
                        cell.set_style(Style::new().add_modifier(Modifier::REVERSED));
                    }
                }
            }
        }
    }
}

fn draw_row(buffer: &mut Buffer, area: Rect, y: u16, row: &Row) {
    if let Some(bg) = row.bg {
        let line = Rect {
            y,
            height: 1,
            ..area
        };
        buffer.set_style(line, Style::new().bg(bg));
    }
    let mut x = area.left();
    for span in row.lead.iter().chain(&row.spans) {
        // The buffer cuts what does not fit.
        (x, _) = buffer.set_span(x, y, span, u16::MAX);
    }
}
