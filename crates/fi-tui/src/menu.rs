// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The list above the prompt: the commands for a `/`, the files for an `@`.

use nucleo_matcher::{
    Config, Matcher,
    pattern::{AtomKind, CaseMatching, Normalization, Pattern},
};
use ratatui::{
    style::Style,
    text::{Line, Span},
};

use crate::{Command, text::truncate, theme};

/// The most rows the list has.
const MOST: usize = 10;

/// A command that is typed in the prompt.
pub(crate) struct Named {
    pub(crate) name: &'static str,
    does: &'static str,
    pub(crate) action: Action,
    /// It cannot be done while fi works.
    pub(crate) waits: bool,
}

impl Named {
    /// Whether there is such a command in a fi that can run `children`, or not.
    fn is_offered(&self, children: bool) -> bool {
        let of_children = matches!(
            self.action,
            Action::Ask(Command::Agents | Command::StopChildren)
        );
        children || !of_children
    }
}

/// What a command does.
pub(crate) enum Action {
    /// Asks this of fi. The command has no argument, unlike the others.
    Ask(Command),
    /// Asks a side question.
    Side,
    /// Changes the effort.
    Effort,
}

/// The command that is followed by a side question.
pub(crate) const SIDE: &str = "/btw";

/// The commands, in the order the list shows them.
pub(crate) const COMMANDS: [Named; 14] = [
    Named {
        name: "/new",
        does: "start a new session",
        action: Action::Ask(Command::New),
        waits: true,
    },
    Named {
        name: "/resume",
        does: "carry on with another session",
        action: Action::Ask(Command::Sessions),
        waits: true,
    },
    Named {
        name: "/tree",
        does: "go back to a point of the session",
        action: Action::Ask(Command::Tree),
        waits: true,
    },
    Named {
        name: "/review",
        does: "see what changed in the files",
        action: Action::Ask(Command::Review),
        waits: false,
    },
    Named {
        name: "/model",
        does: "choose the model",
        action: Action::Ask(Command::Models),
        waits: false,
    },
    Named {
        name: "/thinking",
        does: "choose the effort",
        action: Action::Effort,
        waits: false,
    },
    Named {
        name: "/fast",
        does: "turn fast mode on or off",
        action: Action::Ask(Command::Fast),
        waits: false,
    },
    Named {
        name: "/compact",
        does: "compact the conversation now",
        action: Action::Ask(Command::Compact),
        waits: true,
    },
    Named {
        name: "/context",
        does: "see what fills the context",
        action: Action::Ask(Command::Context),
        waits: false,
    },
    Named {
        name: "/table",
        does: "scroll and sort a result",
        action: Action::Ask(Command::Tables),
        waits: false,
    },
    Named {
        name: SIDE,
        does: "ask a question beside the work",
        action: Action::Side,
        waits: false,
    },
    Named {
        name: "/agents",
        does: "see the agents and their logs",
        action: Action::Ask(Command::Agents),
        waits: false,
    },
    Named {
        name: "/stop",
        does: "stop the agents",
        action: Action::Ask(Command::StopChildren),
        waits: false,
    },
    Named {
        name: "/quit",
        does: "quit fi",
        action: Action::Ask(Command::Quit),
        waits: false,
    },
];

/// The command that `text` names, and its argument, which may be empty. None when it is a message.
/// Some are there only if fi can run `children`.
pub(crate) fn named(text: &str, children: bool) -> Option<(&'static Named, &str)> {
    let (name, argument) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let named = COMMANDS
        .iter()
        .find(|named| named.name == name && named.is_offered(children))?;
    let argument = argument.trim();
    let fits = argument.is_empty() || !matches!(named.action, Action::Ask(_));
    fits.then_some((named, argument))
}

/// What the list completes.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Word {
    /// The name of a command, which is the whole prompt.
    Command,
    /// An `@` and what follows it, up to the cursor: `typed` characters.
    File { typed: usize },
}

/// A row of the list.
#[derive(Debug)]
struct Choice {
    /// What takes the place of the word.
    text: String,
    label: String,
}

/// The list while it is open. It is never empty.
#[derive(Debug)]
pub(crate) struct Menu {
    pub(crate) word: Word,
    choices: Vec<Choice>,
    selected: usize,
}

impl Menu {
    /// The commands that fit `prompt`, if it is one word that starts with `/`. Some are there only if
    /// fi can run `children`.
    pub(crate) fn commands(prompt: &str, children: bool) -> Option<Self> {
        if !prompt.starts_with('/') || prompt.contains(char::is_whitespace) {
            return None;
        }
        let choices = COMMANDS
            .iter()
            .filter(|named| named.name.starts_with(prompt) && named.is_offered(children))
            .map(|named| Choice {
                text: named.name.to_owned(),
                label: format!("{:<9}  {}", named.name, named.does),
            })
            .collect();
        Self::open(Word::Command, choices)
    }

    /// The files of `files` that fit `query`, which follows an `@`.
    pub(crate) fn files(files: &[String], query: &str) -> Option<Self> {
        let mut matcher = Matcher::new(Config::DEFAULT.match_paths());
        let pattern = Pattern::new(
            query,
            CaseMatching::Smart,
            Normalization::Smart,
            AtomKind::Fuzzy,
        );
        let choices = pattern
            .match_list(files, &mut matcher)
            .into_iter()
            .take(MOST)
            .map(|(path, _)| Choice {
                text: if path.contains(char::is_whitespace) {
                    format!("@\"{path}\" ")
                } else {
                    format!("@{path} ")
                },
                label: path.clone(),
            })
            .collect();
        let typed = query.chars().count() + 1;
        Self::open(Word::File { typed }, choices)
    }

    fn open(word: Word, choices: Vec<Choice>) -> Option<Self> {
        (!choices.is_empty()).then_some(Self {
            word,
            choices,
            selected: 0,
        })
    }

    /// Chooses the row below, or the one above if `back`, going round at the ends.
    pub(crate) fn step(&mut self, back: bool) {
        let count = self.choices.len();
        let step = if back { count - 1 } else { 1 };
        self.selected = (self.selected + step) % count;
    }

    /// What the chosen row puts in the prompt.
    pub(crate) fn chosen(&self) -> &str {
        self.choices
            .get(self.selected)
            .map_or("", |choice| &choice.text)
    }

    /// The rows, at most `most`, the chosen one among them.
    pub(crate) fn lines(&self, width: usize, most: usize) -> Vec<Line<'static>> {
        let first = (self.selected + 1).saturating_sub(most);
        self.choices
            .iter()
            .enumerate()
            .skip(first)
            .take(most)
            .map(|(index, choice)| {
                let (sign, color) = if index == self.selected {
                    ("→ ", theme::ACCENT)
                } else {
                    ("  ", theme::MUTED)
                };
                let line = truncate(&format!("{sign}{}", choice.label), width);
                Line::from(Span::styled(line, Style::new().fg(color)))
            })
            .collect()
    }
}
