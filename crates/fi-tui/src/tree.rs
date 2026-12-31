// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The tree of the entries of a session, to go back to any of them.
//!
//! An entry is a node only under one that came before it, so there is no cycle whatever comes in.
//! Nothing here recurses: a session is a chain of thousands of entries.

use std::{
    cmp,
    collections::{HashMap, HashSet},
    mem,
};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use fi_core::{CallId, Content, Entry, Part};
use ratatui::text::Line;
use unicode_width::UnicodeWidthStr as _;

use crate::{
    Command,
    list::{Key, Panel, Picked},
    text::{self, clean},
    tools::Tool,
};

/// The most characters of an entry that are shown and looked into.
const MOST_LABEL: usize = 500;

/// The most characters of the branches drawn before a row. Deeper ones lose their left side.
const MOST_PREFIX: usize = 90;

/// An entry of a session, as stored.
#[derive(Debug)]
pub struct TreeEntry {
    /// Its number.
    pub id: i64,
    /// The one it follows.
    pub parent: Option<i64>,
    /// The entry.
    pub entry: Entry,
}

/// What an entry is, as far as the tree treats it differently.
#[derive(Debug)]
enum Kind {
    /// A message of the user, with what was typed.
    User(String),
    /// A response with text.
    Answer,
    /// A response without text.
    Silent,
    Results,
    Effort,
    Compaction,
    Report,
}

/// Which entries are shown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Filter {
    /// All but efforts and responses without text.
    #[default]
    Default,
    /// The same, without the results of calls.
    NoResults,
    /// Those of the user.
    Users,
    All,
}

impl Filter {
    fn shows(self, kind: &Kind) -> bool {
        match *kind {
            Kind::User(_) => true,
            Kind::Answer | Kind::Compaction | Kind::Report => self != Self::Users,
            Kind::Results => matches!(self, Self::Default | Self::All),
            Kind::Silent | Kind::Effort => self == Self::All,
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Default => Self::NoResults,
            Self::NoResults => Self::Users,
            Self::Users => Self::All,
            Self::All => Self::Default,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Default => "Session tree",
            Self::NoResults => "Session tree (without results)",
            Self::Users => "Session tree (your messages)",
            Self::All => "Session tree (all)",
        }
    }
}

#[derive(Debug)]
struct Node {
    id: i64,
    /// The number of the one it follows.
    follows: Option<i64>,
    /// The node of that one.
    parent: Option<usize>,
    kind: Kind,
    label: String,
    /// The label, as words are looked for in it.
    words: String,
    /// It leads to where the session stands, or is it.
    current: bool,
}

/// What the rows are made from, for one node.
#[derive(Debug)]
struct Placed {
    shown: bool,
    /// Its nearest ancestor that is shown.
    above: Option<usize>,
    /// It is in a folded branch.
    hidden: bool,
    /// How many shown ones have it as their nearest.
    below: usize,
    /// Those of them that are not hidden.
    children: Vec<usize>,
}

/// A row of the tree.
#[derive(Debug)]
struct Row {
    node: usize,
    /// Its nearest ancestor that is shown.
    parent: Option<usize>,
    /// The branches drawn before it.
    prefix: String,
    /// It starts a branch that can be folded.
    foldable: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Tree {
    /// The entries came.
    filled: bool,
    /// In the order they were stored.
    nodes: Vec<Node>,
    /// The entry the session stands at.
    head: Option<usize>,
    filter: Filter,
    query: String,
    folded: HashSet<usize>,
    rows: Vec<Row>,
    /// The node the user last moved to, which is chosen again when it shows again.
    wanted: Option<usize>,
    /// The chosen row.
    selected: usize,
    /// The rows last drawn.
    page: usize,
}

impl Tree {
    /// Takes the entries of the session, in the order they were stored, and the number of the one
    /// it stands at.
    pub(crate) fn fill(&mut self, entries: Vec<TreeEntry>, head: Option<i64>) {
        let mut index: HashMap<i64, usize> = HashMap::new();
        let mut calls: HashMap<CallId, String> = HashMap::new();
        self.nodes = Vec::with_capacity(entries.len());
        for (at, TreeEntry { id, parent, entry }) in entries.into_iter().enumerate() {
            let (kind, label) = described(entry, &mut calls);
            self.nodes.push(Node {
                id,
                follows: parent,
                // Only an earlier one.
                parent: parent.and_then(|parent| index.get(&parent).copied()),
                kind,
                words: label.to_lowercase(),
                label,
                current: false,
            });
            index.insert(id, at);
        }
        self.head = head.and_then(|head| index.get(&head).copied());
        let mut at = self.head;
        while let Some(node) = at.and_then(|at| self.nodes.get_mut(at)) {
            node.current = true;
            at = node.parent;
        }
        self.filled = true;
        self.folded.clear();
        self.wanted = self.head;
        self.arrange();
    }

