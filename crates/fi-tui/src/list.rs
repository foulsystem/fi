// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What takes the place of the prompt while it is open: the tree of the session, a side question, the
//! tables, and the list of sessions, of models, of efforts, of agents and of what fills the context,
//! which are one [`List`].

use std::time::{Duration, SystemTime};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use fi_core::{Cost, Effort, Ended};
use nucleo_matcher::{
    Config, Matcher,
    pattern::{AtomKind, CaseMatching, Normalization, Pattern},
};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use unicode_width::UnicodeWidthStr as _;

use crate::{
    Command,
    footer::short,
    side::Side,
    table::Tables,
    text::{self, truncate},
    theme,
    tree::Tree,
    turn,
};

/// The lines around the rows: the two borders, the title, what is typed and the keys.
const AROUND: u16 = 5;

/// The least columns the first cell of a row is cut to, to leave room for the others.
const LEAST: usize = 12;

/// A session, as the list of them shows it.
#[derive(Debug, Clone)]
pub struct SessionRow {
    /// Its number.
    pub id: i64,
    /// What was first asked in it.
    pub title: String,
    /// The name of its project.
    pub project: String,
    /// When it was last used.
    pub used: SystemTime,
    /// It is of the project of the current session.
    pub here: bool,
    /// It is the current one.
    pub current: bool,
}

/// A model, as the list of them shows it.
#[derive(Debug, Clone)]
pub struct ModelRow {
    /// The name it is asked by.
    pub id: String,
    /// The name people read.
    pub name: String,
    /// The largest prompt it takes.
    pub context: String,
    /// The price of the prompt.
    pub input: String,
    /// The price of the response.
    pub output: String,
    /// It answers the next prompt.
    pub current: bool,
}

/// A session that a call of another one started, as the list of them shows it.
#[derive(Debug, Clone)]
pub struct AgentRow {
    /// Its number.
    pub id: i64,
    /// How many calls lead to it from the session of the UI, from one on.
    pub depth: usize,
    /// What it was asked.
    pub task: String,
    /// How long it has worked.
    pub took: Duration,
    /// How it ended. `None` while it works.
    pub ended: Option<Ended>,
    /// What it cost, with all that work for it.
    pub cost: Cost,
}

impl AgentRow {
    /// The line above its log.
    pub(crate) fn title(&self) -> String {
        let how = match self.ended {
            Some(ref ended) => ended.to_string(),
            None => "working".to_owned(),
        };
        let time = turn::time(self.took);
        let cost = self.cost.shown();
        let cost = cost.map_or_else(String::new, |cost| format!(", {cost}"));
        let task = &self.task;
        text::line(&format!("agent {}, {how}, {time}{cost}: {task}", self.id))
    }
}

/// What one thing takes of the context, as the list of them shows it.
#[derive(Debug, Clone)]
pub struct ContextRow {
    /// What it is.
    pub name: String,
    /// Its tokens. Those of all rows are what the context has.
    pub tokens: u64,
    /// How many entries it is made of: none for what is not stored as entries.
    pub entries: usize,
}

/// A row of the context and what all rows take.
#[derive(Debug)]
pub(crate) struct Held {
    row: ContextRow,
    total: u64,
}

/// An effort, and whether it is that of the next prompt.
#[derive(Debug)]
pub(crate) struct EffortRow {
    effort: Effort,
    current: bool,
}

/// Something that is open in place of the prompt.
#[derive(Debug)]
pub(crate) enum Picker {
    Sessions(List<SessionRow>),
    Models(List<ModelRow>),
    Efforts(List<EffortRow>),
    Context(List<Held>),
    Agents(List<AgentRow>),
    Tree(Box<Tree>),
    Side(Box<Side>),
    Tables(Box<Tables>),
}

/// How a picker ends.
#[derive(Debug, Default)]
pub(crate) struct Picked {
    /// What is asked of fi.
    pub(crate) command: Option<Command>,
    /// What is put in the prompt.
    pub(crate) prompt: Option<String>,
}

