// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The mouse.

use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEventKind};
use fi_core::Event;
use ratatui::style::Modifier;

use super::{Window, notices};
use crate::{Update, app::Effect};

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
    // A terminal without a selection of its own passes its shortcut on.
    let again = window.press(KeyCode::Char('c'), KeyModifiers::SUPER);
    assert!(matches!(again.as_slice(), [Effect::Copy(same)] if same == text));
    // Nothing right of the text: the clipboard keeps what it has.
    let blank = window.place("漢").1;
    window.mouse(MouseEventKind::Down(MouseButton::Left), 15, blank);
    window.mouse(MouseEventKind::Drag(MouseButton::Left), 18, blank);
    let effects = window.mouse(MouseEventKind::Up(MouseButton::Left), 18, blank);
    assert!(effects.is_empty(), "{effects:?}");
    // A click selects nothing.
    window.mouse(MouseEventKind::Down(MouseButton::Left), start.0, start.1);
    assert!(
        window
            .mouse(MouseEventKind::Up(MouseButton::Left), start.0, start.1)
            .is_empty()
    );
    window.mouse(MouseEventKind::Down(MouseButton::Left), start.0, start.1);
    for c in ['c', 'v'] {
        let effects = window.press(KeyCode::Char(c), KeyModifiers::SUPER);
        assert!(effects.is_empty(), "{effects:?}");
    }
    assert!(window.app.prompt.is_empty());
}

#[test]
fn only_a_press_on_the_conversation_starts_a_selection() {
    let mut window = Window::new(20, 15);
    notices(&mut window, 10);
    // The border of the prompt is the row below the conversation.
    window.mouse(MouseEventKind::Down(MouseButton::Left), 3, 10);
    window.mouse(MouseEventKind::Drag(MouseButton::Left), 3, 3);
    assert!(
        window
            .mouse(MouseEventKind::Up(MouseButton::Left), 3, 3)
            .is_empty()
    );
    window.mouse(MouseEventKind::Down(MouseButton::Left), 1, 9);
    window.mouse(MouseEventKind::Drag(MouseButton::Left), 3, 9);
    assert!(matches!(
        window.mouse(MouseEventKind::Up(MouseButton::Left), 3, 9).as_slice(),
        [Effect::Copy(text)] if text == "not"
    ));
}

#[test]
fn a_drag_to_the_first_or_last_row_scrolls() {
    let mut window = Window::new(20, 15);
    notices(&mut window, 30);
    window.key(KeyCode::PageUp);
    let top = |window: &mut Window| window.conversation_rows()[..2].to_vec();
    assert_eq!(top(&mut window), ["", " note 21"]);
    window.mouse(MouseEventKind::Down(MouseButton::Left), 1, 5);
    for row in [5, 1, 8] {
        window.mouse(MouseEventKind::Drag(MouseButton::Left), 3, row);
        assert_eq!(top(&mut window), ["", " note 21"], "{row}");
    }
    window.mouse(MouseEventKind::Drag(MouseButton::Left), 3, 9);
    assert_eq!(top(&mut window), [" note 21", ""]);
    window.mouse(MouseEventKind::Drag(MouseButton::Left), 3, 0);
    assert_eq!(top(&mut window), ["", " note 21"]);
}

#[test]
fn a_selection_is_marked_from_where_it_starts_to_where_it_ends() {
    let mut window = Window::new(20, 30);
    window.update(Update::Notice("before".to_owned()));
    window.event(Event::Text(
        "> aaaa bbbb cccc dddd eeee ffff gggg hhhh iiii".to_owned(),
    ));
    window.update(Update::Notice("after".to_owned()));
    // The conversation is at the end of its 25 rows.
    let start = window.place("bbbb");
    let end = window.place("hhhh");
    window.mouse(MouseEventKind::Down(MouseButton::Left), start.0, start.1);
    window.mouse(MouseEventKind::Drag(MouseButton::Left), end.0, end.1);
    let marked = window.marks(|cell| cell.modifier.contains(Modifier::REVERSED));
    let marked: Vec<String> = marked.into_iter().filter(|row| !row.is_empty()).collect();
    assert_eq!(
        marked,
        ["........#########", "...##############", "...######",]
    );
    window.key(KeyCode::Esc);
    let marked = window.marks(|cell| cell.modifier.contains(Modifier::REVERSED));
    assert!(marked.iter().all(String::is_empty), "{marked:#?}");
}
