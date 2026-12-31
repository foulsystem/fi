// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Turns as they fold into one line, and open again.

use std::time::{Duration, UNIX_EPOCH};

use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEventKind};
use fi_core::{CallId, Compaction, Content, Entry, Event, ToolResult, Usage};
use serde_json::{Value, json};

use super::{Window, call, numbered, ran};
use crate::Update;

const USAGE: Usage = Usage {
    input: 10,
    output: 2,
    cache_read: 0,
    cache_write: 0,
    fast: false,
};

const LINE: &str = "5 calls, 1 failed, 2 files, 2 min";

/// The calls of the response of [`turn`], and whether each fails.
fn calls() -> [(&'static str, Value, bool); 5] {
    let edit = |path: &str| json!({"path": path, "edits": [{"old": "a", "new": "b"}]});
    let write = |path: &str| json!({"path": path, "content": "x"});
    [
        ("nu", json!({"command": "ls"}), false),
        ("edit", edit("src/a.rs"), false),
        ("write", write("b.md"), false),
        // The same file again.
        ("write", write("src/a.rs"), false),
        // Its file is not changed.
        ("edit", edit("c.rs"), true),
    ]
}

/// A message, a response with [`calls`], and one that answers, 130 s after the message.
fn respond(window: &mut Window, message: &str) {
    window.update(Update::Working(true));
    window.event(Event::Sent(message.to_owned()));
    window.event(Event::Thinking("let me think".to_owned()));
    window.event(Event::Text("looking around".to_owned()));
    window.event(Event::Usage(USAGE));
    for (index, (name, input, failed)) in calls().into_iter().enumerate() {
        window.event(Event::Call(call(&index.to_string(), name, &input)));
        window.event(ran("what it said", failed));
    }
    window.now += Duration::from_secs(130);
    window.event(Event::Text("all done".to_owned()));
    window.event(Event::Usage(USAGE));
}

/// [`respond`], after which fi stops.
fn turn(window: &mut Window, message: &str) {
    respond(window, message);
    window.update(Update::Finished);
    window.update(Update::Working(false));
}

/// The entries that [`turn`] stores.
fn stored(message: &str) -> Update {
    let assistant = |parts: &Value| -> Entry {
        let entry = json!({"assistant": {
            "origin": {"provider": "p", "model": "m"},
            "parts": parts,
            "native": null,
            "usage": USAGE,
        }});
        // `native` holds any JSON, which only a parse of the text gives back.
        serde_json::from_str(&entry.to_string()).unwrap()
    };
    let mut parts = vec![json!({"text": "looking around"})];
    let mut results = Vec::new();
    for (index, (name, input, failed)) in calls().into_iter().enumerate() {
        let id = index.to_string();
        parts.push(json!({"call": {"id": id, "name": name, "input": input}}));
        results.push(ToolResult {
            call: CallId::new(&id),
            content: vec![Content::Text("what it said".to_owned())],
            failed,
        });
    }
    let at = |seconds| UNIX_EPOCH + Duration::from_secs(seconds);
    Update::Entries(vec![
        (at(0), Entry::User(vec![Content::Text(message.to_owned())])),
        (at(1), assistant(&Value::Array(parts))),
        (at(2), Entry::Results(results)),
        (at(130), assistant(&json!([{"text": "all done"}]))),
    ])
}

/// The words of the conversation, however it is wrapped.
fn words(window: &mut Window) -> String {
    let rows = window.conversation_rows().join(" ");
    let words: Vec<&str> = rows.split_whitespace().collect();
    words.join(" ")
}

#[test]
fn a_finished_turn_is_its_message_a_line_and_its_last_answer() {
    for width in [80, 30] {
        let mut window = Window::new(width, 60);
        respond(&mut window, "do it");
        let open = words(&mut window);
        assert!(!open.contains(LINE), "{open}");
        for shown in ["let me think", "looking around", "$ ls"] {
            assert!(open.contains(shown), "{shown}: {open}");
        }

        window.update(Update::Finished);
        window.update(Update::Working(false));
        assert_eq!(words(&mut window), format!("do it {LINE} all done"));
    }
}

#[test]
fn a_stored_turn_gives_the_same_rows_as_a_live_one() {
    for width in [80, 30] {
        let mut live = Window::new(width, 60);
        turn(&mut live, "do it");
        let mut resumed = Window::new(width, 60);
        resumed.update(stored("do it"));
        assert_eq!(live.conversation_rows(), resumed.conversation_rows());
    }
}

#[test]
fn the_line_counts_what_is_not_zero() {
    let read = json!({"path": "a"});
    let cases: [(u64, bool, bool, Option<&str>); 7] = [
        (0, false, true, Some("1 call")),
        (100, false, true, Some("1 call, 1 s")),
        (59_000, false, true, Some("1 call, 59 s")),
        (60_000, false, true, Some("1 call, 1 min")),
        (3000, true, false, Some("3 s")),
        (3000, false, false, None),
        (0, true, false, None),
    ];
    for (millis, thinks, calls, line) in cases {
        let mut window = Window::new(80, 40);
        window.update(Update::Working(true));
        window.event(Event::Sent("do it".to_owned()));
        if thinks {
            window.event(Event::Thinking("hmm".to_owned()));
        }
        if calls {
            window.event(Event::Usage(USAGE));
            window.event(Event::Call(call("1", "read", &read)));
            window.event(ran("text", false));
        }
        window.now += Duration::from_millis(millis);
        window.event(Event::Text("done".to_owned()));
        window.event(Event::Usage(USAGE));
        window.update(Update::Finished);
        let shown = words(&mut window);
        match line {
            Some(line) => assert_eq!(shown, format!("do it {line} done"), "{millis}"),
            None if thinks => assert_eq!(shown, "do it hmm done", "{millis}"),
            None => assert_eq!(shown, "do it done", "{millis}"),
        }
    }
}

#[test]
fn a_turn_that_fi_did_not_finish_stays_open() {
    let mut window = Window::new(80, 60);
    respond(&mut window, "do it");
    // An error, a cancel or a limit: the work ends without having finished.
    window.update(Update::Working(false));
    assert!(!words(&mut window).contains(LINE));
    window.update(Update::Working(true));
    window.event(Event::Sent("again".to_owned()));
    assert!(!words(&mut window).contains(LINE));
}

#[test]
fn the_next_message_of_the_same_work_folds_a_turn_that_ended() {
    let mut window = Window::new(80, 60);
    respond(&mut window, "do it");
    window.event(Event::Sent("and this".to_owned()));
    assert_eq!(
        words(&mut window),
        format!("do it {LINE} all done and this")
    );

    // A message that steers comes between calls and their answer: the turn had not ended.
    let mut window = Window::new(80, 60);
    window.update(Update::Working(true));
    window.event(Event::Sent("do it".to_owned()));
    window.event(Event::Usage(USAGE));
    window.event(Event::Call(call("1", "nu", &json!({"command": "ls"}))));
    window.event(ran("a file", false));
    window.event(Event::Sent("and this".to_owned()));
    assert!(words(&mut window).contains("$ ls"));
}

#[test]
fn a_compaction_and_the_next_message_end_a_stored_turn() {
    let Update::Entries(mut entries) = stored("do it") else {
        panic!("not entries");
    };
    let answered = entries.clone();
    // Ends without an answer: it stays open.
    entries.truncate(3);
    entries.extend(answered.clone());
    let mut window = Window::new(80, 80);
    window.update(Update::Entries(entries));
    let shown = words(&mut window);
    assert_eq!(shown.matches("$ ls").count(), 1, "{shown}");
    assert_eq!(shown.matches(LINE).count(), 1, "{shown}");

    let mut entries = answered;
    let compaction = Compaction::View("s".to_owned());
    entries.push((UNIX_EPOCH, Entry::Compaction(compaction)));
    window.update(Update::Entries(entries));
    assert_eq!(
        words(&mut window),
        format!("do it {LINE} all done the conversation was compacted")
    );
}

#[test]
fn control_o_goes_from_folded_to_previews_to_everything() {
    for width in [80, 30] {
        let mut window = Window::new(width, 200);
        window.update(Update::Working(true));
        window.event(Event::Sent("do it".to_owned()));
        window.event(Event::Usage(USAGE));
        window.event(Event::Call(call("1", "nu", &json!({"command": "ls"}))));
        window.event(ran(&numbered(9), false));
        window.event(Event::Text("done".to_owned()));
        window.event(Event::Usage(USAGE));
        window.update(Update::Finished);
        let folded = words(&mut window);
        assert!(!folded.contains("$ ls"), "{folded}");

        window.control('o');
        let previews = words(&mut window);
        assert!(previews.contains("1 call $ ls"), "{previews}");
        assert!(!previews.contains("line 1 "), "{previews}");

        window.control('o');
        let everything = words(&mut window);
        assert!(everything.contains("line 1 "), "{everything}");

        window.control('o');
        assert_eq!(words(&mut window), folded);
    }
}

/// Presses and releases the button on the first row that holds `needle`.
fn click(window: &mut Window, needle: &str) {
    let (x, y) = window.place(needle);
    window.mouse(MouseEventKind::Down(MouseButton::Left), x, y);
    window.mouse(MouseEventKind::Up(MouseButton::Left), x, y);
}

#[test]
fn a_click_on_the_line_opens_and_closes_its_turn() {
    for width in [80, 30] {
        let mut window = Window::new(width, 120);
        turn(&mut window, "first");
        turn(&mut window, "second");
        let folded = words(&mut window);

        click(&mut window, "5 calls");
        let open = words(&mut window);
        assert_eq!(open.matches("$ ls").count(), 1, "{open}");
        click(&mut window, "5 calls");
        assert_eq!(words(&mut window), folded);

        // The empty row above the line, and a row without a line, do nothing.
        let (x, y) = window.place("5 calls");
        for row in [y - 1, y - 2] {
            window.mouse(MouseEventKind::Down(MouseButton::Left), x, row);
            window.mouse(MouseEventKind::Up(MouseButton::Left), x, row);
            assert_eq!(words(&mut window), folded);
        }

        // Released elsewhere without a drag, it is no click.
        window.mouse(MouseEventKind::Down(MouseButton::Left), x, y);
        window.mouse(MouseEventKind::Up(MouseButton::Left), x, y - 2);
        assert_eq!(words(&mut window), folded);

        // Ctrl+O forgets what clicks did.
        click(&mut window, "5 calls");
        window.control('o');
        window.control('o');
        window.control('o');
        assert_eq!(words(&mut window), folded);
    }
}

/// The top row of the conversation.
fn top(window: &mut Window) -> String {
    window.conversation_rows().swap_remove(0)
}

#[test]
fn folding_does_not_move_what_is_read() {
    for width in [80, 30] {
        // What is read is above the turn, which folds.
        let mut window = Window::new(width, 16);
        window.update(Update::Notice(numbered(10)));
        respond(&mut window, "do it");
        window.press(KeyCode::Home, KeyModifiers::CONTROL);
        let read = window.conversation_rows();
        window.update(Update::Finished);
        assert_eq!(top(&mut window), read[0]);
        window.press(KeyCode::End, KeyModifiers::CONTROL);
        assert!(words(&mut window).contains(LINE));

        // What is read is in the work, which stays open.
        let mut window = Window::new(width, 16);
        respond(&mut window, "do it");
        window.press(KeyCode::PageUp, KeyModifiers::NONE);
        let read = window.conversation_rows();
        window.update(Update::Finished);
        assert_eq!(window.conversation_rows()[1..], read[1..]);

        // Folding it would leave the window short: it stays open.
        let mut window = Window::new(width, 16);
        window.update(Update::Notice(numbered(10)));
        respond(&mut window, "do it");
        window.press(KeyCode::Home, KeyModifiers::CONTROL);
        window.press(KeyCode::Down, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
        let read = window.conversation_rows();
        assert!(read[..3].join(" ").contains("do it"), "{read:?}");
        window.update(Update::Finished);
        // Only the line came, below the message.
        assert_eq!(top(&mut window), read[0]);
        let open = words(&mut window);
        assert!(open.contains("let me think"), "{open}");
    }
}

/// Opens the search and types `query`.
fn search(window: &mut Window, query: &str) {
    window.press(
        KeyCode::Char('f'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );
    window.write(query);
}

#[test]
fn a_search_finds_what_is_folded_and_opens_it() {
    for width in [80, 30] {
        let mut window = Window::new(width, 16);
        turn(&mut window, "do it");
        window.update(Update::Notice(numbered(20)));
        search(&mut window, "looking");
        assert!(words(&mut window).contains("looking around"));
        // It stays open, as it is on screen.
        window.key(KeyCode::Esc);
        assert!(words(&mut window).contains("looking around"));

        // Found at the end of the conversation, it folds again.
        let mut window = Window::new(width, 60);
        turn(&mut window, "do it");
        search(&mut window, "looking");
        assert!(words(&mut window).contains("looking around"));
        window.key(KeyCode::Esc);
        assert_eq!(words(&mut window), format!("do it {LINE} all done"));
    }
}