    /// Makes the rows anew, and chooses the wanted node, or its nearest ancestor that has one.
    fn arrange(&mut self) {
        let query = self.query.to_lowercase();
        // Parents come first, so one pass is enough for all that goes down the tree.
        let mut placed: Vec<Placed> = Vec::with_capacity(self.nodes.len());
        let mut roots = Vec::new();
        for (index, node) in self.nodes.iter().enumerate() {
            let shown = self.filter.shows(&node.kind)
                && query
                    .split_whitespace()
                    .all(|word| node.words.contains(word));
            let above = node.parent.and_then(|parent| {
                let found = placed.get(parent)?;
                if found.shown {
                    Some(parent)
                } else {
                    found.above
                }
            });
            let hidden = above.is_some_and(|above| {
                self.folded.contains(&above) || placed.get(above).is_some_and(|above| above.hidden)
            });
            if shown {
                let siblings = match above.and_then(|above| placed.get_mut(above)) {
                    Some(above) => {
                        above.below += 1;
                        &mut above.children
                    }
                    None => &mut roots,
                };
                if !hidden {
                    siblings.push(index);
                }
            }
            placed.push(Placed {
                shown,
                above,
                hidden,
                below: 0,
                children: Vec::new(),
            });
        }
        // The branch of where the session stands first, the others as they were made.
        let order = |a: &usize, b: &usize| -> cmp::Ordering {
            let current = |index: &usize| self.nodes.get(*index).is_some_and(|node| node.current);
            current(b).cmp(&current(a)).then(a.cmp(b))
        };
        roots.sort_unstable_by(order);
        self.rows.clear();
        // The node, what is before its row, and before those of the chain it starts.
        let mut next: Vec<(usize, String, String)> = roots
            .into_iter()
            .rev()
            .map(|root| (root, String::new(), String::new()))
            .collect();
        while let Some((node, prefix, rest)) = next.pop() {
            let Some(found) = placed.get_mut(node) else {
                continue;
            };
            let (parent, below) = (found.above, found.below);
            let mut branches = mem::take(&mut found.children);
            let forked = parent
                .and_then(|parent| placed.get(parent))
                .is_none_or(|parent| parent.below > 1);
            self.rows.push(Row {
                node,
                parent,
                prefix,
                foldable: below > 0 && forked,
            });
            branches.sort_unstable_by(order);
            if let [only] = *branches {
                next.push((only, rest.clone(), rest));
                continue;
            }
            let last = branches.len().saturating_sub(1);
            for (at, child) in branches.into_iter().enumerate().rev() {
                let (sign, goes_on) = if at == last {
                    ("└─ ", "   ")
                } else {
                    ("├─ ", "│  ")
                };
                next.push((child, deeper(&rest, sign), deeper(&rest, goes_on)));
            }
        }
        self.select();
    }

    /// Chooses the row of the wanted node, or of its nearest ancestor that has one.
    fn select(&mut self) {
        let listed = self.rows.iter().enumerate();
        let rows: HashMap<usize, usize> = listed.map(|(row, shown)| (shown.node, row)).collect();
        let mut at = self.wanted;
        self.selected = 0;
        while let Some(node) = at {
            if let Some(&row) = rows.get(&node) {
                self.selected = row;
                return;
            }
            at = self.nodes.get(node).and_then(|node| node.parent);
        }
    }

    /// Changes what is typed, which unfolds everything.
    pub(crate) fn typed(&mut self, change: impl FnOnce(&mut String)) {
        change(&mut self.query);
        self.folded.clear();
        self.arrange();
    }

    fn show(&mut self, filter: Filter) {
        self.filter = filter;
        self.folded.clear();
        self.arrange();
    }

    fn move_to(&mut self, row: usize) {
        if let Some(shown) = self.rows.get(row) {
            self.selected = row;
            self.wanted = Some(shown.node);
        }
    }

    /// Folds the branch the chosen row is in.
    fn fold(&mut self) {
        let mut at = self.rows.get(self.selected).map(|row| row.node);
        // A parent comes before its children, so one pass back meets all that lead there.
        for row in self.rows.iter().take(self.selected + 1).rev() {
            if at != Some(row.node) {
                continue;
            }
            if row.foldable && !self.folded.contains(&row.node) {
                self.wanted = Some(row.node);
                self.folded.insert(row.node);
                self.arrange();
                return;
            }
            at = row.parent;
        }
    }

    fn unfold(&mut self) {
        if let Some(node) = self.rows.get(self.selected).map(|row| row.node)
            && self.folded.remove(&node)
        {
            self.wanted = Some(node);
            self.arrange();
        }
    }