/// A key that means the same to every picker.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Key {
    /// To the row above if `true`, below otherwise.
    Step(bool),
    /// The same, by the rows that are shown.
    Page(bool),
    Take,
    Erase,
    Type(char),
}

impl Key {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "every other key means nothing to a picker"
    )]
    pub(crate) fn of(key: KeyEvent) -> Option<Self> {
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL.union(KeyModifiers::ALT));
        match key.code {
            KeyCode::Up => Some(Self::Step(true)),
            KeyCode::Down => Some(Self::Step(false)),
            KeyCode::PageUp => Some(Self::Page(true)),
            KeyCode::PageDown => Some(Self::Page(false)),
            KeyCode::Enter => Some(Self::Take),
            KeyCode::Backspace => Some(Self::Erase),
            KeyCode::Char(c) if plain => Some(Self::Type(c)),
            _ => None,
        }
    }
}

impl Picker {
    /// What shows the answer to `command`, if it asks for something to pick from.
    pub(crate) fn of(command: &Command) -> Option<Self> {
        match *command {
            Command::Sessions => Some(Self::Sessions(List::default())),
            Command::Models => Some(Self::Models(List::default())),
            Command::Context => Some(Self::Context(List::default())),
            Command::Agents => Some(Self::Agents(List::default())),
            Command::Tree => Some(Self::Tree(Box::default())),
            // Those open with what they are of.
            Command::Side { .. }
            | Command::Tables
            | Command::StopSide
            | Command::StopChildren
            | Command::Log(_)
            | Command::LeaveAgents
            | Command::Send(_)
            | Command::SendAtEnd(_)
            | Command::TakeBack
            | Command::Stop
            | Command::Effort(_)
            | Command::Fast
            | Command::Compact
            | Command::New
            | Command::Resume(_)
            | Command::Model(_)
            | Command::Branch(_)
            | Command::Shell { .. }
            | Command::StopShell
            | Command::Files
            | Command::Review
            | Command::Quit => None,
        }
    }

    /// The efforts, of which `current` is that of the next prompt.
    pub(crate) fn efforts(current: Effort) -> Self {
        let mut list = List::default();
        let rows = Effort::ALL.map(|effort| EffortRow {
            effort,
            current: effort == current,
        });
        list.fill(rows.into(), false);
        Self::Efforts(list)
    }

    /// Takes a key. `Some` once it is done with.
    pub(crate) fn key(&mut self, key: KeyEvent) -> Option<Picked> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if key.code == KeyCode::Esc
            && let Self::Tables(ref mut tables) = *self
            && tables.back()
        {
            return None;
        }
        if key.code == KeyCode::Esc || (key.code == KeyCode::Char('c') && control) {
            if let Self::Side(ref mut side) = *self {
                return Some(side.close());
            }
            if matches!(*self, Self::Agents(_)) {
                return Some(Picked {
                    command: Some(Command::LeaveAgents),
                    prompt: None,
                });
            }
            return Some(Picked::default());
        }
        match *self {
            Self::Sessions(ref mut list) => list.key(key),
            Self::Models(ref mut list) => list.key(key),
            Self::Efforts(ref mut list) => list.key(key),
            Self::Context(ref mut list) => list.key(key),
            Self::Agents(ref mut list) => list.key(key),
            Self::Tree(ref mut tree) => tree.key(key),
            Self::Side(ref mut side) => {
                side.key(key);
                None
            }
            Self::Tables(ref mut tables) => {
                tables.key(key);
                None
            }
        }
    }

    /// Adds pasted text to what is typed.
    pub(crate) fn paste(&mut self, text: &str) {
        let text = text.replace('\n', " ");
        match *self {
            Self::Sessions(ref mut list) => list.typed(|query| query.push_str(&text)),
            Self::Models(ref mut list) => list.typed(|query| query.push_str(&text)),
            Self::Efforts(ref mut list) => list.typed(|query| query.push_str(&text)),
            Self::Context(ref mut list) => list.typed(|query| query.push_str(&text)),
            Self::Agents(ref mut list) => list.typed(|query| query.push_str(&text)),
            Self::Tree(ref mut tree) => tree.typed(|query| query.push_str(&text)),
            // Nothing is typed there.
            Self::Side(_) | Self::Tables(_) => {}
        }
    }

    /// Its lines in a window of `height` rows, its borders not included.
    pub(crate) fn lines(
        &mut self,
        width: usize,
        height: u16,
        wall: SystemTime,
    ) -> Vec<Line<'static>> {
        // A list takes half of the window, the others two thirds.
        let most = |of: u16| usize::from(of.saturating_sub(AROUND).max(1));
        let two_thirds = height.saturating_sub(height.div_ceil(3));
        match *self {
            Self::Sessions(ref mut list) => list.lines(width, most(height / 2), wall),
            Self::Models(ref mut list) => list.lines(width, most(height / 2), wall),
            Self::Efforts(ref mut list) => list.lines(width, most(height / 2), wall),
            Self::Agents(ref mut list) => list.lines(width, most(height / 2), wall),
            // It has a line under its title.
            Self::Context(ref mut list) => {
                list.lines(width, most((height / 2).saturating_sub(1)), wall)
            }
            Self::Tree(ref mut tree) => tree.lines(width, most(two_thirds)),
            // Around its rows: the two borders, the title and the keys.
            Self::Side(ref mut side) => {
                let rows = usize::from(two_thirds.saturating_sub(AROUND - 1).max(1));
                side.lines(width, rows)
            }
            Self::Tables(ref mut tables) => tables.lines(width, most(two_thirds)),
        }
    }
}

