// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The whole window.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEventKind};
use fi_core::Event;
use ratatui::style::Color;
use serde_json::json;

use super::{Window, call, conversation, numbered, ran};
use crate::{Footer, Update, app::Effect, print, text::clean, theme};

#[test]
fn any_window_is_drawn() {
    for (width, height) in [
        (0, 0),
        (0, 9),
        (9, 0),
        (1, 1),
        (2, 3),
        (1, 40),
        (40, 1),
        (5, 8),
        (12, 12),
    ] {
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
fn a_long_conversation_scrolls_and_streams_fast() {
    let mut window = Window::new(120, 50);
    for n in 0..1250_u32 {
        window.event(Event::Sent(format!("message {n}")));
        window.event(Event::Thinking(format!("thought {n}")));
        window.event(Event::Text(format!("**answer** {n}\n\n- a\n- b")));
        window.event(Event::Call(call("1", "nu", &json!({"command": "ls"}))));
        window.event(ran(&numbered(20), false));
    }
    assert_eq!(window.app.session.transcript.blocks().len(), 5000);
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
#[test]
fn the_prompt_stands_between_its_borders_above_the_footer() {
    let mut window = Window::new(40, 8);
    window.write("hello");
    let border = "─".repeat(40);
    assert_eq!(
        window.screen(),
        [
            "",
            "",
            "",
            &border,
            "hello",
            &border,
            "~/code (main)",
            "0.0%/200k (auto)         opus-5-6 • high",
        ]
    );
}

#[test]
fn the_border_says_that_fi_works_and_spins() {
    let mut window = Window::new(30, 20);
    window.update(Update::Working(true));
    let started = window.now;
    for (milliseconds, frame) in [(0, "⠋"), (170, "⠹"), (960, "⠹")] {
        window.now = started + Duration::from_millis(milliseconds);
        let border = format!("── {frame} Working... {}", "─".repeat(14));
        assert_eq!(window.screen()[15], border, "{milliseconds}");
    }
}

#[test]
fn the_colour_of_a_message_stops_with_it() {
    let mut window = Window::new(40, 20);
    window.event(Event::Sent("asked".to_owned()));
    window.event(Event::Text("answered".to_owned()));
    let asked = window.place("asked").1;
    let answered = window.place("answered").1;
    let buffer = window.terminal.backend().buffer();
    assert_eq!(buffer[(39, asked)].bg, theme::USER_MESSAGE_BG);
    assert_eq!(buffer[(39, answered)].bg, Color::Reset);
}

#[test]
fn a_prompt_that_comes_back_is_drawn_at_its_height_at_once() {
    let mut window = Window::new(30, 20);
    window.update(Update::Restore("word ".repeat(20)));
    let screen = window.screen();
    let border = screen.iter().position(|row| row.starts_with('─'));
    // Four rows of prompt between the borders, then the footer.
    assert_eq!(border, Some(12), "{screen:#?}");
}

#[test]
fn a_wrapped_line_is_printed_whole() {
    let mut window = Window::new(12, 20);
    window.event(Event::Text("one two three four\n\nfive".to_owned()));
    let mut printed = Vec::new();
    print::write_to(&mut window.app, 12, &mut printed).unwrap();
    let printed = clean(&String::from_utf8(printed).unwrap());
    assert_eq!(printed, "\n one two three four\n \n five\n");
}
