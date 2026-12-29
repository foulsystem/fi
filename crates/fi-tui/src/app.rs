// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the UI knows, and what keys and news from fi do to it. Nothing here touches a terminal,
//! a clipboard or a process: that is asked for with an [`Effect`].

use std::time::{Duration, Instant};

use crossterm::event::{
    Event as Input, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use fi_core::{Content, Effort, Entry, Event, Part};
use ratatui::{buffer::Buffer, layout::Rect};

use crate::{
    Command, Update,
    block::{Body, Look},
    footer::{Footer, Totals},
    prompt::Prompt,
    search::Search,
    text::clean,
    tools::{self, Invocation, State, Tool},
    transcript::{Point, Transcript},
    view,
};

/// The time within which a second `Ctrl+C` quits.
const TWICE: Duration = Duration::from_millis(500);

/// The rows a turn of the wheel scrolls.
const WHEEL: isize = 3;

/// Something the UI asks of what runs it.
#[derive(Debug)]
pub(crate) enum Effect {
    /// Tell fi.
    Command(Command),
    /// Put the text in the clipboard.
    Copy(String),
    /// Open the editor on the text.
    Edit(String),
}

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
pub(crate) struct App {
    pub(crate) transcript: Transcript,
    pub(crate) prompt: Prompt,
    pub(crate) footer: Footer,
    pub(crate) totals: Totals,
    /// The messages that go out after the calls of the response.
    pub(crate) waiting_now: Vec<String>,
    /// The messages that go out once the work is done.
    pub(crate) waiting_end: Vec<String>,
    /// Since when fi works.
    pub(crate) working: Option<Instant>,
    pub(crate) search: Option<Search>,
    pub(crate) selection: Option<Selection>,
    /// Where the conversation was drawn.
    pub(crate) area: Rect,
    expanded: bool,
    thinking_hidden: bool,
    /// When `Ctrl+C` was last pressed.
    cleared: Option<Instant>,
}

impl App {
    /// Draws the whole window.
    pub(crate) fn draw(&mut self, area: Rect, buffer: &mut Buffer, now: Instant) {
        view::draw(self, area, buffer, now);
    }

    /// How blocks are drawn in a window of `width`.
    pub(crate) fn look(&self, width: usize) -> Look {
        // A search looks into the output that is not shown.
        let searching = self.search.as_ref().is_some_and(Search::is_typed);
        Look {
            width,
            expanded: self.expanded || searching,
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

    fn scroll(&mut self, rows: isize, now: Instant) {
        self.transcript.scroll(rows, self.height(), now);
    }

    fn page(&self) -> isize {
        isize::try_from(self.height().saturating_sub(2).max(1)).unwrap_or(isize::MAX)
    }

    fn notice(&mut self, notice: impl Into<String>) {
        self.transcript.push(Body::Notice(notice.into()));
    }

    /// Takes what fi says.
    pub(crate) fn update(&mut self, update: Update, now: Instant) {
        match update {
            Update::Entries(entries) => self.entries(&entries),
            Update::Event(event) => self.event(event, now),
            Update::Waiting { now, end } => {
                self.waiting_now = now;
                self.waiting_end = end;
            }
            Update::Working(true) => {
                self.working.get_or_insert(now);
            }
            Update::Working(false) => {
                self.working = None;
                self.close();
                self.interrupt(now);
            }
            Update::Footer(footer) => self.footer = footer,
            Update::Notice(notice) => self.notice(notice),
            Update::Error(error) => self.transcript.push(Body::Error(error)),
            Update::Restore(text) => self.prompt.prepend(&clean(&text)),
        }
        if let Some(ref mut search) = self.search {
            search.outdated();
        }
    }

    /// Shows the stored conversation in place of the one shown.
    fn entries(&mut self, entries: &[Entry]) {
        self.transcript.clear();
        self.totals = Totals::default();
        self.selection = None;
        let mut prompts = Vec::new();
        for entry in entries {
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
                    self.transcript.push(Body::User(shown.join("\n")));
                }
                Entry::Assistant {
                    ref parts, usage, ..
                } => {
                    for part in parts {
                        match *part {
                            Part::Text(ref text) => {
                                self.transcript.push(Body::Answer(text.clone()));
                            }
                            Part::Call(ref call) => self.call(call, None),
                        }
                    }
                    self.totals.add(usage);
                }
                Entry::Results(ref results) => {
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
                Entry::Compaction(_) => {
                    self.totals.compacted();
                    self.notice("the conversation was compacted");
                }
            }
        }
        self.prompt.remember(prompts);
    }

    /// Takes what happens while fi works.
    fn event(&mut self, event: Event, now: Instant) {
        match event {
            Event::Text(text) => self.piece(Body::Answer(text)),
            Event::Thinking(text) => self.piece(Body::Thinking(text)),
            Event::Call(call) => self.call(&call, Some(now)),
            Event::Sent(text) => {
                self.close();
                self.transcript.push(Body::User(text));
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
                let blocks = self.transcript.blocks_mut();
                while blocks.last().is_some_and(|block| block.open) {
                    blocks.pop();
                }
                self.selection = None;
                let seconds = wait.as_millis().div_ceil(1000);
                self.notice(format!("{reason}; trying again in {seconds} s"));
            }
            Event::Usage(usage) => {
                self.totals.add(usage);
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
        }
    }

    /// Adds a piece of the response to the block it belongs to.
    fn piece(&mut self, piece: Body) {
        if let Some(block) = self.transcript.blocks_mut().last_mut()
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
        self.transcript
            .blocks_mut()
            .iter_mut()
            .rev()
            .take_while(|block| block.open)
            .for_each(|block| block.open = false);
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

    /// Takes a key, a paste or the mouse.
    pub(crate) fn input(&mut self, input: Input, now: Instant) -> Vec<Effect> {
        match input {
            Input::Key(key) if key.kind != KeyEventKind::Release => self.key(key, now),
            Input::Mouse(mouse) => self.mouse(mouse, now),
            Input::Paste(text) => {
                let text = clean(&text.replace("\r\n", "\n").replace('\r', "\n"));
                match self.search {
                    Some(_) => self.type_search(|query| query.push_str(&text), now),
                    None => self.prompt.insert(&text),
                }
                Vec::new()
            }
            Input::Key(_) | Input::Resize(..) | Input::FocusGained | Input::FocusLost => Vec::new(),
        }
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "every key that means nothing to the UI is for the prompt"
    )]
    fn key(&mut self, key: KeyEvent, now: Instant) -> Vec<Effect> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let cleared = self.cleared.take();
        let command = |command| vec![Effect::Command(command)];
        match key.code {
            KeyCode::Char('f' | 'F') if control && shift => self.open_search(),
            KeyCode::PageUp => self.scroll(-self.page(), now),
            KeyCode::PageDown => self.scroll(self.page(), now),
            KeyCode::Home if control => self.transcript.go_to_start(now),
            KeyCode::End if control => self.transcript.follow(),
            KeyCode::Up if control && shift => self.transcript.jump(false, self.height(), now),
            KeyCode::Down if control && shift => self.transcript.jump(true, self.height(), now),
            KeyCode::Char('o') if control => self.expanded = !self.expanded,
            KeyCode::Char('t') if control => self.thinking_hidden = !self.thinking_hidden,
            _ if self.search.is_some() => self.search_key(key, now),
            KeyCode::Esc if self.working.is_some() => return command(Command::Stop),
            KeyCode::Esc => self.selection = None,
            KeyCode::Char('c') if control => {
                if cleared.is_some_and(|at| now.saturating_duration_since(at) <= TWICE) {
                    return command(Command::Quit);
                }
                self.prompt.clear();
                self.cleared = Some(now);
            }
            KeyCode::Char('d') if control && self.prompt.is_empty() => {
                return command(Command::Quit);
            }
            KeyCode::Char('j') if control => self.prompt.newline(),
            KeyCode::Char('g') if control => return vec![Effect::Edit(self.prompt.text())],
            KeyCode::Char('x') if control => return self.copy_answer(),
            KeyCode::Enter if shift || control => self.prompt.newline(),
            KeyCode::Enter if alt => return self.send(Command::SendAtEnd),
            KeyCode::Enter => return self.send(Command::Send),
            KeyCode::BackTab => return self.next_effort(),
            KeyCode::Tab if shift => return self.next_effort(),
            KeyCode::Up if alt => return command(Command::TakeBack),
            KeyCode::Up if key.modifiers.is_empty() => self.prompt.up(),
            KeyCode::Down if key.modifiers.is_empty() => self.prompt.down(),
            _ => self.prompt.key(key),
        }
        Vec::new()
    }

    /// Sends the prompt, or does what it names.
    fn send(&mut self, message: fn(String) -> Command) -> Vec<Effect> {
        let text = self.prompt.text();
        if text.trim().is_empty() {
            return Vec::new();
        }
        let command = match text.trim() {
            "/quit" => Command::Quit,
            "/new" | "/compact" if self.working.is_some() => {
                self.notice("fi is working: press Esc to stop it first");
                return Vec::new();
            }
            "/new" => Command::New,
            "/compact" => Command::Compact,
            _ => {
                self.transcript.follow();
                return vec![Effect::Command(message(self.prompt.submit()))];
            }
        };
        self.prompt.clear();
        vec![Effect::Command(command)]
    }

    fn next_effort(&mut self) -> Vec<Effect> {
        self.footer.effort = match self.footer.effort {
            Effort::Low => Effort::Medium,
            Effort::Medium => Effort::High,
            Effort::High => Effort::Xhigh,
            Effort::Xhigh => Effort::Max,
            Effort::Max => Effort::Low,
        };
        vec![Effect::Command(Command::Effort(self.footer.effort))]
    }

    fn copy_answer(&mut self) -> Vec<Effect> {
        let mut blocks = self.transcript.blocks().iter().rev();
        let answer = blocks.find_map(|block| match block.body {
            Body::Answer(ref text) => Some(clean(text)),
            Body::User(_)
            | Body::Thinking(_)
            | Body::Call(_)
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

    /// Takes what the editor gave back.
    pub(crate) fn edited(&mut self, text: Result<String, String>) {
        match text {
            Ok(text) => self.prompt.set(&clean(&text)),
            Err(error) => self.transcript.push(Body::Error(error)),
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
            KeyCode::Esc => self.search = None,
            KeyCode::Char('c') if control => self.search = None,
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

    /// Changes the query, and goes to the first match from the top of the window on.
    fn type_search(&mut self, change: impl FnOnce(&mut String), now: Instant) {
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

    fn mouse(&mut self, mouse: MouseEvent, now: Instant) -> Vec<Effect> {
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
                    return Vec::new();
                }
                if let Some(selection) = self.selection.as_mut() {
                    selection.dragged = false;
                }
                let (from, to) = selection.ends();
                let text = self.transcript.text(from, to, now);
                return vec![Effect::Copy(text)];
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
}
