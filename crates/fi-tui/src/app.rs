// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the UI knows, and what keys and news from fi do to it. Nothing here touches a terminal,
//! a clipboard or a process: that is asked for with an [`Effect`].

use std::time::{Duration, Instant, SystemTime};

use crossterm::event::{
    Event as Input, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind,
};
use fi_core::Effort;
use ratatui::{buffer::Buffer, layout::Rect};

use crate::{
    Command, Update,
    block::Body,
    conversation::{Conversation, WHEEL},
    footer::Footer,
    list::Picker,
    log::Log,
    menu::{self, Action, Menu, SIDE, Word},
    prompt::Prompt,
    review::Review,
    side::Side,
    table::Tables,
    text::clean,
    tools::{State, UserRun},
    view,
};

/// The time within which a second `Ctrl+C` quits, and a second `Esc` opens the tree.
const TWICE: Duration = Duration::from_millis(500);

/// What is said of a thing that cannot be done while fi works.
const BUSY: &str = "fi is working: press Esc to stop it first";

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
    /// The conversation of the session.
    pub(crate) session: Conversation,
    pub(crate) prompt: Prompt,
    pub(crate) footer: Footer,
    /// The messages that go out after the calls of the response.
    pub(crate) waiting_now: Vec<String>,
    /// The messages that go out once the work is done.
    pub(crate) waiting_end: Vec<String>,
    /// Since when fi works.
    pub(crate) working: Option<Instant>,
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
    /// The same, of an agent. The list it was taken from stays open below it.
    pub(crate) log: Option<Box<Log>>,
    files: Files,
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
        self.working.is_some() || self.session.shell_runs()
    }

    /// Takes what fi says.
    pub(crate) fn update(&mut self, update: Update, now: Instant, wall: SystemTime) {
        match update {
            Update::Entries(entries) => {
                let prompts = self.session.entries(&entries, now);
                self.prompt.remember(prompts);
            }
            Update::Event(event) => self.session.event(event, now),
            Update::Waiting { now, end } => {
                self.waiting_now = now;
                self.waiting_end = end;
            }
            Update::Working(true) => {
                self.working.get_or_insert(now);
            }
            Update::Working(false) => {
                self.working = None;
                self.session.stopped(now);
            }
            Update::Finished => self.session.finished(now),
            Update::Footer(footer) => self.footer = footer,
            Update::Notice(notice) => self.session.notice(notice),
            Update::Error(error) => self.session.fail(error),
            Update::Restore(text) => {
                self.close_menu();
                self.prompt.prepend(&clean(&text));
            }
            Update::ShellRan { output, failed } => self.session.shell_ran(output, failed, now),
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
                    self.session.selection = None;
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
            Update::Agents(rows) => {
                if let Some(Picker::Agents(ref mut list)) = self.picker {
                    list.fill(rows, false);
                }
            }
            Update::Log {
                agent,
                entries,
                whole,
            } => {
                if let Some(ref mut log) = self.log
                    && log.id == agent.id
                {
                    log.fill(&agent, &entries, whole, now);
                }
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
        self.session.outdated();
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
                } else if let Some(ref mut log) = self.log {
                    let log = &mut log.conversation;
                    log.type_search(|query| query.push_str(&text), now);
                    Vec::new()
                } else if let Some(ref mut picker) = self.picker {
                    picker.paste(&text);
                    Vec::new()
                } else if self.session.search.is_some() {
                    self.session.type_search(|query| query.push_str(&text), now);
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
                KeyCode::Char('c') => match self.log {
                    Some(ref mut log) => log.conversation.copy_selection(now),
                    None => self.session.copy_selection(now),
                },
                _ => Vec::new(),
            };
        }
        if self.review.is_some() {
            self.review_key(key);
            return Vec::new();
        }
        if let Some(ref mut log) = self.log {
            return log.key(key, now).unwrap_or_else(|| {
                self.log = None;
                vec![Effect::Command(Command::Agents)]
            });
        }
        if self.picker.is_some() {
            return self.picker_key(key);
        }
        if let Some(effects) = self.session.key(key, now) {
            return effects;
        }
        let command = |command| vec![Effect::Command(command)];
        match key.code {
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
            KeyCode::Esc if self.session.shell_runs() => return command(Command::StopShell),
            KeyCode::Esc if self.working.is_some() => return command(Command::Stop),
            KeyCode::Esc => {
                self.session.selection = None;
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
                self.session.notice(BUSY);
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
        self.session.transcript.follow();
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
        self.session
            .notice(format!("no effort is called {name}: choose one of {names}"));
        Vec::new()
    }

    /// Asks `question` beside the conversation. Without one, shows the last one again.
    fn ask_side(&mut self, question: String) -> Vec<Effect> {
        if question.is_empty() {
            match self.side.take() {
                Some(side) => self.picker = Some(Picker::Side(side)),
                None => self
                    .session
                    .notice("no side question yet: type one after /btw"),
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
        if let Some(Command::Log(id)) = picked.command {
            self.log = Some(Box::new(Log::new(id)));
            return vec![Effect::Command(Command::Log(id))];
        }
        if let Some(Picker::Side(side)) = self.picker.take() {
            self.side = Some(side);
        }
        // fi may have started to work since it was opened.
        let waits = matches!(
            picked.command,
            Some(Command::Resume(_) | Command::Branch(_))
        );
        if waits && self.working.is_some() {
            self.session.notice(BUSY);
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
        let waits = self.session.shell_runs();
        self.session
            .transcript
            .push(Body::Command(Box::new(UserRun {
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

    /// Takes what the editor gave back.
    pub(crate) fn edited(&mut self, text: Result<String, String>) {
        self.close_menu();
        match text {
            Ok(text) => self.prompt.set(&clean(&text)),
            Err(error) => self.session.fail(error),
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
        if let Some(ref mut log) = self.log {
            return log.conversation.mouse(mouse, now);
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
        self.session.mouse(mouse, now)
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