/// The lines every picker is made of.
pub(crate) struct Panel<'a> {
    pub(crate) title: &'a str,
    /// What is said below the title.
    pub(crate) note: Option<&'a str>,
    pub(crate) query: &'a str,
    /// How many rows there are.
    pub(crate) count: usize,
    /// The chosen one.
    pub(crate) selected: usize,
    /// What is said instead of the rows when there is none.
    pub(crate) empty: &'a str,
    pub(crate) keys: &'a str,
}

impl Panel<'_> {
    /// Its lines, with at most `most` rows, the chosen one in the middle of them when it can be.
    /// `row` gives the text of one, which is put behind the sign of the chosen one.
    pub(crate) fn lines(
        &self,
        width: usize,
        most: usize,
        row: impl Fn(usize) -> String,
    ) -> Vec<Line<'static>> {
        let line = |text: &str, style: Style| Line::styled(truncate(text, width), style);
        let muted = Style::new().fg(theme::MUTED);
        let title = Style::new().fg(theme::TEXT).add_modifier(Modifier::BOLD);
        let query = truncate(&format!("> {}", self.query), width.saturating_sub(1));
        let cursor = Span::styled(" ", Style::new().add_modifier(Modifier::REVERSED));
        let mut lines = vec![line(self.title, title)];
        lines.extend(self.note.map(|note| line(note, muted)));
        lines.push(Line::from(vec![Span::raw(query), cursor]));
        if self.count == 0 {
            lines.push(line(&format!("  {}", self.empty), muted));
        }
        let first = self
            .selected
            .saturating_sub(most / 2)
            .min(self.count.saturating_sub(most));
        lines.extend((first..self.count).take(most).map(|index| {
            let (sign, color) = if index == self.selected {
                ("→ ", theme::ACCENT)
            } else {
                ("  ", theme::MUTED)
            };
            line(&format!("{sign}{}", row(index)), Style::new().fg(color))
        }));
        lines.push(line(self.keys, muted));
        lines
    }
}

/// What a [`List`] is of.
pub(crate) trait Item {
    const KEYS: &'static str;

    /// What is said when there is none at all.
    const NONE: &'static str = "no match";

    /// The title of the list, which shows `all` of them or not.
    fn title(all: bool) -> &'static str;

    /// Whether `self` and `other` are the same one: by default, when the filter sees no difference.
    fn same(&self, other: &Self) -> bool {
        self.words() == other.words()
    }

