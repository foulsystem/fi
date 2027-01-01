// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tests of what a session holds, to look at.

use std::time::SystemTime;

use fi_core::{
    Call, CallId, Compaction, Content, Effort, Entry, Origin, Part, Preamble, ProviderId,
    ToolResult, ToolSpec, Usage,
};
use fi_nu::{TABLE_BYTES, TableError};
use fi_store::{Record, estimated_tokens};
use serde_json::value::RawValue;

use super::{Filled, Share, filled, named, tables};
use crate::{compact::stored, scratch::Scratch};

/// Far more than any of these sessions has.
const LIMIT: u64 = 100_000;

fn raw(json: &str) -> Box<RawValue> {
    RawValue::from_string(json.to_owned()).unwrap()
}

fn records(entries: Vec<Entry>) -> Vec<Record> {
    (1..)
        .zip(entries)
        .map(|(id, entry)| Record {
            id,
            parent: None,
            created_at: SystemTime::UNIX_EPOCH,
            entry,
        })
        .collect()
}

/// A text of `bytes` bytes.
fn text(bytes: usize) -> Content {
    Content::Text("x".repeat(bytes))
}

fn call(id: &str, name: &str, input: &str) -> Part {
    Part::Call(Call {
        id: CallId::new(id),
        name: name.to_owned(),
        input: raw(input),
    })
}

fn nu(id: &str, command: &str) -> Part {
    call(id, "nu", &format!(r#"{{"command":"{command}"}}"#))
}

fn read(id: &str) -> Part {
    call(id, "read", r#"{"path":"a.txt"}"#)
}

/// A response after which the context has `context` tokens.
fn assistant(parts: Vec<Part>, context: u64) -> Entry {
    Entry::Assistant {
        origin: Origin {
            provider: ProviderId::new("script"),
            model: "m".to_owned(),
        },
        parts,
        native: raw("{}"),
        usage: Usage {
            output: context,
            ..Usage::default()
        },
    }
}

fn result(call: &str, content: Vec<Content>, failed: bool) -> ToolResult {
    ToolResult {
        call: CallId::new(call),
        content,
        failed,
    }
}

#[expect(
    clippy::default_trait_access,
    reason = "fi-runtime does not depend on uuid"
)]
fn filled_with(system: &str, tools: &[ToolSpec], history: &[Record]) -> Filled {
    let preamble = Preamble {
        session: Default::default(),
        system,
        tools,
    };
    filled(preamble, history, &[], LIMIT)
}

fn share(name: &str, tokens: u64, entries: usize) -> Share {
    Share {
        name: name.to_owned(),
        tokens,
        entries,
    }
}

/// The row named `name`.
fn row<'a>(filled: &'a Filled, name: &str) -> &'a Share {
    filled.rows.iter().find(|row| row.name == name).unwrap()
}

