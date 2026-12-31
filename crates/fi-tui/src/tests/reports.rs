// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the children of a session say, and how many work.

use std::time::{Duration, UNIX_EPOCH};

use crossterm::event::{MouseButton, MouseEventKind};
use fi_core::{CallId, Content, Ended, Entry, Event, Report, ToolResult, Usage};
use serde_json::{Value, json};

use super::{Window, call, numbered, ran, untimed};
use crate::{Footer, Update};

fn report(ended: Ended, text: String) -> Report {
    Report {
        session: 2,
        entry: 9,
        task: "look".to_owned(),
        ended,
        text,
    }
}

/// The rows with text of the conversation.
fn rows(window: &mut Window) -> Vec<String> {
    let rows = window.conversation_rows().into_iter();
    rows.map(|row| row.trim().to_owned())
        .filter(|row| !row.is_empty())
        .collect()
}

fn click(window: &mut Window, needle: &str) {
    let (x, y) = window.place(needle);
    window.mouse(MouseEventKind::Down(MouseButton::Left), x, y);
    window.mouse(MouseEventKind::Up(MouseButton::Left), x, y);
}

#[test]
fn a_report_is_one_line_until_it_is_opened() {
    let folded = "report of session 2, done: look (12 lines, ctrl+o to expand)";
    let mut window = Window::new(80, 40);
    window.update(untimed(vec![Entry::Report(report(
        Ended::Done,
        numbered(12),
    ))]));
    assert_eq!(rows(&mut window), [folded]);

    click(&mut window, "report of");
    let open = rows(&mut window);
    assert_eq!(open.len(), 13, "{open:?}");
    assert_eq!(open[0], "report of session 2, done: look");
    assert_eq!(open[12], "line 12");
    click(&mut window, "report of");
    assert_eq!(rows(&mut window), [folded]);

    window.control('o');
    let start = rows(&mut window);
    assert_eq!(start[10], "line 10");
    let rest = "... (2 more lines, 12 total, ctrl+o to expand)";
    assert_eq!(start[11..], [rest]);
    window.control('o');
    assert_eq!(rows(&mut window), open);
}

#[test]
fn a_report_says_how_long_it_is_if_it_says_anything() {
    for (text, line) in [
        ("", "report of session 2, stopped: look"),
        (
            "Found.\n",
            "report of session 2, stopped: look (1 line, ctrl+o to expand)",
        ),
    ] {
        let mut window = Window::new(80, 40);
        window.event(Event::Report(report(Ended::Stopped, text.to_owned())));
        assert_eq!(rows(&mut window), [line]);
        click(&mut window, "report of");
        assert_eq!(rows(&mut window)[0], "report of session 2, stopped: look");
    }
}

#[test]
fn a_report_has_the_colour_of_a_call_that_ended_the_same_way() {
    let colour = |event| {
        let mut window = Window::new(80, 40);
        window.event(Event::Call(call("1", "nu", &json!({ "command": "ls" }))));
        window.event(event);
        let needle = if window.text().contains("report of") {
            "report of"
        } else {
            "$ ls"
        };
        let at = window.place(needle);
        window.terminal.backend().buffer()[at].bg
    };
    let told = |ended| colour(Event::Report(report(ended, String::new())));
    let [done, failed] = [false, true].map(|failed| colour(ran("", failed)));
    assert_ne!(done, failed);
    assert_eq!([Ended::Done, Ended::Stopped].map(told), [done, done]);
    let failures = [Ended::Failed("boom".to_owned()), Ended::Interrupted];
    assert_eq!(failures.map(told), [failed, failed]);
}

#[test]
fn a_report_starts_a_turn_unless_one_works() {
    let usage = || Event::Usage(Usage::default());
    let works = |window: &mut Window| {
        window.event(usage());
        window.event(Event::Call(call("1", "nu", &json!({ "command": "ls" }))));
        window.event(ran("a file", false));
    };
    let ends = |window: &mut Window| {
        window.now += Duration::from_secs(3);
        window.event(Event::Text("all done".to_owned()));
        window.event(usage());
        window.update(Update::Finished);
        window.update(Update::Working(false));
    };
    let told = || Event::Report(report(Ended::Done, String::new()));
    let line = "report of session 2, done: look";

    let mut window = Window::new(80, 40);
    window.update(Update::Working(true));
    window.event(told());
    works(&mut window);
    ends(&mut window);
    assert_eq!(rows(&mut window), [line, "1 call, 3 s", "all done"]);

    let mut window = Window::new(80, 40);
    window.update(Update::Working(true));
    window.event(Event::Sent("go".to_owned()));
    works(&mut window);
    window.event(told());
    ends(&mut window);
    assert_eq!(rows(&mut window), ["go", "1 call, 3 s", "all done"]);
    window.control('o');
    assert!(rows(&mut window).contains(&line.to_owned()));
}

#[test]
fn a_stored_turn_lasts_from_the_report_that_started_it() {
    let answer = |parts: &Value| -> Entry {
        let entry = json!({"assistant": {
            "origin": {"provider": "p", "model": "m"},
            "parts": parts,
            "native": null,
            "usage": Usage::default(),
        }});
        // `native` holds any JSON, which only a parse of the text gives back.
        serde_json::from_str(&entry.to_string()).unwrap()
    };
    let calls = answer(&json!([{"call": {"id": "1", "name": "nu", "input": {"command": "ls"}}}]));
    let results = Entry::Results(vec![ToolResult {
        call: CallId::new("1"),
        content: Vec::new(),
        failed: false,
    }]);
    let entries = [
        (0, Entry::User(vec![Content::Text("go".to_owned())])),
        (2, answer(&json!([{"text": "I wait."}]))),
        (50, Entry::Report(report(Ended::Done, String::new()))),
        (51, calls),
        (52, results),
        (53, answer(&json!([{"text": "all done"}]))),
    ];
    let entries = entries.map(|(at, entry)| (UNIX_EPOCH + Duration::from_secs(at), entry));
    let mut window = Window::new(80, 40);
    window.update(Update::Entries(entries.into()));
    let shown = rows(&mut window);
    assert_eq!(shown[shown.len() - 2..], ["1 call, 3 s", "all done"]);
}

#[test]
fn the_footer_counts_the_agents_that_work() {
    for (children, shown) in [
        (None, None),
        (Some(0), None),
        (Some(1), Some("1 agent ")),
        (Some(3), Some("3 agents ")),
    ] {
        let mut window = Window::new(80, 24);
        window.update(Update::Footer(Footer {
            children,
            ..Footer::default()
        }));
        let text = window.text();
        match shown {
            Some(shown) => assert!(text.contains(shown), "{text}"),
            None => assert!(!text.contains("agent"), "{text}"),
        }
    }
}