    fn current(&self) -> bool;

    /// What the filter looks into.
    fn words(&self) -> String;

    /// Whether it is among those shown without `all`.
    fn listed(&self) -> bool;

    /// The columns of its row.
    fn cells(&self, all: bool, wall: SystemTime) -> Vec<String>;

    /// What taking it asks of fi, if anything.
    fn take(&self) -> Option<Command>;
}

impl Item for SessionRow {
    const KEYS: &'static str = "↑↓ move  tab this project/all  enter resume  esc close";

    fn title(all: bool) -> &'static str {
        if all {
            "Resume a session (all projects)"
        } else {
            "Resume a session (this project)"
        }
    }

    fn same(&self, other: &Self) -> bool {
        self.id == other.id
    }

    fn current(&self) -> bool {
        self.current
    }

    fn words(&self) -> String {
        text::line(&format!("{} {}", self.title, self.project))
    }

    fn listed(&self) -> bool {
        self.here
    }

    fn cells(&self, all: bool, wall: SystemTime) -> Vec<String> {
        let ago = wall.duration_since(self.used).unwrap_or_default();
        let mut cells = vec![text::line(&self.title), age(ago)];
        if all {
            cells.push(text::line(&self.project));
        }
        cells
    }

    fn take(&self) -> Option<Command> {
        Some(Command::Resume(self.id))
    }
}

impl Item for ModelRow {
    const KEYS: &'static str = "↑↓ move  enter take  esc close";

    fn title(_: bool) -> &'static str {
        "Select a model"
    }

    fn current(&self) -> bool {
        self.current
    }

    fn words(&self) -> String {
        text::line(&format!("{} {}", self.name, self.id))
    }

    fn listed(&self) -> bool {
        true
    }

    fn cells(&self, _: bool, _: SystemTime) -> Vec<String> {
        vec![
            text::line(&self.name),
            text::line(&self.id),
            self.context.clone(),
            format!("{} in", self.input),
            format!("{} out", self.output),
        ]
    }

    fn take(&self) -> Option<Command> {
        Some(Command::Model(self.id.clone()))
    }
}

impl Item for AgentRow {
    const KEYS: &'static str = "↑↓ move  enter log  esc close";
    const NONE: &'static str = "no agent yet";

    fn title(_: bool) -> &'static str {
        "Agents"
    }

    fn same(&self, other: &Self) -> bool {
        self.id == other.id
    }

    fn current(&self) -> bool {
        false
    }

    fn words(&self) -> String {
        text::line(&self.task)
    }

    fn listed(&self) -> bool {
        true
    }

    fn cells(&self, _: bool, _: SystemTime) -> Vec<String> {
        // Why one failed is above its log.
        let how = match self.ended {
            Some(Ended::Failed(_)) => "failed".to_owned(),
            Some(ref ended) => ended.to_string(),
            None => "working".to_owned(),
        };
        let indent = "  ".repeat(self.depth.saturating_sub(1));
        vec![
            format!("{indent}{} {}", self.id, self.words()),
            how,
            turn::time(self.took),
            self.cost.shown().unwrap_or_default(),
        ]
    }

    fn take(&self) -> Option<Command> {
        Some(Command::Log(self.id))
    }
}

impl Item for EffortRow {
    const KEYS: &'static str = ModelRow::KEYS;

    fn title(_: bool) -> &'static str {
        "Select the effort"
    }

    fn current(&self) -> bool {
        self.current
    }

    fn words(&self) -> String {
        self.effort.name().to_owned()
    }

    fn listed(&self) -> bool {
        true
    }

    fn cells(&self, _: bool, _: SystemTime) -> Vec<String> {
        vec![self.words()]
    }

    fn take(&self) -> Option<Command> {
        Some(Command::Effort(self.effort))
    }
}

impl Item for Held {
    const KEYS: &'static str = "↑↓ move  enter/esc close";

