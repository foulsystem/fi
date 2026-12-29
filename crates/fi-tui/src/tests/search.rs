// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The search.

use crossterm::event::{KeyCode, KeyModifiers};
use fi_core::Event;
use ratatui::style::Modifier;
use serde_json::json;

use super::{Window, call, numbered, ran};
use crate::{Update, theme};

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
/// The rows of the search, and which of them are marked as the current match.
fn found(window: &mut Window) -> (Vec<String>, Vec<String>) {
    let matches = window.marks(|cell| cell.bg == theme::SEARCH_MATCH_BG);
    let current = window.marks(|cell| {
        cell.bg == theme::SEARCH_MATCH_BG && cell.modifier.contains(Modifier::REVERSED)
    });
    let used = |rows: Vec<String>| rows.into_iter().filter(|row| !row.is_empty()).collect();
    (used(matches), used(current))
}

fn open(window: &mut Window) {
    window.press(
        KeyCode::Char('f'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );
}

fn line(window: &mut Window) -> String {
    let screen = window.screen();
    let line = screen.iter().find(|row| row.starts_with("search:"));
    line.unwrap().clone()
}

#[test]
fn every_match_is_marked_and_the_current_one_stands_out() {
    let mut window = Window::new(20, 30);
    window.event(Event::Text("find me here and find me there".to_owned()));
    window.update(Update::Notice("nothing".to_owned()));
    window.update(Update::Notice("here and find".to_owned()));
    window.update(Update::Notice("nothing".to_owned()));
    open(&mut window);
    window.write("and find");
    // The first match goes over two rows.
    let (matches, current) = found(&mut window);
    assert_eq!(matches, ["..............###", ".####", "......########"]);
    assert_eq!(current, ["..............###", ".####"]);
    window.key(KeyCode::Enter);
    let (_, current) = found(&mut window);
    assert_eq!(current, ["......########"]);
}

#[test]
fn an_empty_search_shows_no_hidden_output() {
    let mut window = Window::new(60, 30);
    window.event(Event::Call(call("1", "nu", &json!({"command": "ls"}))));
    window.event(ran(&numbered(20), false));
    open(&mut window);
    assert!(window.text().contains("ctrl+o to expand"));
    window.write("x");
    assert!(!window.text().contains("ctrl+o to expand"));
}

#[test]
fn what_arrives_while_the_search_is_open_is_found() {
    let mut window = Window::new(40, 20);
    window.update(Update::Notice("needle".to_owned()));
    open(&mut window);
    window.write("needle");
    assert!(line(&mut window).ends_with("  1/1"));
    window.update(Update::Notice("another needle".to_owned()));
    assert!(line(&mut window).ends_with("  1/2"));
}

#[test]
fn a_search_starts_at_the_first_match_from_the_top_of_the_window() {
    let mut window = Window::new(20, 15);
    for n in 0..30_u32 {
        let what = if [1, 27, 28].contains(&n) {
            "hit"
        } else {
            "miss"
        };
        window.update(Update::Notice(what.to_owned()));
    }
    open(&mut window);
    window.write("hit");
    assert_eq!(line(&mut window), "search: hit  2/3");
}

#[test]
fn a_match_out_of_sight_is_shown_a_third_below_the_top() {
    // 9 rows of conversation.
    let mut window = Window::new(40, 15);
    for n in 0..30_u32 {
        let what = if n == 10 { "needle" } else { "note" };
        window.update(Update::Notice(what.to_owned()));
    }
    open(&mut window);
    window.write("needle");
    let rows = window.conversation_rows();
    assert_eq!(rows.len(), 9);
    assert_eq!(rows[3], " needle", "{rows:#?}");
}

#[test]
fn matches_do_not_overlap() {
    let mut window = Window::new(40, 20);
    window.update(Update::Notice("aaaa".to_owned()));
    open(&mut window);
    window.write("aa");
    assert_eq!(line(&mut window), "search: aa  1/2");
}

#[test]
fn control_c_closes_the_search_and_other_control_keys_type_nothing() {
    let mut window = Window::new(40, 20);
    open(&mut window);
    window.write("c");
    window.control('a');
    assert!(line(&mut window).starts_with("search: c "));
    window.control('c');
    assert!(!window.text().contains("search:"));
}
