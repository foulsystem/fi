// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A side question and its answer, in place of the prompt.

use crossterm::event::{KeyCode, KeyModifiers, MouseEventKind};
use ratatui::style::Modifier;

use super::{Window, untimed};
use crate::{Command, SideNews, Update};

/// Types `text` and sends it.
fn send(window: &mut Window, text: &str) -> Option<Command> {
    window.write(text);
    window.command(KeyCode::Enter, KeyModifiers::NONE)
}

/// Asks `question` as question `id`.
fn ask(window: &mut Window, id: u64, question: &str) {
    let asked = send(window, &format!("/btw {question}"));
    let question = question.to_owned();
    assert_eq!(asked, Some(Command::Side { id, question }));
}

fn news(window: &mut Window, id: u64, news: SideNews) {
    window.update(Update::Side { id, news });
}

/// The rows of the question that is open, from its title on.
fn open(window: &mut Window) -> Vec<String> {
    let screen = window.screen();
    let title = screen.iter().position(|row| row == "Side question");
    let from = title.expect("no side question is open");
    let rows = screen.into_iter().skip(from);
    rows.take_while(|row| !row.starts_with('─')).collect()
}

/// The shown lines of the answer that start with `line`.
fn lines(window: &mut Window) -> Vec<String> {
    let rows = open(window).into_iter();
    rows.filter_map(|row| row.trim().strip_prefix("line ").map(str::to_owned))
        .collect()
}

#[test]
fn the_question_and_then_the_answer_as_it_arrives_are_shown() {
    for width in [80, 30] {
        let mut window = Window::new(width, 24);
        window.update(Update::Working(true));
        ask(&mut window, 1, "why?");
        assert_eq!(
            open(&mut window),
            [
                "Side question",
                " why?",
                "",
                " asking...",
                "↑↓ scroll  esc close"
            ]
        );
        news(&mut window, 1, SideNews::Text("**Bec".to_owned()));
        news(&mut window, 1, SideNews::Text("ause**".to_owned()));
        assert_eq!(open(&mut window)[3], " Because");
        assert!(!window.text().contains("asking"));
        let (x, y) = window.place("Because");
        window.draw();
        let buffer = window.terminal.backend().buffer();
        assert!(buffer[(x, y)].modifier.contains(Modifier::BOLD));

        // An answer of an earlier question is not this one.
        news(&mut window, 7, SideNews::Text(" not".to_owned()));
        assert_eq!(open(&mut window)[3], " Because");
        news(&mut window, 1, SideNews::Answer("So it is.".to_owned()));
        news(&mut window, 1, SideNews::Text(" more".to_owned()));
        assert_eq!(open(&mut window)[3], " So it is.");
    }
}

#[test]
fn a_try_that_failed_takes_its_text_with_it() {
    let mut window = Window::new(80, 24);
    ask(&mut window, 1, "why?");
    news(&mut window, 1, SideNews::Text("half".to_owned()));
    news(&mut window, 1, SideNews::Retry("overloaded".to_owned()));
    assert_eq!(open(&mut window)[3], " overloaded");
    news(&mut window, 1, SideNews::Text("whole".to_owned()));
    assert_eq!(open(&mut window)[3..4], [" whole"]);
}

#[test]
fn a_failure_is_shown_there_and_not_in_the_conversation() {
    for width in [80, 30] {
        let mut window = Window::new(width, 24);
        ask(&mut window, 1, "why?");
        news(&mut window, 1, SideNews::Failed("no\x1b[2J net".to_owned()));
        assert_eq!(open(&mut window)[3], " Error: no net");
        assert!(window.key(KeyCode::Esc).is_empty());
        assert!(!window.text().contains("no net"));
        // Nor is the question, or an answer.
        assert!(!window.text().contains("why?"));
    }
}

#[test]
fn escape_closes_it_and_stops_the_request() {
    for key in [
        (KeyCode::Esc, KeyModifiers::NONE),
        (KeyCode::Char('c'), KeyModifiers::CONTROL),
    ] {
        let mut window = Window::new(80, 24);
        window.update(Update::Working(true));
        ask(&mut window, 1, "why?");
        assert_eq!(window.command(key.0, key.1), Some(Command::StopSide));
        assert!(!window.text().contains("Side question"));
        // What still comes is not taken.
        news(&mut window, 1, SideNews::Answer("late".to_owned()));
        assert_eq!(send(&mut window, "/btw"), None);
        assert_eq!(open(&mut window)[3], " stopped");
        // Nothing is under way to stop.
        assert!(window.key(KeyCode::Esc).is_empty());
    }
}