    fn title(_: bool) -> &'static str {
        "Context"
    }

    fn current(&self) -> bool {
        false
    }

    fn words(&self) -> String {
        text::line(&self.row.name)
    }

    fn listed(&self) -> bool {
        true
    }

    fn cells(&self, _: bool, _: SystemTime) -> Vec<String> {
        let ContextRow {
            ref name,
            tokens,
            entries,
        } = self.row;
        let share = match percent(tokens, self.total) {
            0 if tokens > 0 => "<1%".to_owned(),
            share => format!("{share}%"),
        };
        let entries = match entries {
            0 => String::new(),
            1 => "1 entry".to_owned(),
            count => format!("{count} entries"),
        };
        vec![text::line(name), short(tokens), share, entries]
    }

    fn take(&self) -> Option<Command> {
        None
    }
}

/// `part` of `whole` in hundredths, rounded.
fn percent(part: u64, whole: u64) -> u64 {
    part.saturating_mul(100)
        .saturating_add(whole / 2)
        .checked_div(whole)
        .unwrap_or(0)
}

/// The title of a list and what is said below it, in place of those of its items.
#[derive(Debug)]
struct Heading {
    title: String,
    note: Option<String>,
}

impl List<Held> {
    /// Takes what fills a context that is compacted above `limit`, and what a compaction would
    /// leave of it.
    pub(crate) fn hold(&mut self, rows: Vec<ContextRow>, compaction: Option<u64>, limit: u64) {
        let total = rows.iter().map(|row| row.tokens).sum::<u64>();
        let share = total.saturating_mul(100).checked_div(limit).unwrap_or(0);
        self.heading = Some(Heading {
            title: format!(
                "Context: {} of {} (auto), {share}%",
                short(total),
                short(limit)
            ),
            note: compaction.map(|tokens| format!("a compaction now: about {}", short(tokens))),
        });
        let rows = rows.into_iter().map(|row| Held { row, total });
        self.fill(rows.collect(), false);
    }
}

/// How long `ago` is, in its largest unit: `5m`, `3h`, `12d`.
fn age(ago: Duration) -> String {
    let minutes = ago.as_secs() / 60;
    match (minutes / 60, minutes / (60 * 24)) {
        (0, _) => format!("{minutes}m"),
        (hours, 0) => format!("{hours}h"),
        (_, days) => format!("{days}d"),
    }
}

/// Rows of which one is taken, filtered by what is typed.
#[derive(Debug)]
pub(crate) struct List<T> {
    heading: Option<Heading>,
    rows: Vec<T>,
    /// More rows are to come.
    loading: bool,
    /// Also shows the rows that are not [`Item::listed`].
    all: bool,
    query: String,
    /// The rows that are shown, the best match first.
    shown: Vec<usize>,
    /// The chosen one, among those shown.
    selected: usize,
    /// The rows last drawn.
    page: usize,
}

impl<T> Default for List<T> {
    fn default() -> Self {
        Self {
            heading: None,
            rows: Vec::new(),
            loading: true,
            all: false,
            query: String::new(),
            shown: Vec::new(),
            selected: 0,
            page: 1,
        }
    }
}

/// A row and what the filter looks into.
struct Words(usize, String);

impl AsRef<str> for Words {
    fn as_ref(&self) -> &str {
        &self.1
    }
}

impl<T: Item> List<T> {
    /// Takes the rows, in place of those it had. The chosen one stays chosen, or the current one
    /// is.
    pub(crate) fn fill(&mut self, rows: Vec<T>, loading: bool) {
        let chosen = self.shown.get(self.selected).copied();
        let before = std::mem::replace(&mut self.rows, rows);
        self.loading = loading;
        self.filter();
        let chosen = chosen.and_then(|index| before.get(index));
        let find = |wanted: &dyn Fn(&T) -> bool| {
            let mut shown = self.shown.iter();
            shown.position(|&index| self.rows.get(index).is_some_and(wanted))
        };
        self.selected = chosen
            .and_then(|chosen| find(&|row| row.same(chosen)))
            .or_else(|| find(&T::current))
            .unwrap_or(0);
    }

