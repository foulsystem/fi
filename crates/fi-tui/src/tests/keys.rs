// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The keys.

use std::{ffi::OsStr, time::Duration};

use crossterm::event::{Event as Input, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use fi_core::{Effort, Event};

use super::{Window, notices, numbered};
use crate::{Command, Update, app::Effect, editor::Editing, theme};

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
#[test]
fn a_released_key_types_nothing() {
    let mut window = Window::new(40, 20);
    let release = KeyEvent::new_with_kind(
        KeyCode::Char('a'),
        KeyModifiers::NONE,
        KeyEventKind::Release,
    );
    window.app.input(Input::Key(release), window.now);
    assert_eq!(window.app.prompt.text(), "");
    // Nor does it send: the prompt ignores releases by itself, the other keys do not.
    window.write("b");
    let release =
        KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Release);
    assert!(window.app.input(Input::Key(release), window.now).is_empty());
    assert_eq!(window.app.prompt.text(), "b");
}

#[test]
fn keys_with_control_alone_mean_other_things() {
    let mut window = Window::new(40, 20);
    // Without control, they are letters.
    for letter in ['j', 'g', 'x'] {
        assert!(window.key(KeyCode::Char(letter)).is_empty());
    }
    assert_eq!(window.app.prompt.text(), "jgx");
}

#[test]
fn tab_changes_the_effort_only_with_shift() {
    let mut window = Window::new(40, 20);
    assert_eq!(window.command(KeyCode::Tab, KeyModifiers::NONE), None);
    assert_eq!(window.app.prompt.text(), "   ");
    assert_eq!(
        window.command(KeyCode::Tab, KeyModifiers::SHIFT),
        Some(Command::Effort(Effort::Xhigh))
    );
    assert_eq!(window.app.prompt.text(), "   ");
}

#[test]
fn the_border_of_the_prompt_has_the_colour_of_the_effort() {
    let mut window = Window::new(40, 20);
    let mut colours = Vec::new();
    for effort in [
        Effort::Xhigh,
        Effort::Max,
        Effort::Low,
        Effort::Medium,
        Effort::High,
    ] {
        assert_eq!(
            window.command(KeyCode::BackTab, KeyModifiers::SHIFT),
            Some(Command::Effort(effort))
        );
        // The border below the prompt is above the two lines of the footer.
        let colour = window.terminal.backend().buffer()[(0, 17)].fg;
        assert_eq!(colour, theme::effort(effort));
        assert!(!colours.contains(&colour), "{effort:?}");
        colours.push(colour);
    }
}

#[test]
fn up_and_down_with_control_or_shift_bring_no_earlier_prompt() {
    let mut window = Window::new(40, 20);
    window.write("sent");
    window.key(KeyCode::Enter);
    for modifiers in [KeyModifiers::CONTROL, KeyModifiers::SHIFT] {
        window.press(KeyCode::Up, modifiers);
        assert_eq!(window.app.prompt.text(), "", "{modifiers:?}");
    }
    window.key(KeyCode::Up);
    assert_eq!(window.app.prompt.text(), "sent");
    for modifiers in [KeyModifiers::CONTROL, KeyModifiers::SHIFT] {
        window.press(KeyCode::Down, modifiers);
        assert_eq!(window.app.prompt.text(), "sent", "{modifiers:?}");
    }
}

#[test]
fn up_and_down_move_in_a_prompt_of_several_lines() {
    let mut window = Window::new(40, 20);
    window.write("ab");
    window.control('j');
    window.write("cd");
    window.key(KeyCode::Up);
    window.write("x");
    window.key(KeyCode::Down);
    window.write("y");
    assert_eq!(window.app.prompt.text(), "abx\ncdy");
}

#[test]
fn down_goes_through_the_prompts_that_came_after() {
    let mut window = Window::new(40, 20);
    for prompt in ["first", "second"] {
        window.write(prompt);
        window.key(KeyCode::Enter);
    }
    window.key(KeyCode::Up);
    window.key(KeyCode::Up);
    window.key(KeyCode::Down);
    assert_eq!(window.app.prompt.text(), "second");
}

#[test]
fn a_key_that_scrolls_with_control_does_nothing_without_it() {
    let mut window = Window::new(20, 15);
    for n in 0..20_u32 {
        window.event(Event::Sent(format!("sent {n}")));
    }
    let end = window.conversation_rows();
    window.key(KeyCode::Home);
    for modifiers in [KeyModifiers::CONTROL, KeyModifiers::SHIFT] {
        window.press(KeyCode::Up, modifiers);
    }
    assert_eq!(window.conversation_rows(), end);

    window.press(KeyCode::Home, KeyModifiers::CONTROL);
    let start = window.conversation_rows();
    assert_ne!(start, end);
    window.key(KeyCode::End);
    for modifiers in [KeyModifiers::CONTROL, KeyModifiers::SHIFT] {
        window.press(KeyCode::Down, modifiers);
    }
    assert_eq!(window.conversation_rows(), start);
}

#[test]
fn only_control_shift_f_opens_the_search() {
    let mut window = Window::new(40, 20);
    notices(&mut window, 1);
    window.press(KeyCode::Char('F'), KeyModifiers::SHIFT);
    window.control('f');
    assert!(!window.text().contains("search:"));
    assert_eq!(window.app.prompt.text(), "F");
    window.press(
        KeyCode::Char('F'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );
    assert!(window.text().contains("search:"));
}

#[test]
fn a_prompt_that_was_stored_comes_back() {
    let mut window = Window::new(40, 20);
    window.update(super::untimed(vec![fi_core::Entry::User(vec![
        fi_core::Content::Text("stored".to_owned()),
        fi_core::Content::Text("<note>added</note>".to_owned()),
    ])]));
    window.key(KeyCode::Up);
    assert_eq!(window.app.prompt.text(), "stored");
}

#[test]
fn a_line_is_deleted_and_brought_back_with_the_keys_of_pi() {
    let mut window = Window::new(80, 30);
    window.write("one");
    window.control('j');
    window.write("two");
    window.control('u');
    window.write("three");
    let sent = |text: &str| Some(Command::Send(text.to_owned()));
    let enter = |window: &mut Window| window.command(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(enter(&mut window), sent("one\nthree"));
    for undo in ['-', '7'] {
        window.write("four");
        window.control('u');
        window.control(undo);
        assert_eq!(enter(&mut window), sent("four"), "{undo}");
    }
}