    /// Goes to the chosen entry: to before a message of the user, which is put back in the prompt.
    fn take(&self) -> Option<Picked> {
        let at = self.rows.get(self.selected)?.node;
        let node = self.nodes.get(at)?;
        // The session stands there.
        if self.head == Some(at) {
            return Some(Picked::default());
        }
        let (to, prompt) = match node.kind {
            Kind::User(ref text) => (node.follows, Some(text.clone())),
            Kind::Answer
            | Kind::Silent
            | Kind::Results
            | Kind::Effort
            | Kind::Compaction
            | Kind::Report => (Some(node.id), None),
        };
        Some(Picked {
            command: Some(Command::Branch(to)),
            prompt,
        })
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "every other key is one of those of all pickers"
    )]
    pub(crate) fn key(&mut self, key: KeyEvent) -> Option<Picked> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Left if control || alt => self.fold(),
            KeyCode::Right if control || alt => self.unfold(),
            KeyCode::Char('d') if control => self.show(Filter::Default),
            KeyCode::Char('t') if control => self.show(Filter::NoResults),
            KeyCode::Char('u') if control => self.show(Filter::Users),
            KeyCode::Char('a') if control => self.show(Filter::All),
            KeyCode::Char('o') if control => self.show(self.filter.next()),
            _ => {
                let last = self.rows.len().saturating_sub(1);
                match Key::of(key)? {
                    Key::Step(true) => {
                        self.move_to(self.selected.checked_sub(1).unwrap_or(last));
                    }
                    Key::Step(false) if self.selected < last => self.move_to(self.selected + 1),
                    Key::Step(false) => self.move_to(0),
                    Key::Page(true) => self.move_to(self.selected.saturating_sub(self.page)),
                    Key::Page(false) => self.move_to((self.selected + self.page).min(last)),
                    Key::Take => return self.take(),
                    Key::Erase => self.typed(|query| {
                        query.pop();
                    }),
                    Key::Type(c) => self.typed(|query| query.push(c)),
                }
            }
        }
        None
    }

    /// Its lines, with at most `most` rows.
    pub(crate) fn lines(&mut self, width: usize, most: usize) -> Vec<Line<'static>> {
        self.page = most;
        let panel = Panel {
            note: None,
            title: self.filter.title(),
            query: &self.query,
            count: self.rows.len(),
            selected: self.selected,
            empty: if self.filled { "no match" } else { "loading" },
            keys: "↑↓ move  enter go  ctrl+←→ fold  ctrl+d/t/u/a/o filter  esc close",
        };
        panel.lines(width, most, |index| {
            let Some(row) = self.rows.get(index) else {
                return String::new();
            };
            let Some(node) = self.nodes.get(row.node) else {
                return String::new();
            };
            // Half of the width is left to the entry.
            let starts = row.prefix.char_indices();
            let prefix = starts
                .filter_map(|(at, _)| row.prefix.get(at..))
                .find(|prefix| prefix.width() <= width / 2)
                .unwrap_or_default();
            let current = if node.current { "• " } else { "" };
            let folded = if self.folded.contains(&row.node) {
                "⊞ "
            } else {
                ""
            };
            format!("{prefix}{folded}{current}{}", node.label)
        })
    }
}

/// `prefix` and one more level, without the left side of what is too deep.
fn deeper(prefix: &str, level: &str) -> String {
    let long = prefix.chars().count() + level.chars().count();
    prefix
        .chars()
        .chain(level.chars())
        .skip(long.saturating_sub(MOST_PREFIX))
        .collect()
}

/// The start of `text`, cleaned, on one line.
fn short(text: &str) -> String {
    let start: String = text.chars().take(MOST_LABEL).collect();
    text::line(&start)
}

/// What `entry` is, and what its row says. `calls` holds what the calls seen so far asked.
fn described(entry: Entry, calls: &mut HashMap<CallId, String>) -> (Kind, String) {
    match entry {
        Entry::User(content) => {
            // What fi added to the message follows its text.
            let (text, shown) = match content.into_iter().next() {
                Some(Content::Text(text)) => (clean(&text), short(&text)),
                Some(Content::Media { mime, .. }) => (String::new(), format!("[{}]", short(&mime))),
                None => (String::new(), String::new()),
            };
            (Kind::User(text), format!("user: {shown}"))
        }
        Entry::Assistant { parts, .. } => {
            let mut said = None;
            for part in parts {
                match part {
                    Part::Text(text) => {
                        if said.is_none() && !text.trim().is_empty() {
                            said = Some(short(text.trim_start()));
                        }
                    }
                    Part::Call(call) => {
                        let asked = Tool::parse(&call.name, call.input.get()).summary();
                        calls.insert(call.id, short(&asked));
                    }
                }
            }
            match said {
                Some(said) => (Kind::Answer, format!("assistant: {said}")),
                None => (Kind::Silent, "assistant: (no text)".to_owned()),
            }
        }
        Entry::Results(results) => {
            let first = results.first().and_then(|result| calls.get(&result.call));
            let mut label = first.map_or_else(|| "result".to_owned(), String::clone);
            if results.len() > 1 {
                label = format!("{label} +{}", results.len() - 1);
            }
            (Kind::Results, label)
        }
        Entry::Effort(effort) => (Kind::Effort, format!("effort: {}", effort.name())),
        Entry::Compaction(_) => (Kind::Compaction, "compaction".to_owned()),
        Entry::Report(report) => (Kind::Report, short(&report.heading())),
    }
}
