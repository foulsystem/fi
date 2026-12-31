// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The log of an agent: its conversation, open in place of all but the footer. It is only read.

use std::time::{Instant, SystemTime};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use fi_core::Entry;
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    text::Line,
};

use crate::{app::Effect, conversation::Conversation, list::AgentRow, text::truncate, theme, view};

const KEYS: &str = "↑↓ scroll  ctrl+o expand  esc back";

#[derive(Debug)]
pub(crate) struct Log {
    /// The number of the agent.
    pub(crate) id: i64,
    title: String,
    pub(crate) conversation: Conversation,
}

impl Log {
    /// That of the agent `id`, of which nothing is known yet.
    pub(crate) fn new(id: i64) -> Self {
        Self {
            id,
            title: format!("agent {id}"),
            conversation: Conversation::default(),
        }
    }

    /// Takes the entries of the `agent`: all of them if `whole`, or those stored since.
    pub(crate) fn fill(
        &mut self,
        agent: &AgentRow,
        entries: &[(SystemTime, Entry)],
        whole: bool,
        now: Instant,
    ) {
        self.title = agent.title();
        if whole {
            self.conversation.entries(entries, now);
        } else {
            self.conversation.add(entries, now);
        }
        self.conversation.outdated();
    }

    /// Takes a key. `None` when it closes the log.
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "every other key means nothing to a log"
    )]
    pub(crate) fn key(&mut self, key: KeyEvent, now: Instant) -> Option<Vec<Effect>> {
        if let Some(effects) = self.conversation.key(key, now) {
            return Some(effects);
        }
        match key.code {
            KeyCode::Esc => return None,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => return None,
            KeyCode::Up => self.conversation.scroll(-1, now),
            KeyCode::Down => self.conversation.scroll(1, now),
            _ => {}
        }
        Some(Vec::new())
    }

    pub(crate) fn draw(&mut self, area: Rect, buffer: &mut Buffer, now: Instant) {
        let width = usize::from(area.width);
        let title = Style::new().fg(theme::TEXT).add_modifier(Modifier::BOLD);
        let title = Line::styled(truncate(&self.title, width), title);
        view::put(buffer, area, area.y, &title);
        let inside = Rect {
            y: area.y.saturating_add(1),
            height: area.height.saturating_sub(2),
            ..area
        };
        self.conversation.draw(inside, buffer, now);
        let search = self.conversation.search.as_ref();
        let keys = search.map_or_else(|| KEYS.to_owned(), |search| search.line(width));
        let keys = Line::styled(truncate(&keys, width), Style::new().fg(theme::MUTED));
        view::put(buffer, area, inside.bottom(), &keys);
    }
}
