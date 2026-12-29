// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The UI as it is drawn, and what keys and news do to it.

use std::{
    ffi::OsStr,
    time::{Duration, Instant},
};

use crossterm::event::{
    Event as Input, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use fi_core::{Call, CallId, Content, Effort, Entry, Event, Part, ToolOutput, Usage};
use ratatui::{Terminal, backend::TestBackend, style::Modifier};
use serde_json::{json, value::RawValue};
use unicode_width::UnicodeWidthStr as _;

use crate::{
    Command, Footer, Update,
    app::{App, Effect},
    editor::Editing,
    print,
};

struct Window {
    app: App,
    terminal: Terminal<TestBackend>,
    now: Instant,
}

impl Window {
    fn new(width: u16, height: u16) -> Self {
        let mut window = Self {
            app: App::default(),
            terminal: Terminal::new(TestBackend::new(width, height)).unwrap(),
            now: Instant::now(),
        };
        window.update(Update::Footer(Footer {
            directory: "~/code".to_owned(),
            branch: Some("main".to_owned()),
            model: "opus-5-6".to_owned(),
            effort: Effort::High,
            limit: 200_000,
        }));
        window.draw();
        window
    }

    fn update(&mut self, update: Update) {
        self.app.update(update, self.now);
    }

    fn event(&mut self, event: Event) {
        self.update(Update::Event(event));
    }

    fn draw(&mut self) {
        let now = self.now;
        let app = &mut self.app;
        self.terminal
            .draw(|frame| {
                let area = frame.area();
                app.draw(area, frame.buffer_mut(), now);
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

#[test]
fn every_block_is_shown() {
    for width in [80, 30] {
        let mut window = Window::new(width, 200);
        conversation(&mut window);
        let text = window.text();
        for shown in [
            "do the thing",
            "let me think",
            "Title",
            "- one",
            "1. nested",
            "│ quoted",
            "┌",
            "let x = 1;",
            "$ ls",
            "line 9",
            "earlier lines",
            "Took 11.2s",
            "read src/main.rs:3-6",
            "edit src/lib.rs",
            "- let a = 1;",
            "+ let a = 2;",
            "write notes.md",
            "line 10",
            "done",
            "~/code (main)",
            "↑1.2k ↓4.1k R41k",
        ] {
            assert!(text.contains(shown), "{width}: {shown}\n{text}");
        }
        // A narrow footer cuts its end.
        for end in ["W3.8k CH89.1%", "• high"] {
            assert_eq!(width == 80, text.contains(end), "{text}");
        }
        for hidden in ["contents of the file", "line 11", "written"] {
            assert!(!text.contains(hidden), "{width}: {hidden}\n{text}");
        }

        window.control('o');
        let text = window.text();
        for shown in ["contents of the file", "line 14", "line 1\n"] {
            assert!(
                text.replace("   ", "").contains(shown.trim_end()),
                "{width}: {shown}\n{text}"
            );
        }
        assert!(!text.contains("ctrl+o"), "{text}");

        window.control('t');
        assert!(!window.text().contains("let me think"));
        window.control('t');
        assert!(window.text().contains("let me think"));
    }
}

#[test]
fn calls_and_borders_say_how_they_stand() {
    let mut window = Window::new(80, 30);
    window.update(Update::Working(true));
    window.event(Event::Call(call("1", "nu", &json!({"command": "sleep 9"}))));
    window.now += Duration::from_secs(3);
    let text = window.text();
    assert!(text.contains("Elapsed 3s"), "{text}");
    assert!(text.contains(" Working... ─"), "{text}");

    let bg = |window: &mut Window, needle: &str| {
        let (x, y) = window.place(needle);
        window.terminal.backend().buffer()[(x, y)].bg
    };
    let pending = bg(&mut window, "$ sleep");
    window.event(ran("no such command", true));
    assert_ne!(bg(&mut window, "$ sleep"), pending);
    window.update(Update::Working(false));
    assert!(!window.text().contains("Working"));
}

#[test]
fn the_words_that_differ_are_reversed() {
    let mut window = Window::new(80, 20);
    let input = json!({"path": "a", "edits": [{"old": "  let a = one;", "new": "  let a = two;"}]});
    window.event(Event::Call(call("1", "edit", &input)));
    let marked = |window: &mut Window, needle: &str| {
        let (x, y) = window.place(needle);
        let cell = &window.terminal.backend().buffer()[(x, y)];
        cell.modifier.contains(Modifier::REVERSED)
    };
    assert!(marked(&mut window, "one;"));
    assert!(marked(&mut window, "two;"));
    assert!(!marked(&mut window, "let a = two"));
}

#[test]
fn stored_entries_look_like_events_without_the_time() {
    let mut live = Window::new(60, 60);
    live.event(Event::Sent("hello".to_owned()));
    live.event(Event::Text("an answer".to_owned()));
    let usage = Usage {
        input: 10,
        output: 2,
        cache_read: 0,
        cache_write: 0,
    };
    live.event(Event::Usage(usage));
    let input = json!({"command": "ls"});
    live.event(Event::Call(call("1", "nu", &input.clone())));
    live.event(ran("a file", false));

    let mut stored = Window::new(60, 60);
    let assistant = serde_json::from_value(json!({"assistant": {
        "origin": {"provider": "p", "model": "m"},
        "parts": [
            serde_json::to_value(Part::Text("an answer".to_owned())).unwrap(),
            {"call": {"id": "1", "name": "nu", "input": input}},
        ],
        "native": null,
        "usage": usage,
    }}));
    // `native` holds any JSON, which only a parse of the text gives back.
    let assistant: Entry = match assistant {
        Ok(entry) => entry,
        Err(_) => serde_json::from_str(
            r#"{"assistant":{"origin":{"provider":"p","model":"m"},"parts":[{"text":"an answer"},{"call":{"id":"1","name":"nu","input":{"command":"ls"}}}],"native":null,"usage":{"input":10,"output":2,"cache_read":0,"cache_write":0}}}"#,
        )
        .unwrap(),
    };
    stored.update(Update::Entries(vec![
        Entry::User(vec![
            Content::Text("hello".to_owned()),
            Content::Text("<note>hidden</note>".to_owned()),
        ]),
        assistant,
        Entry::Results(vec![fi_core::ToolResult {
            call: CallId::new("1"),
            content: vec![Content::Text("a file".to_owned())],
            failed: false,
        }]),
    ]));
    let live = live.text().replace("Took 0.0s", "");
    let live: Vec<&str> = live
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let stored = stored.text();
    let stored: Vec<&str> = stored
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    assert_eq!(live, stored);
}

#[test]
fn a_retry_removes_what_the_failed_try_showed() {
    let mut window = Window::new(80, 30);
    window.event(Event::Sent("hello".to_owned()));
    window.event(Event::Thinking("half a thought".to_owned()));
    window.event(Event::Text("half an answer".to_owned()));
    window.event(Event::Retry {
        reason: "overloaded".to_owned(),
        wait: Duration::from_secs(2),
    });
    let text = window.text();
    assert!(!text.contains("half"), "{text}");
    assert!(text.contains("hello"), "{text}");
    assert!(text.contains("overloaded; trying again in 2 s"), "{text}");
}

#[test]
fn keys_ask_for_what_they_say() {
    let mut window = Window::new(80, 30);
    window.write("one");
    window.press(KeyCode::Enter, KeyModifiers::SHIFT);
    window.write("two");
    window.control('j');
    window.write("three");
    assert_eq!(
        window.command(KeyCode::Enter, KeyModifiers::NONE),
        Some(Command::Send("one\ntwo\nthree".to_owned()))
    );
    window.write("later");
    assert_eq!(
        window.command(KeyCode::Enter, KeyModifiers::ALT),
        Some(Command::SendAtEnd("later".to_owned()))
    );
    assert_eq!(window.command(KeyCode::Enter, KeyModifiers::NONE), None);
    assert_eq!(
        window.command(KeyCode::Up, KeyModifiers::ALT),
        Some(Command::TakeBack)
    );
    assert_eq!(window.command(KeyCode::Esc, KeyModifiers::NONE), None);
    window.update(Update::Working(true));
    assert_eq!(
        window.command(KeyCode::Esc, KeyModifiers::NONE),
        Some(Command::Stop)
    );
    window.write("/new");
    assert_eq!(window.command(KeyCode::Enter, KeyModifiers::NONE), None);
    assert!(window.text().contains("fi is working"));
    window.update(Update::Working(false));
    assert_eq!(
        window.command(KeyCode::Enter, KeyModifiers::NONE),
        Some(Command::New)
    );
    window.write("/compact");
    assert_eq!(
        window.command(KeyCode::Enter, KeyModifiers::NONE),
        Some(Command::Compact)
    );
    window.write("/unknown");
    assert_eq!(
        window.command(KeyCode::Enter, KeyModifiers::NONE),
        Some(Command::Send("/unknown".to_owned()))
    );
    assert_eq!(
        window.command(KeyCode::BackTab, KeyModifiers::SHIFT),
        Some(Command::Effort(Effort::Xhigh))
    );
    assert!(window.text().contains("• xhigh"));
    window.write("/quit");
    assert_eq!(
        window.command(KeyCode::Enter, KeyModifiers::NONE),
        Some(Command::Quit)
    );
}

#[test]
fn control_c_clears_and_twice_quits() {
    let mut window = Window::new(80, 20);
    window.write("draft");
    // `Ctrl+D` deletes in a prompt that is not empty.
    assert!(window.control('d').is_empty());
    assert!(window.control('c').is_empty());
    assert!(window.app.prompt.is_empty());
    window.now += Duration::from_secs(1);
    assert!(window.control('c').is_empty());
    assert!(matches!(
        window.control('c').as_slice(),
        [Effect::Command(Command::Quit)]
    ));
    assert!(matches!(
        window.control('d').as_slice(),
        [Effect::Command(Command::Quit)]
    ));
}

#[test]
fn up_and_down_bring_earlier_prompts() {
    let mut window = Window::new(40, 20);
    for prompt in ["first", "second"] {
        window.write(prompt);
        window.key(KeyCode::Enter);
    }
    window.write("draft");
    window.key(KeyCode::Up);
    assert_eq!(window.app.prompt.text(), "second");
    window.key(KeyCode::Up);
    assert_eq!(window.app.prompt.text(), "first");
    window.key(KeyCode::Down);
    window.key(KeyCode::Down);
    assert_eq!(window.app.prompt.text(), "draft");

    // Within a wrapped prompt, they move.
    window.control('c');
    window.write(&"word ".repeat(20));
    window.key(KeyCode::Up);
    assert!(window.app.prompt.text().starts_with("word"));
}

#[test]
fn waiting_messages_are_shown_and_come_back() {
    let mut window = Window::new(40, 20);
    window.update(Update::Waiting {
        now: vec!["now\nplease".to_owned()],
        end: vec!["x".repeat(100)],
    });
    let text = window.text();
    assert!(text.contains("Steering: now please"), "{text}");
    assert!(text.contains("Follow-up: xxx"), "{text}");
    assert!(
        text.contains("alt+up to edit all queued messages"),
        "{text}"
    );
    window.write("typed");
    window.update(Update::Restore("waited".to_owned()));
    assert_eq!(window.app.prompt.text(), "waited\n\ntyped");
}

#[test]
fn a_long_paste_keeps_the_prompt_small() {
    let mut window = Window::new(80, 40);
    let pasted = numbered(200).replace('\n', "\r");
    window.app.input(Input::Paste(pasted), window.now);
    let screen = window.screen();
    let border = screen.iter().position(|row| row.starts_with('─')).unwrap();
    // The two borders around 30% of the window, then the footer.
    assert_eq!(border, 40 - 2 - 2 - 12, "{screen:#?}");
    assert!(screen.join("\n").contains("line 200"));
    assert_eq!(window.app.prompt.text(), numbered(200));
}

#[test]
fn any_window_is_drawn() {
    for (width, height) in [(1, 1), (2, 3), (1, 40), (40, 1), (5, 8), (12, 12)] {
        let mut window = Window::new(width, height);
        conversation(&mut window);
        window.update(Update::Waiting {
            now: vec!["漢字".to_owned()],
            end: Vec::new(),
        });
        window.write("漢字 and more");
        window.press(
            KeyCode::Char('f'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        );
        window.write("line");
        window.key(KeyCode::Esc);
        window.key(KeyCode::Up);
        window.key(KeyCode::PageUp);
        window.mouse(MouseEventKind::Down(MouseButton::Left), 0, 0);
        window.mouse(MouseEventKind::Drag(MouseButton::Left), width, height);
        window.mouse(MouseEventKind::Up(MouseButton::Left), width, height);
        window.draw();
    }
}

#[test]
fn wide_characters_are_wrapped_and_not_split() {
    let mut window = Window::new(21, 30);
    window.event(Event::Text("漢字漢字漢字漢字漢字漢字 🦀🦀".to_owned()));
    let text = window.text();
    assert!(text.contains("漢字漢字漢字漢字漢\n 字漢字 🦀🦀"), "{text}");
}

/// A marker after escape sequences that set the title and the clipboard, and clear the screen.
const HOSTILE: &str = "a\u{1b}]0;title\u{7}\u{1b}[2Jb\u{1b}]52;c;eA==\u{1b}\\\rc\u{9b}d";

#[test]
fn nothing_from_outside_reaches_the_terminal_as_it_is() {
    let mut window = Window::new(120, 60);
    let hostile = |place: &str| format!("{place}-{HOSTILE}");
    window.update(Update::Footer(Footer {
        directory: hostile("dir"),
        branch: Some(hostile("branch")),
        model: hostile("model"),
        ..Footer::default()
    }));
    window.event(Event::Sent(hostile("sent")));
    window.event(Event::Thinking(hostile("thought")));
    window.event(Event::Text(format!(
        "{}\n\n`&#27;[31m` [x](y{HOSTILE}) entity &#x1b;]0;t&#7;\n\n```{HOSTILE}\n{HOSTILE}\n```",
        hostile("answer")
    )));
    let input = json!({"path": hostile("name"), "content": hostile("content")});
    window.event(Event::Call(call("1", "write", &input)));
    window.event(ran(&hostile("refused"), true));
    window.event(Event::Call(call(
        "2",
        "nu",
        &json!({"command": hostile("command")}),
    )));
    window.event(ran(&hostile("output"), false));
    window.event(Event::Call(call("3", &hostile("tool"), &json!({}))));
    window.update(Update::Error(hostile("error")));
    window.update(Update::Notice(hostile("notice")));
    window.update(Update::Waiting {
        now: vec![hostile("waiting")],
        end: Vec::new(),
    });
    window.update(Update::Restore(hostile("restored")));
    window.control('o');

    let screen = window.text();
    for place in [
        "dir", "branch", "model", "sent", "thought", "answer", "name", "content", "refused",
        "command", "output", "tool", "error", "notice", "waiting", "restored",
    ] {
        assert!(
            screen.contains(&format!("{place}-abcd")),
            "{place}\n{screen}"
        );
    }
    let cells = window.terminal.backend().buffer().content.iter();
    for cell in cells {
        assert!(!cell.symbol().chars().any(char::is_control), "{cell:?}");
    }

    let copied = window.control('x');
    let [Effect::Copy(ref answer)] = *copied.as_slice() else {
        panic!("{copied:?}");
    };
    assert!(!answer.contains('\u{1b}'), "{answer:?}");

    let mut printed = Vec::new();
    print::write_to(&mut window.app, 120, &mut printed).unwrap();
    let printed = String::from_utf8(printed).unwrap();
    assert!(printed.contains("answer-abcd"));
    for sequence in [
        "\u{1b}]",
        "\u{1b}[2J",
        "\u{1b}[31m",
        "\u{9b}",
        "\r",
        "\u{7}",
    ] {
        assert!(!printed.contains(sequence), "{sequence:?}");
    }
}

#[test]
fn the_window_stays_at_the_end_or_where_it_was_scrolled() {
    let mut window = Window::new(40, 20);
    for n in 0..30_u32 {
        window.event(Event::Sent(format!("message {n}")));
    }
    assert!(window.text().contains("message 29"));
    window.event(Event::Text("new text".to_owned()));
    assert!(window.text().contains("new text"));

    window.key(KeyCode::PageUp);
    window.key(KeyCode::PageUp);
    let top = window.screen()[..8].to_vec();
    window.event(Event::Text(" and more".to_owned()));
    window.event(Event::Sent("later".to_owned()));
    assert_eq!(window.screen()[..8], top);

    // What is at the top stays there.
    let first = top
        .iter()
        .find(|row| row.contains("message"))
        .unwrap()
        .clone();
    window.resize(60, 20);
    assert!(window.text().contains(&first), "{}", window.text());

    window.press(KeyCode::End, KeyModifiers::CONTROL);
    assert!(window.text().contains("later"));
    window.press(KeyCode::Home, KeyModifiers::CONTROL);
    assert!(window.text().contains("message 0"));
    window.press(KeyCode::Down, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
    assert!(window.screen()[..3].join("\n").contains("message 1"));
    window.press(KeyCode::Up, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
    assert!(window.screen()[..3].join("\n").contains("message 0"));
    for _ in 0..100_u32 {
        window.mouse(MouseEventKind::ScrollDown, 0, 0);
    }
    window.event(Event::Sent("followed again".to_owned()));
    assert!(window.text().contains("followed again"));
}

#[test]
fn a_selection_copies_the_text_and_not_its_rows() {
    let mut window = Window::new(20, 30);
    window.event(Event::Text(
        "one two three four five six seven\n\nabcdefghijklmnopqrstuvwxyz\n\n漢字".to_owned(),
    ));
    let start = window.place("two");
    let end = window.place("漢");
    window.mouse(MouseEventKind::Down(MouseButton::Left), start.0, start.1);
    window.mouse(MouseEventKind::Drag(MouseButton::Left), end.0, end.1);
    let (x, y) = window.place("three");
    assert!(
        window.terminal.backend().buffer()[(x, y)]
            .modifier
            .contains(Modifier::REVERSED)
    );
    let effects = window.mouse(MouseEventKind::Up(MouseButton::Left), end.0, end.1);
    let [Effect::Copy(ref text)] = *effects.as_slice() else {
        panic!("{effects:?}");
    };
    assert_eq!(
        text,
        "two three four five six seven\n\nabcdefghijklmnopqrstuvwxyz\n\n漢"
    );
    // A click selects nothing.
    window.mouse(MouseEventKind::Down(MouseButton::Left), start.0, start.1);
    assert!(
        window
            .mouse(MouseEventKind::Up(MouseButton::Left), start.0, start.1)
            .is_empty()
    );
}

#[test]
fn a_search_finds_wrapped_and_hidden_text() {
    let mut window = Window::new(24, 14);
    window.event(Event::Sent(
        "needle in a long line that is wrapped around".to_owned(),
    ));
    window.event(Event::Call(call("1", "nu", &json!({"command": "ls"}))));
    window.event(ran(&format!("Hidden Treasure\n{}", numbered(30)), false));
    assert!(!window.text().contains("Treasure"));
    window.press(
        KeyCode::Char('f'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );

    // Over two rows, in another case.
    window.write("LONG LINE THAT IS");
    let text = window.text();
    // The query is cut before the count is.
    assert!(text.contains("search: LONG LIN...  1/1"), "{text}");
    assert!(text.contains("needle"), "{text}");

    for _ in 0.."LONG LINE THAT IS".len() {
        window.key(KeyCode::Backspace);
    }
    window.write("treasure");
    let text = window.text();
    assert!(text.contains("Hidden Treasure"), "{text}");
    assert!(text.contains("1/1"), "{text}");

    window.write("x");
    assert!(window.text().contains("no match"));
    window.key(KeyCode::Esc);
    let text = window.text();
    assert!(
        !text.contains("search:") && !text.contains("Treasure"),
        "{text}"
    );

    window.press(
        KeyCode::Char('f'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );
    window.write("line ");
    let found = |window: &mut Window| {
        let text = window.text();
        let line = text.lines().find(|line| line.contains("search:")).unwrap();
        line.rsplit_once(' ').unwrap().1.to_owned()
    };
    let first = found(&mut window);
    window.key(KeyCode::Enter);
    assert_ne!(found(&mut window), first);
    window.press(KeyCode::Enter, KeyModifiers::SHIFT);
    assert_eq!(found(&mut window), first);
}

#[test]
fn a_long_conversation_scrolls_and_streams_fast() {
    let mut window = Window::new(120, 50);
    for n in 0..1250_u32 {
        window.event(Event::Sent(format!("message {n}")));
        window.event(Event::Thinking(format!("thought {n}")));
        window.event(Event::Text(format!("**answer** {n}\n\n- a\n- b")));
        window.event(Event::Call(call("1", "nu", &json!({"command": "ls"}))));
        window.event(ran(&numbered(20), false));
    }
    assert_eq!(window.app.transcript.blocks().len(), 5000);
    window.draw();
    let started = Instant::now();
    for _ in 0..30_u32 {
        window.key(KeyCode::PageUp);
    }
    for n in 0..30_u32 {
        window.event(Event::Text(format!(" piece {n}")));
        window.draw();
    }
    window.press(KeyCode::End, KeyModifiers::CONTROL);
    for n in 0..30_u32 {
        window.event(Event::Text(format!(" piece {n}")));
        window.draw();
    }
    // 90 frames in 3 s: 30 a second, even without optimisation.
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn the_editor_gives_the_text_back() {
    let mut editing = Editing::start(OsStr::new("echo added >>"), "typed\n").unwrap();
    assert_eq!(editing.wait().await.unwrap(), "typed\nadded");

    let mut editing = Editing::start(OsStr::new("false"), "typed").unwrap();
    let error = editing.wait().await.unwrap_err();
    assert!(error.contains("the editor ended with"), "{error}");

    let mut window = Window::new(60, 20);
    window.write("typed");
    assert!(matches!(
        window.control('g').as_slice(),
        [Effect::Edit(text)] if text == "typed"
    ));
    window.app.edited(Err(error));
    assert_eq!(window.app.prompt.text(), "typed");
    window.app.edited(Ok("changed".to_owned()));
    assert_eq!(window.app.prompt.text(), "changed");
}