#[test]
fn each_thing_in_the_context_has_a_row_and_the_largest_comes_first() {
    let nu_spec = ToolSpec {
        name: "nu".to_owned(),
        description: "d".repeat(108),
        input: raw("{}"),
        deferred: false,
    };
    // Not in the context, so not in the row.
    let deferred = ToolSpec {
        description: "d".repeat(1_080),
        deferred: true,
        ..nu_spec.clone()
    };
    let tools = [nu_spec, deferred];
    let media = Content::Media {
        mime: "image/png".to_owned(),
        data: "A".repeat(5_000),
    };
    let history = records(vec![
        Entry::User(vec![text(500), media, text(60)]),
        assistant(
            vec![
                Part::Text("a".repeat(100)),
                nu("1", "rtk cargo test --all"),
                read("2"),
                read("3"),
            ],
            0,
        ),
        Entry::Results(vec![
            result("1", vec![text(1_120)], false),
            result("2", vec![text(56)], false),
            result("3", vec![text(56)], true),
        ]),
        Entry::Effort(Effort::Low),
        assistant(vec![nu("4", "^cargo test"), read("5")], 0),
        Entry::Results(vec![
            result("4", vec![text(112)], false),
            result("5", vec![text(56)], false),
            result("unknown", vec![text(28)], false),
        ]),
    ]);

    let filled = filled_with(&"s".repeat(56), &tools, &history);

    let answers = 100
        + "nu".len()
        + r#"{"command":"rtk cargo test --all"}"#.len()
        + 2 * ("read".len() + r#"{"path":"a.txt"}"#.len());
    let more = "nu".len()
        + r#"{"command":"^cargo test"}"#.len()
        + "read".len()
        + r#"{"path":"a.txt"}"#.len();
    assert_eq!(
        filled.rows,
        [
            share("nu: cargo test", 500 + 50, 2),
            share("your messages", 250, 1),
            share(
                "answers",
                estimated_tokens(answers) + estimated_tokens(more),
                2
            ),
            share("read a.txt", 3 * 25, 2),
            share("tools", 50, 0),
            share("system prompt", 25, 0),
            share("results", 13, 1),
        ]
    );
    assert_eq!(
        filled.compaction,
        Some(estimated_tokens(stored(&history, &[], LIMIT).len()))
    );
}

#[test]
fn what_the_last_response_counted_is_shared_among_what_it_had() {
    let history = records(vec![
        Entry::User(vec![text(56)]),
        assistant(vec![Part::Text("a".repeat(112))], 300),
        Entry::User(vec![text(56)]),
    ]);

    let filled = filled_with(&"s".repeat(56), &[], &history);

    // Estimated at 100 up to the response, counted as 300: what follows grows as much.
    assert_eq!(
        filled.rows,
        [
            share("your messages", 150, 2),
            share("answers", 150, 1),
            share("system prompt", 75, 0),
            share("tools", 0, 0),
        ]
    );
}

#[test]
fn rounding_loses_no_token() {
    // Three pieces of one token each.
    let history = records(vec![
        Entry::User(vec![text(2)]),
        assistant(vec![Part::Text("aa".to_owned())], 10),
    ]);

    let filled = filled_with("ss", &[], &history);

    assert_eq!(row(&filled, "system prompt").tokens, 3);
    assert_eq!(row(&filled, "your messages").tokens, 3);
    assert_eq!(row(&filled, "answers").tokens, 4);
}

#[test]
fn nothing_is_compacted_before_a_response() {
    let history = records(vec![Entry::User(vec![text(56)])]);

    let filled = filled_with("", &[], &history);

    assert_eq!(filled.compaction, None);
    assert_eq!(row(&filled, "your messages").tokens, 25);
}

#[test]
fn only_what_follows_the_last_compaction_fills_the_context() {
    let native = Compaction::Native {
        origin: Origin {
            provider: ProviderId::new("script"),
            model: "m".to_owned(),
        },
        native: raw(&format!(r#""{}""#, "n".repeat(110))),
    };
    for (compaction, tokens) in [(Compaction::View("v".repeat(56)), 25), (native, 50)] {
        let history = records(vec![
            Entry::User(vec![text(560)]),
            Entry::Compaction(compaction),
        ]);

        let filled = filled_with("", &[], &history);

        assert_eq!(row(&filled, "compacted"), &share("compacted", tokens, 1));
        assert_eq!(filled.rows.len(), 3, "{filled:?}");
    }
}

#[test]
fn a_result_is_named_by_what_was_run() {
    for (command, name) in [
        ("ls", "nu: ls"),
        ("ls | length", "nu: ls"),
        ("  ^git   log -1", "nu: git log"),
        ("rtk ^ls src", "nu: ls src"),
        ("^ ls", "nu: ls"),
        ("rtk", "nu: "),
    ] {
        let input = format!(r#"{{"command":"{command}"}}"#);
        assert_eq!(named("nu", &input), name, "{command}");
    }
    let edit = r#"{"path":"a.rs","edits":[]}"#;
    assert_eq!(named("edit", edit), "edit a.rs");
    let write = r#"{"path":"b.rs","content":""}"#;
    assert_eq!(named("write", write), "write b.rs");
    assert_eq!(named("nu", "{}"), "nu");
    assert_eq!(named("search", "{}"), "search");
}

/// The first column of each table found, in order.
fn columns(history: Vec<Entry>, directory: &Scratch) -> Vec<String> {
    tables(&records(history), directory.root())
        .unwrap()
        .into_iter()
        .map(|found| found.table.columns.concat())
        .collect()
}

/// A response that runs `nu` once for each of `results`, and what each gave.
fn ran(results: Vec<(String, bool)>) -> [Entry; 2] {
    let calls = (0..results.len())
        .map(|at| nu(&at.to_string(), "ls"))
        .collect();
    let results = results
        .into_iter()
        .enumerate()
        .map(|(at, (sent, failed))| result(&at.to_string(), vec![Content::Text(sent)], failed))
        .collect();
    [assistant(calls, 0), Entry::Results(results)]
}

/// What is sent of an output that is all in the file at `path`.
fn cut(path: &std::path::Path) -> String {
    format!(
        "[[\n[… 7 bytes left out, all of it is in {} …]\n]]",
        path.display()
    )
}

#[test]
fn the_results_of_nu_that_are_tables_are_found_in_their_order() {
    let scratch = Scratch::new("tables");
    let new_shell = "new shell in /w: earlier variables, definitions and cd are gone\n[{b: 1}]";
    let mut history = ran(vec![("[{old: 1}]".to_owned(), false)]).to_vec();
    history.push(Entry::Compaction(Compaction::View("v".to_owned())));
    history.extend(ran(vec![
        ("[{a: 1}]".to_owned(), false),
        ("[{failed: 1}]".to_owned(), true),
        ("no table".to_owned(), false),
    ]));
    history.extend(ran(vec![
        (new_shell.to_owned(), false),
        ("[{c: 1}]".to_owned(), false),
    ]));
    history.push(assistant(vec![read("r")], 0));
    history.push(Entry::Results(vec![result(
        "r",
        vec![Content::Text("[{read: 1}]".to_owned())],
        false,
    )]));

    assert_eq!(columns(history.clone(), &scratch), ["a", "b", "c"]);
    let found = tables(&records(history), scratch.root()).unwrap();
    assert_eq!(found.first().unwrap().command, "ls");
}

#[test]
fn a_cut_result_is_read_from_a_file_of_the_session_and_no_other() {
    let scratch = Scratch::new("tables-cut");
    scratch.directory("session/inner");
    scratch.write("session/whole.txt", "[{whole: 1}]\n");
    scratch.write("outside.txt", "[{outside: 1}]");
    scratch.link("session/link.txt", "outside.txt");
    let directory = scratch.path("session");
    let history = ran([
        "session/whole.txt",
        "outside.txt",
        "session/link.txt",
        "session/inner",
        "session/gone.txt",
    ]
    .map(|name| (cut(&scratch.path(name)), false))
    .to_vec());

    let found = tables(&records(history.to_vec()), &directory).unwrap();

    let columns: Vec<&String> = found
        .iter()
        .flat_map(|found| &found.table.columns)
        .collect();
    assert_eq!(columns, ["whole"]);
}

#[test]
fn only_a_last_table_that_is_too_large_is_an_error() {
    let scratch = Scratch::new("tables-large");
    let sized = |bytes: usize| format!("[{{a: \"{}\"}}]", "x".repeat(bytes - 9));
    scratch.write("largest.txt", format!("{}\n", sized(TABLE_BYTES)));
    scratch.write("larger.txt", format!("{}\n", sized(TABLE_BYTES + 1)));
    let small = ("[{b: 1}]".to_owned(), false);
    let largest = (cut(&scratch.path("largest.txt")), false);
    let larger = (cut(&scratch.path("larger.txt")), false);

    let history = ran(vec![small.clone(), largest]).to_vec();
    assert_eq!(columns(history, &scratch), ["b", "a"]);

    let history = ran(vec![larger.clone(), small.clone()]).to_vec();
    assert_eq!(columns(history, &scratch), ["b"]);

    let history = records(ran(vec![small, larger]).to_vec());
    assert!(matches!(
        tables(&history, scratch.root()),
        Err(TableError::Bytes)
    ));
}
