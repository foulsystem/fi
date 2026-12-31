// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the UI knows, and what keys and news from fi do to it. Nothing here touches a terminal,
//! a clipboard or a process: that is asked for with an [`Effect`].

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::{
    Event as Input, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use fi_core::{Content, Effort, Entry, Event, Part, Report};
use ratatui::{buffer::Buffer, layout::Rect};

use crate::{
    Command, Update,
    block::{Body, Detail, Look},
    footer::{Footer, Totals},
    list::Picker,
    menu::{self, Action, Menu, SIDE, Word},
    prompt::Prompt,
    review::Review,
    search::Search,
    side::Side,
    table::Tables,
    text::clean,
    tools::{self, Invocation, State, Tool, UserRun},
    transcript::{Point, Position, Transcript},
    turn::{self, Turn},
    view,
};

/// The time within which a second `Ctrl+C` quits, and a second `Esc` opens the tree.
const TWICE: Duration = Duration::from_millis(500);

/// What is said of a thing that cannot be done while fi works.
const BUSY: &str = "fi is working: press Esc to stop it first";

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
    /// Stop fi until the shell continues it.
    Suspend,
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

/// The files of the working directory while an `@` is typed.
#[derive(Debug, Default)]
enum Files {
    #[default]
    Unasked,
    Asked,
    Known(Vec<String>),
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
    /// The list above the prompt, while it is open.
    pub(crate) menu: Option<Menu>,
    /// What is open in place of the prompt.
    pub(crate) picker: Option<Picker>,
    /// The last side question, while it is closed.
    side: Option<Box<Side>>,
    /// How many side questions were asked.
    asked: u64,
    /// What is open in place of all but the footer.
    pub(crate) review: Option<Review>,
    files: Files,
    /// The last turn, until it is folded.
    turn: Option<Turn>,
    /// Where the conversation was drawn.
    pub(crate) area: Rect,
    detail: Detail,
    thinking_hidden: bool,
    /// When `Ctrl+C` was last pressed.
    cleared: Option<Instant>,
    /// When `Esc` was last pressed and had nothing else to do.
    escaped: Option<Instant>,
}

impl App {
    /// Draws the whole window. `wall` is the time of day at `now`.
    pub(crate) fn draw(&mut self, area: Rect, buffer: &mut Buffer, now: Instant, wall: SystemTime) {
        view::draw(self, area, buffer, now, wall);
    }

    /// Whether something runs that shows its time.
    pub(crate) fn busy(&self) -> bool {
        self.working.is_some() || self.shell_runs()
    }

    /// Whether a command of the user runs.
    fn shell_runs(&self) -> bool {
        self.transcript.blocks().iter().any(|block| {
            matches!(block.body, Body::Command(ref run) if matches!(run.state, State::Running(_)))
        })
    }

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

    fn scroll(&mut self, rows: isize, now: Instant) {
        self.transcript.scroll(rows, self.height(), now);
    }

    fn page(&self) -> isize {
        isize::try_from(self.height().saturating_sub(2).max(1)).unwrap_or(isize::MAX)
    }

    fn notice(&mut self, notice: impl Into<String>) {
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

    /// Takes what fi says.
    pub(crate) fn update(&mut self, update: Update, now: Instant, wall: SystemTime) {
        match update {
            Update::Entries(entries) => self.entries(&entries, now),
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
                if let Some(ref mut turn) = self.turn {
                    turn.live = false;
                }
            }
            Update::Finished => {
                if let Some(turn) = self.turn.take() {
                    self.fold(&turn, now);
                }
            }
            Update::Footer(footer) => self.footer = footer,
            Update::Notice(notice) => self.notice(notice),
            Update::Error(error) => self.fail(error),
            Update::Restore(text) => {
                self.close_menu();
                self.prompt.prepend(&clean(&text));
            }
            Update::ShellRan { output, failed } => self.shell_ran(output, failed, now),
            Update::Files(mut names) => {
                if !matches!(self.files, Files::Unasked) {
                    // A name that is not drawn as it is would complete to another one.
                    names.retain(|name| !name.chars().any(char::is_control));
                    self.files = Files::Known(names);
                    self.offer_files();
                }
            }
            Update::Review(files) => {
                if let Some(review) = Review::new(files) {
                    self.close_menu();
                    self.selection = None;
                    self.review = Some(review);
                }
            }
            Update::Sessions(rows) => {
                if let Some(Picker::Sessions(ref mut list)) = self.picker {
                    list.fill(rows, false);
                }
            }
            Update::Models { models, loading } => {
                if let Some(Picker::Models(ref mut list)) = self.picker {
                    list.fill(models, loading);
                }
            }
            Update::Tree { entries, head } => {
                if let Some(Picker::Tree(ref mut tree)) = self.picker {
                    tree.fill(entries, head);
                }
            }
            Update::Side { id, news } => {
                if let Some(Picker::Side(ref mut side)) = self.picker
                    && side.id == id
                {
                    side.news(news);
                }
            }
            Update::SideForgotten => {
                self.side = None;
                self.picker
                    .take_if(|picker| matches!(*picker, Picker::Side(_)));
            }
            Update::Context { rows, compaction } => {
                if let Some(Picker::Context(ref mut list)) = self.picker {
                    let tokens = rows.iter().map(|row| row.tokens).sum();
                    let limit = self.footer.limit_at(Some(tokens), wall);
                    list.hold(rows, compaction, limit);
                }
            }
            Update::Tables(tables) => {
                // Something else may have been opened while they were read.
                if self.picker.is_none()
                    && let Some(tables) = Tables::new(tables)
                {
                    self.close_menu();
                    self.picker = Some(Picker::Tables(Box::new(tables)));
                }
            }
        }
        if let Some(ref mut search) = self.search {
            search.outdated();
        }
    }

    /// Shows the stored conversation in place of the one shown.
    fn entries(&mut self, entries: &[(SystemTime, Entry)], now: Instant) {
        self.transcript.clear();
        self.totals = Totals::default();
        self.selection = None;
        self.turn = None;
        let mut prompts = Vec::new();
        // When the message of the turn was stored.
        let mut sent = UNIX_EPOCH;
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
                    sent = at;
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
                        sent = at;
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
        self.prompt.remember(prompts);
    }

    /// Takes what happens while fi works.
    fn event(&mut self, event: Event, now: Instant) {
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
    fn shell_ran(&mut self, output: String, failed: bool, now: Instant) {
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

    /// Takes a key, a paste or the mouse.
    pub(crate) fn input(&mut self, input: Input, now: Instant) -> Vec<Effect> {
        match input {
            Input::Key(key) if key.kind != KeyEventKind::Release => self.key(key, now),
            Input::Mouse(mouse) => self.mouse(mouse, now),
            Input::Paste(text) => {
                let text = clean(&text.replace("\r\n", "\n").replace('\r', "\n"));
                if let Some(ref mut review) = self.review {
                    review.paste(&text);
                    Vec::new()
                } else if let Some(ref mut picker) = self.picker {
                    picker.paste(&text);
                    Vec::new()
                } else if self.search.is_some() {
                    self.type_search(|query| query.push_str(&text), now);
                    Vec::new()
                } else {
                    self.edit(|prompt| prompt.insert(&text))
                }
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
        let escaped = self.escaped.take();
        if key.code == KeyCode::Char('z') && control {
            return vec![Effect::Suspend];
        }
        // A shortcut that the terminal has no use for is not text.
        if matches!(key.code, KeyCode::Char(_)) && key.modifiers.contains(KeyModifiers::SUPER) {
            return match key.code {
                KeyCode::Char('c') => self.copy_selection(now),
                _ => Vec::new(),
            };
        }
        if self.review.is_some() {
            self.review_key(key);
            return Vec::new();
        }
        if self.picker.is_some() {
            return self.picker_key(key);
        }
        let command = |command| vec![Effect::Command(command)];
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
            KeyCode::Char('l') if control => return self.ask(Command::Models),
            KeyCode::Up if self.menu.is_some() && key.modifiers.is_empty() => self.step_menu(true),
            KeyCode::Down if self.menu.is_some() && key.modifiers.is_empty() => {
                self.step_menu(false);
            }
            KeyCode::Tab if self.menu.is_some() && key.modifiers.is_empty() => self.take(),
            KeyCode::Enter if self.menu.is_some() && key.modifiers.is_empty() => {
                return self.choose(now);
            }
            KeyCode::Esc if self.menu.is_some() => self.menu = None,
            KeyCode::Esc if self.shell_runs() => return command(Command::StopShell),
            KeyCode::Esc if self.working.is_some() => return command(Command::Stop),
            KeyCode::Esc => {
                self.selection = None;
                if self.prompt.is_empty() {
                    if escaped.is_some_and(|at| now.saturating_duration_since(at) <= TWICE) {
                        return self.ask(Command::Tree);
                    }
                    self.escaped = Some(now);
                }
            }
            KeyCode::Char('c') if control => {
                if cleared.is_some_and(|at| now.saturating_duration_since(at) <= TWICE) {
                    return command(Command::Quit);
                }
                self.prompt.clear();
                self.close_menu();
                self.cleared = Some(now);
            }
            KeyCode::Char('d') if control && self.prompt.is_empty() => {
                return command(Command::Quit);
            }
            KeyCode::Char('j') if control => return self.edit(Prompt::newline),
            KeyCode::Char('g') if control => return vec![Effect::Edit(self.prompt.text())],
            KeyCode::Char('x') if control => return self.copy_answer(),
            KeyCode::Enter if shift || control => return self.edit(Prompt::newline),
            KeyCode::Enter if alt => return self.send(Command::SendAtEnd, now),
            KeyCode::Enter => return self.send(Command::Send, now),
            KeyCode::BackTab => return self.next_effort(),
            KeyCode::Tab if shift => return self.next_effort(),
            KeyCode::Up if alt => return command(Command::TakeBack),
            KeyCode::Up if key.modifiers.is_empty() => {
                self.close_menu();
                self.prompt.up();
            }
            KeyCode::Down if key.modifiers.is_empty() => {
                self.close_menu();
                self.prompt.down();
            }
            _ => return self.edit(|prompt| prompt.key(key)),
        }
        Vec::new()
    }

    /// Sends the prompt, or does what it names.
    fn send(&mut self, message: fn(String) -> Command, now: Instant) -> Vec<Effect> {
        self.close_menu();
        let text = self.prompt.text();
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        if let Some((named, argument)) = menu::named(trimmed, self.footer.children.is_some()) {
            if named.waits && self.working.is_some() {
                self.notice(BUSY);
                return Vec::new();
            }
            match named.action {
                Action::Ask(ref command) => {
                    self.prompt.clear();
                    return self.ask(command.clone());
                }
                Action::Side => {
                    self.prompt.submit();
                    return self.ask_side(argument.to_owned());
                }
                Action::Effort => {
                    self.prompt.clear();
                    return self.ask_effort(argument);
                }
            }
        }
        self.transcript.follow();
        if let Some((command, told)) = shell(trimmed) {
            self.prompt.submit();
            return self.run(command.to_owned(), told, now);
        }
        vec![Effect::Command(message(self.prompt.submit()))]
    }

    /// Asks fi for `command`, and opens what shows the answer, if it has one.
    fn ask(&mut self, command: Command) -> Vec<Effect> {
        self.close_menu();
        self.picker = Picker::of(&command);
        vec![Effect::Command(command)]
    }

    /// Changes the effort to the one called `name`. Without one, opens the list of them.
    fn ask_effort(&mut self, name: &str) -> Vec<Effect> {
        if name.is_empty() {
            self.picker = Some(Picker::efforts(self.footer.effort));
            return Vec::new();
        }
        let mut efforts = Effort::ALL.into_iter();
        if let Some(effort) = efforts.find(|effort| effort.name().eq_ignore_ascii_case(name)) {
            return self.set_effort(effort);
        }
        let names = Effort::ALL.map(Effort::name).join(", ");
        self.notice(format!("no effort is called {name}: choose one of {names}"));
        Vec::new()
    }

    /// Asks `question` beside the conversation. Without one, shows the last one again.
    fn ask_side(&mut self, question: String) -> Vec<Effect> {
        if question.is_empty() {
            match self.side.take() {
                Some(side) => self.picker = Some(Picker::Side(side)),
                None => self.notice("no side question yet: type one after /btw"),
            }
            return Vec::new();
        }
        self.asked += 1;
        let id = self.asked;
        self.side = None;
        self.picker = Some(Picker::Side(Box::new(Side::new(id, question.clone()))));
        vec![Effect::Command(Command::Side { id, question })]
    }

    /// Takes a key for the review. Once closed, its comments are in the prompt, to be sent.
    fn review_key(&mut self, key: KeyEvent) {
        if let Some(review) = self.review.take_if(|review| review.key(key))
            && let Some(message) = review.message()
        {
            self.prompt.prepend(&message);
        }
    }

    /// Takes a key for what is open in place of the prompt.
    fn picker_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let Some(picked) = self.picker.as_mut().and_then(|picker| picker.key(key)) else {
            return Vec::new();
        };
        if let Some(Picker::Side(side)) = self.picker.take() {
            self.side = Some(side);
        }
        // fi may have started to work since it was opened.
        let waits = matches!(
            picked.command,
            Some(Command::Resume(_) | Command::Branch(_))
        );
        if waits && self.working.is_some() {
            self.notice(BUSY);
            return Vec::new();
        }
        if let Some(ref prompt) = picked.prompt {
            self.prompt.prepend(prompt);
        }
        if let Some(Command::Effort(effort)) = picked.command {
            return self.set_effort(effort);
        }
        picked.command.map(Effect::Command).into_iter().collect()
    }

    /// Shows a command of the user, and asks fi to run it.
    fn run(&mut self, command: String, told: bool, now: Instant) -> Vec<Effect> {
        let waits = self.shell_runs();
        self.transcript.push(Body::Command(Box::new(UserRun {
            command: command.clone(),
            told,
            state: State::Running((!waits).then_some(now)),
        })));
        vec![Effect::Command(Command::Shell { command, told })]
    }

    /// Changes the prompt, and the list above it with it.
    fn edit(&mut self, change: impl FnOnce(&mut Prompt)) -> Vec<Effect> {
        let text = self.prompt.text();
        let cursor = self.prompt.cursor();
        change(&mut self.prompt);
        if self.prompt.text() != text {
            return self.suggest();
        }
        if self.prompt.cursor() != cursor {
            self.close_menu();
        }
        Vec::new()
    }

    /// Opens, narrows or closes the list for what is now typed.
    fn suggest(&mut self) -> Vec<Effect> {
        if self.prompt.mention().is_none() {
            self.files = Files::Unasked;
            self.menu = Menu::commands(&self.prompt.text(), self.footer.children.is_some());
        } else if matches!(self.files, Files::Unasked) {
            self.files = Files::Asked;
            self.menu = None;
            return vec![Effect::Command(Command::Files)];
        } else {
            self.offer_files();
        }
        Vec::new()
    }

    fn offer_files(&mut self) {
        self.menu = if let Files::Known(ref files) = self.files
            && let Some(query) = self.prompt.mention()
        {
            Menu::files(files, query)
        } else {
            None
        };
    }

    fn close_menu(&mut self) {
        self.menu = None;
        self.files = Files::Unasked;
    }

    fn step_menu(&mut self, back: bool) {
        if let Some(ref mut menu) = self.menu {
            menu.step(back);
        }
    }

    /// Puts the chosen row of the list in the prompt.
    fn take(&mut self) {
        let Some(menu) = self.menu.take() else {
            return;
        };
        match menu.word {
            Word::Command => self.prompt.set(&format!("{} ", menu.chosen())),
            Word::File { typed } => self.prompt.replace(typed, menu.chosen()),
        }
        self.files = Files::Unasked;
    }

    /// Takes the chosen row of the list, and does it if it is a command.
    fn choose(&mut self, now: Instant) -> Vec<Effect> {
        if let Some(ref menu) = self.menu
            && matches!(menu.word, Word::Command)
            // A part of the name of the side question is completed, for its question to follow.
            && (menu.chosen() != SIDE || self.prompt.text() == SIDE)
        {
            let name = menu.chosen().to_owned();
            self.prompt.set(&name);
            return self.send(Command::Send, now);
        }
        self.take();
        Vec::new()
    }

    /// Goes to the effort above, and from the most to the least.
    fn next_effort(&mut self) -> Vec<Effect> {
        self.set_effort(match self.footer.effort {
            Effort::Low => Effort::Medium,
            Effort::Medium => Effort::High,
            Effort::High => Effort::Xhigh,
            Effort::Xhigh => Effort::Max,
            Effort::Max => Effort::Low,
        })
    }

    /// Takes `effort` from the next prompt on.
    fn set_effort(&mut self, effort: Effort) -> Vec<Effect> {
        self.footer.effort = effort;
        vec![Effect::Command(Command::Effort(effort))]
    }

    /// Copies what the mouse marks. Without text, the clipboard keeps what it has.
    fn copy_selection(&mut self, now: Instant) -> Vec<Effect> {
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

    /// Takes what the editor gave back.
    pub(crate) fn edited(&mut self, text: Result<String, String>) {
        self.close_menu();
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

    /// Opens or closes the report at `at`, or the turn whose line is there, if the button was
    /// released on it.
    fn click(&mut self, at: Position, row: u16, now: Instant) {
        let shown = self.transcript.view(self.height(), now);
        if shown.get(usize::from(row.saturating_sub(self.area.y))) == Some(&at) {
            self.transcript.toggle(at, self.height(), now);
        }
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "a review takes the wheel alone"
    )]
    fn mouse(&mut self, mouse: MouseEvent, now: Instant) -> Vec<Effect> {
        if let Some(ref mut review) = self.review {
            match mouse.kind {
                MouseEventKind::ScrollUp => review.scroll(-WHEEL),
                MouseEventKind::ScrollDown => review.scroll(WHEEL),
                _ => {}
            }
            return Vec::new();
        }
        if let Some(Picker::Side(ref mut side)) = self.picker {
            // The rest is for the conversation, which can still be marked and copied.
            match mouse.kind {
                MouseEventKind::ScrollUp => {
                    side.scroll(-WHEEL);
                    return Vec::new();
                }
                MouseEventKind::ScrollDown => {
                    side.scroll(WHEEL);
                    return Vec::new();
                }
                _ => {}
            }
        }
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
}

/// The command of the user in `text`, and whether the model is told of it.
fn shell(text: &str) -> Option<(&str, bool)> {
    let rest = text.strip_prefix('!')?;
    let (rest, told) = match rest.strip_prefix('!') {
        Some(rest) => (rest, false),
        None => (rest, true),
    };
    let command = rest.trim();
    (!command.is_empty()).then_some((command, told))
}