    /// Shows the rows that match what is typed.
    fn filter(&mut self) {
        let all = self.all;
        let listed = self.rows.iter().enumerate();
        let words = listed
            .filter(|&(_, row)| all || row.listed())
            .map(|(index, row)| Words(index, row.words()));
        let pattern = Pattern::new(
            &self.query,
            CaseMatching::Smart,
            Normalization::Smart,
            AtomKind::Fuzzy,
        );
        let mut matcher = Matcher::new(Config::DEFAULT);
        self.shown = pattern
            .match_list(words, &mut matcher)
            .into_iter()
            .map(|(Words(index, _), _)| index)
            .collect();
        self.selected = 0;
    }

    /// Changes what is typed.
    fn typed(&mut self, change: impl FnOnce(&mut String)) {
        change(&mut self.query);
        self.filter();
    }

    fn key(&mut self, key: KeyEvent) -> Option<Picked> {
        if key.code == KeyCode::Tab {
            self.all = !self.all;
            self.filter();
            return None;
        }
        let last = self.shown.len().saturating_sub(1);
        match Key::of(key)? {
            Key::Step(true) => self.selected = self.selected.checked_sub(1).unwrap_or(last),
            Key::Step(false) if self.selected < last => self.selected += 1,
            Key::Step(false) => self.selected = 0,
            Key::Page(true) => self.selected = self.selected.saturating_sub(self.page),
            Key::Page(false) => self.selected = (self.selected + self.page).min(last),
            Key::Take => {
                let row = self.rows.get(*self.shown.get(self.selected)?)?;
                // The current one only closes the list.
                return Some(Picked {
                    command: (!row.current()).then(|| row.take()).flatten(),
                    prompt: None,
                });
            }
            Key::Erase => self.typed(|query| {
                query.pop();
            }),
            Key::Type(c) => self.typed(|query| query.push(c)),
        }
        None
    }

    /// Its lines, with at most `most` rows, their columns aligned.
    fn lines(&mut self, width: usize, most: usize, wall: SystemTime) -> Vec<Line<'static>> {
        self.page = most;
        let rows: Vec<(bool, Vec<String>)> = self
            .shown
            .iter()
            .filter_map(|&index| self.rows.get(index))
            .map(|row| (row.current(), row.cells(self.all, wall)))
            .collect();
        let mut widths: Vec<usize> = Vec::new();
        for cells in rows.iter().map(|row| &row.1) {
            widths.resize(widths.len().max(cells.len()), 0);
            for (widest, cell) in widths.iter_mut().zip(cells) {
                *widest = (*widest).max(cell.width());
            }
        }
        // The first one gives up its room to the others. Before it: the two signs.
        let others: usize = widths.iter().skip(1).map(|width| width + 2).sum();
        if let Some(first) = widths.first_mut() {
            *first = (*first).min(width.saturating_sub(4 + others).max(LEAST));
        }
        let heading = self.heading.as_ref();
        let panel = Panel {
            title: heading.map_or_else(|| T::title(self.all), |heading| &heading.title),
            note: heading.and_then(|heading| heading.note.as_deref()),
            query: &self.query,
            count: rows.len(),
            selected: self.selected,
            empty: match (self.rows.is_empty(), self.loading) {
                (true, true) => "loading",
                (true, false) => T::NONE,
                (false, _) => "no match",
            },
            keys: T::KEYS,
        };
        panel.lines(width, most, |index| {
            let Some(&(current, ref cells)) = rows.get(index) else {
                return String::new();
            };
            let mut row = String::from(if current { "✓ " } else { "  " });
            for (column, (cell, &wide)) in cells.iter().zip(&widths).enumerate() {
                if column > 0 {
                    row.push_str("  ");
                }
                let cell = truncate(cell, wide);
                row.push_str(&cell);
                row.push_str(&" ".repeat(wide.saturating_sub(cell.width())));
            }
            row.trim_end().to_owned()
        })
    }
}
