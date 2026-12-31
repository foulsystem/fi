// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The UI as it is drawn, and what keys and news do to it.

mod agents;
mod blocks;
mod context;
mod folds;
mod keys;
mod markdown;
mod menu;
mod mouse;
mod pickers;
mod reports;
mod review;
mod scroll;
mod search;
mod shell;
mod side;
mod table;
mod window;

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::{
    Event as Input, KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind,
};
use fi_core::{Call, CallId, Content, Effort, Entry, Event, ToolOutput, Usage};
use ratatui::{Terminal, backend::TestBackend, buffer::Cell};
use serde_json::{json, value::RawValue};
use unicode_width::UnicodeWidthStr as _;

use crate::{
    Command, Footer, Update,
    app::{App, Effect},
};

struct Window {
    app: App,
    terminal: Terminal<TestBackend>,
    now: Instant,
    wall: SystemTime,
}

impl Window {
    fn new(width: u16, height: u16) -> Self {
        let mut window = Self {
            app: App::default(),
            terminal: Terminal::new(TestBackend::new(width, height)).unwrap(),
            now: Instant::now(),
            wall: UNIX_EPOCH,
        };
        window.update(Update::Footer(Footer {
            directory: "~/code".to_owned(),
            branch: Some("main".to_owned()),
            model: "opus-5-6".to_owned(),
            effort: Effort::High,
            limit: 200_000,
            idle_limit: 200_000,
            ..Footer::default()
        }));
        window.draw();
        window
    }

    fn update(&mut self, update: Update) {
        self.app.update(update, self.now, self.wall);
    }

    fn event(&mut self, event: Event) {
        self.update(Update::Event(event));
    }

    fn draw(&mut self) {
        let (now, wall) = (self.now, self.wall);
        let app = &mut self.app;
        self.terminal
            .draw(|frame| {
                let area = frame.area();
                app.draw(area, frame.buffer_mut(), now, wall);
            })
            .unwrap();
    }

    fn resize(&mut self, width: u16, height: u16) {
        self.terminal.backend_mut().resize(width, height);
        self.draw();
    }

    /// The rows of the window, without the spaces at their ends.
    fn screen(&mut self) -> Vec<String> {
        self.draw();
        let buffer = self.terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < buffer.area.width {
                    let symbol = buffer[(x, y)].symbol();
                    row.push_str(symbol);
                    x += u16::try_from(symbol.width().max(1)).unwrap();
                }
                row.trim_end().to_owned()
            })
            .collect()
    }

    fn text(&mut self) -> String {
        self.screen().join("\n")
    }

    /// The rows of the conversation.
    fn conversation_rows(&mut self) -> Vec<String> {
        let mut screen = self.screen();
        screen.truncate(usize::from(self.app.session.area.height));
        screen
    }

    /// The rows of the conversation, with `#` where `marked` holds and `.` elsewhere, cut after the
    /// last `#`.
    fn marks(&mut self, marked: impl Fn(&Cell) -> bool) -> Vec<String> {
        self.draw();
        let buffer = self.terminal.backend().buffer();
        (0..self.app.session.area.height)
            .map(|y| {
                let row: String = (0..buffer.area.width)
                    .map(|x| if marked(&buffer[(x, y)]) { '#' } else { '.' })
                    .collect();
                row.trim_end_matches('.').to_owned()
            })
            .collect()
    }

    fn press(&mut self, code: KeyCode, modifiers: KeyModifiers) -> Vec<Effect> {
        let effects = self
            .app
            .input(Input::Key(KeyEvent::new(code, modifiers)), self.now);
        self.draw();
        effects
    }

    fn key(&mut self, code: KeyCode) -> Vec<Effect> {
        self.press(code, KeyModifiers::NONE)
    }

    fn control(&mut self, c: char) -> Vec<Effect> {
        self.press(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn write(&mut self, text: &str) {
        for c in text.chars() {
            self.key(KeyCode::Char(c));
        }
    }

    fn command(&mut self, code: KeyCode, modifiers: KeyModifiers) -> Option<Command> {
        match *self.press(code, modifiers).as_slice() {
            [Effect::Command(ref command)] => Some(command.clone()),
            _ => None,
        }
    }

    fn mouse(&mut self, kind: MouseEventKind, column: u16, row: u16) -> Vec<Effect> {
        let mouse = MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        let effects = self.app.input(Input::Mouse(mouse), self.now);
        self.draw();
        effects
    }

    /// Where `needle` starts.
    fn place(&mut self, needle: &str) -> (u16, u16) {
        for (y, row) in self.screen().iter().enumerate() {
            if let Some((before, _)) = row.split_once(needle) {
                return (before.width().try_into().unwrap(), y.try_into().unwrap());
            }
        }
        panic!("{needle} is not shown");
    }
}

/// `entries` as stored, all at once.
fn untimed(entries: Vec<Entry>) -> Update {
    let timed = entries.into_iter().map(|entry| (UNIX_EPOCH, entry));
    Update::Entries(timed.collect())
}

fn call(id: &str, name: &str, input: &serde_json::Value) -> Call {
    Call {
        id: CallId::new(id),
        name: name.to_owned(),
        input: RawValue::from_string(input.to_string()).unwrap(),
    }
}

fn ran(output: &str, failed: bool) -> Event {
    Event::Ran(ToolOutput {
        content: vec![Content::Text(output.to_owned())],
        failed,
        effect: fi_core::Effect::Ran,
    })
}

fn numbered(count: usize) -> String {
    let lines: Vec<String> = (1..=count).map(|n| format!("line {n}\n")).collect();
    lines.concat()
}

const ANSWER: &str = "# Title\n\n\
Some **bold** and `code`, [a link](https://example.com) here.\n\n\
- one\n- two\n  1. nested\n\n\
> quoted\n\n\
| name | value |\n|---|---|\n| a | 1 |\n\n\
```rust\nlet x = 1;\n```";

/// Adds notices `note 0` to `note count - 1`, each two rows.
fn notices(window: &mut Window, count: u32) {
    for n in 0..count {
        window.update(Update::Notice(format!("note {n}")));
    }
}

/// One block of each kind.
fn conversation(window: &mut Window) {
    window.update(Update::Working(true));
    window.event(Event::Sent("do the thing".to_owned()));
    window.event(Event::Thinking("let me think".to_owned()));
    window.event(Event::Text(ANSWER.to_owned()));
    window.event(Event::Usage(Usage {
        input: 1200,
        output: 4100,
        cache_read: 41_000,
        cache_write: 3800,
        fast: false,
    }));
    window.event(Event::Call(call(
        "1",
        "nu",
        &json!({"command": "ls", "timeout_secs": 5_u8}),
    )));
    window.now += Duration::from_millis(11_200);
    window.event(ran(&numbered(9), false));
    window.event(Event::Call(call(
        "2",
        "read",
        &json!({"path": "src/main.rs", "offset": 3_u8, "limit": 4_u8}),
    )));
    window.event(ran("contents of the file", false));
    window.event(Event::Call(call(
        "3",
        "edit",
        &json!({"path": "src/lib.rs", "edits": [{"old": "let a = 1;", "new": "let a = 2;"}]}),
    )));
    window.event(ran("edited", false));
    window.event(Event::Call(call(
        "4",
        "write",
        &json!({"path": "notes.md", "content": numbered(14)}),
    )));
    window.event(ran("written", false));
    window.event(Event::Text("done".to_owned()));
    window.update(Update::Working(false));
}
