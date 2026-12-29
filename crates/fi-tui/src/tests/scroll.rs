// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Where the window stands in the conversation.

use crossterm::event::{KeyCode, KeyModifiers, MouseEventKind};
use fi_core::Event;

use super::{Window, notices};
use crate::Update;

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
/// The rows that notices `first` to `last` take.
fn rows_of_notes(first: u32, last: u32) -> Vec<String> {
    (first..=last)
        .flat_map(|n| [String::new(), format!(" note {n}")])
        .collect()
}

#[test]
fn a_page_is_the_window_but_two_rows() {
    // 10 rows of conversation.
    let mut window = Window::new(20, 15);
    notices(&mut window, 30);
    assert_eq!(window.conversation_rows(), rows_of_notes(25, 29));
    window.key(KeyCode::PageUp);
    assert_eq!(window.conversation_rows(), rows_of_notes(21, 25));
    window.key(KeyCode::PageUp);
    assert_eq!(window.conversation_rows(), rows_of_notes(17, 21));
    window.key(KeyCode::PageDown);
    assert_eq!(window.conversation_rows(), rows_of_notes(21, 25));
}

#[test]
fn the_wheel_scrolls_three_rows() {
    let mut window = Window::new(20, 15);
    notices(&mut window, 30);
    window.mouse(MouseEventKind::ScrollUp, 0, 0);
    let rows = window.conversation_rows();
    assert_eq!(rows[..3], [" note 23", "", " note 24"]);
    window.mouse(MouseEventKind::ScrollDown, 0, 0);
    assert_eq!(window.conversation_rows(), rows_of_notes(25, 29));
}

#[test]
fn a_block_that_shows_nothing_takes_no_row() {
    let mut window = Window::new(20, 15);
    window.event(Event::Thinking("hidden".to_owned()));
    window.update(Update::Notice("one".to_owned()));
    window.event(Event::Thinking("hidden".to_owned()));
    window.update(Update::Notice("   ".to_owned()));
    notices(&mut window, 10);
    window.control('t');
    window.press(KeyCode::Home, KeyModifiers::CONTROL);
    let rows = window.conversation_rows();
    assert_eq!(rows[..5], ["", " one", "", " note 0", ""]);
}

#[test]
fn the_row_at_the_top_stays_when_its_block_gets_shorter() {
    let mut window = Window::new(12, 12);
    window.event(Event::Text("aaaa bbbb cccc dddd eeee ffff".to_owned()));
    notices(&mut window, 6);
    window.press(KeyCode::Home, KeyModifiers::CONTROL);
    window.mouse(MouseEventKind::ScrollDown, 0, 0);
    assert_eq!(window.conversation_rows()[0], " eeee ffff");
    window.resize(40, 12);
    let rows = window.conversation_rows();
    assert_eq!(rows[..3], [" aaaa bbbb cccc dddd eeee ffff", "", " note 0"]);
}

#[test]
fn control_shift_up_and_down_go_from_message_to_message() {
    let mut window = Window::new(20, 15);
    window.event(Event::Sent("first".to_owned()));
    notices(&mut window, 10);
    window.event(Event::Sent("second".to_owned()));
    notices(&mut window, 10);
    let jump = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
    let top = |window: &mut Window| window.conversation_rows()[..3].to_vec();

    window.press(KeyCode::Home, KeyModifiers::CONTROL);
    let first = ["", "", " first"];
    assert_eq!(top(&mut window), first);
    // There is none before the first.
    window.press(KeyCode::Up, jump);
    assert_eq!(top(&mut window), first);
    // Inside a message, up goes to its start.
    window.mouse(MouseEventKind::ScrollDown, 0, 0);
    assert_ne!(top(&mut window), first);
    window.press(KeyCode::Up, jump);
    assert_eq!(top(&mut window), first);

    window.press(KeyCode::Down, jump);
    assert_eq!(top(&mut window), ["", "", " second"]);
    window.press(KeyCode::Up, jump);
    assert_eq!(top(&mut window), first);
    // Down from the last message goes to the end.
    window.press(KeyCode::Down, jump);
    window.press(KeyCode::Down, jump);
    assert_eq!(window.conversation_rows(), rows_of_notes(5, 9));
}
