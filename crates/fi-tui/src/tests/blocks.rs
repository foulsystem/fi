// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The blocks of the conversation.

use std::time::Duration;

use fi_core::{CallId, Content, Entry, Event, Usage};
use ratatui::style::{Color, Modifier};
use serde_json::json;

use super::{Window, call, conversation, numbered, ran, untimed};
use crate::{Update, theme};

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

        // Previews of all turns, then everything.
        window.control('o');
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
        fast: false,
    };
    live.event(Event::Usage(usage));
    let input = json!({"command": "ls"});
    live.event(Event::Call(call("1", "nu", &input.clone())));
    live.event(ran("a file", false));

    let mut stored = Window::new(60, 60);
    let assistant = json!({"assistant": {
        "origin": {"provider": "p", "model": "m"},
        "parts": [
            {"text": "an answer"},
            {"call": {"id": "1", "name": "nu", "input": input}},
        ],
        "native": null,
        "usage": usage,
    }});
    // `native` holds any JSON, which only a parse of the text gives back.
    let assistant: Entry = serde_json::from_str(&assistant.to_string()).unwrap();
    stored.update(untimed(vec![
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
fn the_pieces_of_a_response_make_one_block() {
    let mut window = Window::new(40, 20);
    for piece in ["one ", "two"] {
        window.event(Event::Thinking(piece.to_owned()));
    }
    for piece in ["three ", "four"] {
        window.event(Event::Text(piece.to_owned()));
    }
    let rows = window.conversation_rows();
    assert_eq!(rows[..4], ["", " one two", "", " three four"]);
}

#[test]
fn the_usage_ends_a_response() {
    let mut window = Window::new(60, 20);
    window.event(Event::Text("kept".to_owned()));
    window.event(Event::Usage(Usage::default()));
    window.event(Event::Text("lost".to_owned()));
    let rows = window.conversation_rows();
    assert_eq!(rows[..4], ["", " kept", "", " lost"]);
    window.event(Event::Retry {
        reason: "overloaded".to_owned(),
        wait: Duration::from_millis(1500),
    });
    let rows = window.conversation_rows();
    let shown = ["", " kept", "", " overloaded; trying again in 2 s", ""];
    assert_eq!(rows[..5], shown);
}

#[test]
fn a_call_without_a_result_has_failed_once_the_work_ends() {
    let mut window = Window::new(40, 20);
    window.update(Update::Working(true));
    window.event(Event::Call(call("1", "nu", &json!({"command": "ls"}))));
    assert!(window.text().contains("Elapsed 0s"));
    window.now += Duration::from_secs(3);
    assert!(window.text().contains("Elapsed 3s"));
    window.update(Update::Working(false));
    assert!(window.text().contains("Took 3.0s"));
    let (column, row) = window.place("$ ls");
    let cell = &window.terminal.backend().buffer()[(column, row)];
    assert_eq!(cell.bg, theme::TOOL_ERROR_BG);
}

#[test]
fn stored_entries_replace_what_is_shown() {
    let mut window = Window::new(40, 20);
    window.event(Event::Sent("old".to_owned()));
    window.update(untimed(vec![Entry::User(vec![Content::Text(
        "new".to_owned(),
    )])]));
    let text = window.text();
    assert!(text.contains("new") && !text.contains("old"), "{text}");
}

#[test]
fn a_command_shows_the_end_of_its_output_in_a_block() {
    let mut window = Window::new(60, 30);
    let input = json!({"command": "ls", "timeout_secs": 5_u8});
    window.event(Event::Call(call("1", "nu", &input)));
    window.now += Duration::from_millis(1500);
    window.event(ran(&numbered(9), false));
    let rows = window.conversation_rows();
    assert_eq!(
        rows[..14],
        [
            "",
            "",
            " $ ls (timeout 5s)",
            "",
            " ... (4 earlier lines, ctrl+o to expand)",
            " line 5",
            " line 6",
            " line 7",
            " line 8",
            " line 9",
            "",
            " Took 1.5s",
            "",
            "",
        ]
    );
    let (column, row) = window.place("(timeout");
    let cell = &window.terminal.backend().buffer()[(column, row)];
    assert_eq!(cell.fg, theme::MUTED);
}

#[test]
fn only_output_that_does_not_fit_is_cut() {
    for (lines, note) in [(5, false), (6, true)] {
        let mut window = Window::new(60, 30);
        window.event(Event::Call(call("1", "nu", &json!({"command": "ls"}))));
        window.event(ran(&numbered(lines), false));
        assert_eq!(window.text().contains("ctrl+o"), note, "{lines}");
    }
    for (lines, note) in [
        (10, None),
        (12, Some("... (2 more lines, 12 total, ctrl+o to expand)")),
    ] {
        let mut window = Window::new(60, 30);
        let input = json!({"path": "a", "content": numbered(lines)});
        window.event(Event::Call(call("1", "write", &input)));
        let text = window.text();
        match note {
            Some(note) => assert!(text.contains(note), "{text}"),
            None => assert!(!text.contains("ctrl+o"), "{text}"),
        }
    }
}

#[test]
fn a_failed_read_shows_why() {
    let mut window = Window::new(40, 20);
    window.event(Event::Call(call("1", "read", &json!({"path": "a.rs"}))));
    window.event(ran("no such file", true));
    let rows = window.conversation_rows();
    assert_eq!(rows[..6], ["", "", " read a.rs", "", " no such file", ""]);
}

#[test]
fn a_read_of_a_part_says_which_lines() {
    for (input, title) in [
        (json!({"path": "a.rs", "offset": 3_u8}), " read a.rs:3"),
        (json!({"path": "a.rs", "limit": 4_u8}), " read a.rs:1-4"),
        (
            json!({"path": "a.rs", "offset": 3_u8, "limit": 4_u8}),
            " read a.rs:3-6",
        ),
    ] {
        let mut window = Window::new(40, 20);
        window.event(Event::Call(call("1", "read", &input)));
        assert!(window.conversation_rows().iter().any(|row| row == title));
    }
}

#[test]
fn a_call_that_loads_a_skill_or_instructions_says_so() {
    let read = |path: &str| ("read", json!({ "path": path }));
    let nu = |command: &str| ("nu", json!({ "command": command }));
    for ((tool, input), title) in [
        (read("/s/git-commit/SKILL.md"), " [skill] git-commit"),
        (
            ("read", json!({"path": "s/git/SKILL.md", "offset": 3_u8})),
            " [skill] git:3",
        ),
        // Without a directory it has no name.
        (read("SKILL.md"), " read SKILL.md"),
        (read("a/AGENTS.md"), " [context] a/AGENTS.md"),
        (read("CLAUDE.md"), " [context] CLAUDE.md"),
        (read("MY-AGENTS.md"), " read MY-AGENTS.md"),
        (
            nu("open 'a b/x/SKILL.md'"),
            " [skill] x $ open 'a b/x/SKILL.md'",
        ),
        (
            nu("cat x/SKILL.md y/SKILL.md x/SKILL.md"),
            " [skill] x [skill] y $ cat x/SKILL.md y/SKILL.md x/SKILL.md",
        ),
        (
            nu("ls */SKILL.md $d/SKILL.md /SKILL.md"),
            " $ ls */SKILL.md $d/SKILL.md /SKILL.md",
        ),
    ] {
        let mut live = Window::new(80, 20);
        live.event(Event::Call(call("1", tool, &input)));
        let assistant = json!({"assistant": {
            "origin": {"provider": "p", "model": "m"},
            "parts": [{"call": {"id": "1", "name": tool, "input": input}}],
            "native": null,
            "usage": Usage::default(),
        }});
        let assistant: Entry = serde_json::from_str(&assistant.to_string()).unwrap();
        let mut stored = Window::new(80, 20);
        stored.update(untimed(vec![assistant]));
        for window in [&mut live, &mut stored] {
            let rows = window.conversation_rows();
            assert!(rows.iter().any(|row| row == title), "{title}\n{rows:#?}");
        }
    }
}

#[test]
fn an_edit_shows_its_lines_in_their_colours() {
    let mut window = Window::new(40, 20);
    let input = json!({"path": "a", "edits": [{"old": "keep\na\nb\n", "new": "keep\nc\nd\n"}]});
    window.event(Event::Call(call("1", "edit", &input)));
    let rows = window.conversation_rows();
    assert_eq!(
        rows[..10],
        [
            "", "", " edit a", "", "   keep", " - a", " - b", " + c", " + d", ""
        ]
    );
    let buffer = window.terminal.backend().buffer();
    let colours: Vec<Color> = (4..9).map(|row| buffer[(3, row)].fg).collect();
    let [context, removed, added] = [theme::DIFF_CONTEXT, theme::DIFF_REMOVED, theme::DIFF_ADDED];
    assert_eq!(colours, [context, removed, removed, added, added]);
}

#[test]
fn a_change_of_indentation_marks_nothing() {
    let mut window = Window::new(40, 20);
    let input = json!({"path": "a", "edits": [{"old": "let x;", "new": "    let x;"}]});
    window.event(Event::Call(call("1", "edit", &input)));
    let marked = window.marks(|cell| cell.modifier.contains(Modifier::REVERSED));
    assert!(marked.iter().all(String::is_empty), "{marked:#?}");
}

#[test]
fn urls_are_coloured_in_every_kind_of_block() {
    let mut window = Window::new(60, 30);
    window.update(Update::Notice("see https://a.b/1.".to_owned()));
    window.event(Event::Sent("see https://a.b/2.".to_owned()));
    window.event(Event::Text("see https://a.b/3.".to_owned()));
    window.event(Event::Call(call("1", "nu", &json!({"command": "ls"}))));
    window.event(ran("see https://a.b/4.", false));
    let coloured = window.marks(|cell| cell.fg == theme::MD_LINK);
    let coloured: Vec<&str> = coloured
        .iter()
        .map(|row| &**row)
        .filter(|row| !row.is_empty())
        .collect();
    assert_eq!(coloured, [".....#############"; 4]);
}