#[test]
fn the_command_alone_opens_the_last_question_until_it_is_forgotten() {
    for width in [80, 30] {
        let mut window = Window::new(width, 24);
        assert_eq!(send(&mut window, "/btw"), None);
        assert!(window.text().contains("no side question"));
        ask(&mut window, 1, "one");
        news(&mut window, 1, SideNews::Answer("1".to_owned()));
        assert!(window.key(KeyCode::Esc).is_empty());
        ask(&mut window, 2, "two");
        news(&mut window, 2, SideNews::Answer("2".to_owned()));
        assert!(window.key(KeyCode::Esc).is_empty());
        for _ in 0_u32..2 {
            assert_eq!(send(&mut window, "/btw  "), None);
            assert_eq!(open(&mut window)[1..4], [" two", "", " 2"]);
            assert!(window.key(KeyCode::Esc).is_empty());
        }
        window.update(Update::SideForgotten);
        assert_eq!(send(&mut window, "/btw"), None);
        assert!(!window.text().contains("Side question"));

        // One that is open is closed too.
        ask(&mut window, 3, "three");
        window.update(Update::SideForgotten);
        assert!(!window.text().contains("Side question"));
    }
}

#[test]
fn the_list_completes_the_command_for_its_question() {
    let mut window = Window::new(80, 24);
    window.write("/b");
    assert!(window.key(KeyCode::Enter).is_empty());
    assert_eq!(window.app.prompt.text(), "/btw ");
    assert_eq!(
        send(&mut window, "what now"),
        Some(Command::Side {
            id: 1,
            question: "what now".to_owned()
        })
    );
    assert!(window.app.prompt.is_empty());

    let mut window = Window::new(80, 24);
    window.write("/bt");
    assert!(window.key(KeyCode::Tab).is_empty());
    assert_eq!(window.app.prompt.text(), "/btw ");

    // Another word is a message.
    let mut window = Window::new(80, 24);
    assert_eq!(
        send(&mut window, "/btwx y"),
        Some(Command::Send("/btwx y".to_owned()))
    );
}

#[test]
fn a_long_answer_takes_two_thirds_and_follows_its_end_until_it_is_scrolled() {
    let part = |range: std::ops::Range<u32>| -> String {
        let lines = range.map(|n| format!("line {n}\n\n"));
        lines.collect::<Vec<_>>().concat()
    };
    let numbers =
        |range: std::ops::Range<u32>| -> Vec<String> { range.map(|n| n.to_string()).collect() };
    for width in [80, 30] {
        let mut window = Window::new(width, 30);
        window.update(untimed(Vec::new()));
        ask(&mut window, 1, "count");
        news(&mut window, 1, SideNews::Text(part(0_u32..20)));
        // Two thirds of 30 rows, with the borders.
        assert_eq!(open(&mut window).len(), 18);
        let shown = |window: &mut Window| lines(window);
        let end = shown(&mut window);
        assert_eq!(end.last().map(String::as_str), Some("19"));
        let page = u32::try_from(end.len()).unwrap();

        news(&mut window, 1, SideNews::Text(part(20..22)));
        assert_eq!(shown(&mut window).last().map(String::as_str), Some("21"));

        assert!(window.key(KeyCode::Home).is_empty());
        let start = shown(&mut window);
        assert_eq!(start.first().map(String::as_str), Some("0"));
        // It stays where it was put.
        news(&mut window, 1, SideNews::Text(part(22..24)));
        assert_eq!(shown(&mut window), start);

        // The question and the empty rows count too.
        for _ in 0_u32..3 {
            window.key(KeyCode::Down);
        }
        assert_eq!(shown(&mut window).first().map(String::as_str), Some("1"));
        for _ in 0_u32..3 {
            window.key(KeyCode::Up);
        }
        assert_eq!(shown(&mut window), start);
        window.key(KeyCode::PageDown);
        assert!(!shown(&mut window).contains(&"0".to_owned()));
        window.key(KeyCode::PageUp);
        assert_eq!(shown(&mut window), start);
        window.mouse(MouseEventKind::ScrollDown, 1, 20);
        assert_ne!(shown(&mut window), start);
        window.mouse(MouseEventKind::ScrollUp, 1, 20);
        assert_eq!(shown(&mut window), start);

        window.key(KeyCode::End);
        assert_eq!(shown(&mut window).last().map(String::as_str), Some("23"));
        news(&mut window, 1, SideNews::Text(part(24..25)));
        assert_eq!(shown(&mut window), numbers(25 - page..25));

        // Back at the end by scrolling, it follows it again.
        window.key(KeyCode::Up);
        window.key(KeyCode::Down);
        news(&mut window, 1, SideNews::Text(part(25..26)));
        assert_eq!(shown(&mut window).last().map(String::as_str), Some("25"));
    }
}
