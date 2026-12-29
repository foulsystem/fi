// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What is stored beside an entry: the title, the search, the estimate and the project.

use std::path::Path;

use diesel::{
    RunQueryDsl as _,
    connection::SimpleConnection as _,
    dsl::sql,
    sql_query,
    sql_types::{BigInt, Text},
};
use fi_core::{
    Call, CallId, Compaction, Content, Effort, Entry, Journal as _, Origin, Part, ProviderId,
    ToolResult, Usage,
};

use super::{Places, Scratch, Session, append, raw, text};

/// The values that `query` selects, in the column `value`.
pub(super) fn texts(scratch: &Scratch, query: &str) -> Vec<String> {
    #[derive(diesel::QueryableByName)]
    struct Row {
        #[diesel(sql_type = Text)]
        value: String,
    }
    sql_query(query)
        .load::<Row>(&mut scratch.database())
        .unwrap()
        .into_iter()
        .map(|row| row.value)
        .collect()
}

fn answer(parts: Vec<Part>) -> Entry {
    Entry::Assistant {
        origin: Origin {
            provider: ProviderId::new("p"),
            model: "m".to_owned(),
        },
        parts,
        native: raw("{}"),
        usage: Usage::default(),
    }
}

fn title(scratch: &Scratch, session: &Session) -> String {
    let id = session.id();
    let query = format!("select coalesce(title, '-') as value from session where id = {id}");
    texts(scratch, &query).concat()
}

#[test]
fn the_title_is_the_start_of_the_first_message_of_the_user() {
    let scratch = Scratch::new("title");
    let mut session = scratch.session();
    session.append(&Entry::Effort(Effort::Low)).unwrap();
    session.append(&answer(Vec::new())).unwrap();
    assert_eq!(title(&scratch, &session), "-");

    let line = format!("\u{1b}a\tb{}", "é".repeat(100));
    session
        .append(&Entry::User(vec![
            Content::Text(format!("{line}\r\nsecond line")),
            Content::Text("a note".to_owned()),
        ]))
        .unwrap();
    append(&mut session, &["later"]);

    assert_eq!(title(&scratch, &session), format!("ab{}", "é".repeat(78)));
}

#[test]
fn the_title_is_the_first_line_that_is_not_blank() {
    let scratch = Scratch::new("blank-title");
    let mut session = scratch.session();
    // Nothing but blanks and control characters.
    append(&mut session, &["", " \n\t\n \u{1b} "]);
    assert_eq!(title(&scratch, &session), "-");

    let cut = format!("\n \n  {} b\nbelow", "a".repeat(79));
    append(&mut session, &[&cut, "later"]);
    assert_eq!(title(&scratch, &session), "a".repeat(79));
}

#[test]
fn the_search_finds_what_the_user_and_the_model_wrote() {
    let scratch = Scratch::new("search");
    let mut session = scratch.session();
    let entries = [
        Entry::User(vec![
            Content::Media {
                mime: "image/png".to_owned(),
                data: "bWVkaWE=".to_owned(),
            },
            Content::Text("Été asked".to_owned()),
            Content::Text("noted".to_owned()),
        ]),
        answer(vec![
            Part::Text("first answered".to_owned()),
            Part::Call(Call {
                id: CallId::new("c"),
                name: "nu".to_owned(),
                input: raw(r#"{"command":"called"}"#),
            }),
            Part::Text("second answered".to_owned()),
        ]),
        Entry::Results(vec![ToolResult {
            call: CallId::new("c"),
            content: vec![Content::Text("returned".to_owned())],
            failed: false,
        }]),
        Entry::Compaction(Compaction::View("viewed".to_owned())),
    ];
    for entry in &entries {
        session.append(entry).unwrap();
    }
    let found = |word: &str| -> Vec<i64> {
        sql::<BigInt>("select rowid from search where search match ")
            .bind::<Text, _>(word)
            .load(&mut scratch.database())
            .unwrap()
    };

    assert_eq!(found("ete"), [1]);
    assert_eq!(found("asked"), [1]);
    assert_eq!(found("first"), [2]);
    assert_eq!(found("second"), [2]);
    for unsearched in ["noted", "called", "returned", "viewed"] {
        assert_eq!(found(unsearched), [0_i64; 0], "{unsearched}");
    }
}

#[test]
fn the_size_of_an_entry_is_estimated_from_its_bytes() {
    let scratch = Scratch::new("estimate");
    let mut session = scratch.session();
    let call = |input: &str| {
        Part::Call(Call {
            id: CallId::new("c"),
            name: "nu".to_owned(),
            input: raw(input),
        })
    };
    let result = |content: Vec<Content>| ToolResult {
        call: CallId::new("c"),
        content,
        failed: false,
    };
    let media = || Content::Media {
        mime: "image/png".to_owned(),
        data: "aGk=".to_owned(),
    };
    let bytes = |count: usize| Content::Text("x".repeat(count));
    let origin = Origin {
        provider: ProviderId::new("p"),
        model: "m".to_owned(),
    };
    let entries = [
        // 2.24 bytes are a token.
        text(&"x".repeat(56)),
        text(&"x".repeat(57)),
        Entry::User(vec![bytes(56), bytes(56)]),
        // 56 of text, 2 of name and 54 of input.
        answer(vec![
            Part::Text("x".repeat(56)),
            call(&format!(r#"{{"a":"{}"}}"#, "x".repeat(46))),
        ]),
        Entry::Results(vec![result(vec![bytes(56)]), result(vec![bytes(112)])]),
        Entry::Compaction(Compaction::View("x".repeat(224))),
        Entry::Compaction(Compaction::Native {
            origin,
            native: raw(&format!(r#""{}""#, "x".repeat(110))),
        }),
        Entry::User(vec![bytes(56), media()]),
        Entry::Results(vec![result(vec![bytes(56)]), result(vec![media()])]),
        Entry::Effort(Effort::Low),
    ];
    for entry in &entries {
        session.append(entry).unwrap();
    }

    let stored = texts(
        &scratch,
        "select coalesce(estimated_message_tokens || ' by ' || estimator, '-') as value \
         from entry order by id",
    );
    assert_eq!(
        stored,
        [
            "25 by 1", "26 by 1", "50 by 1", "50 by 1", "75 by 1", "100 by 1", "50 by 1", "-", "-",
            "-"
        ]
    );
}

#[test]
fn a_session_is_in_the_project_of_its_directory() {
    let scratch = Scratch::new("project");
    let create = |cwd: &str| {
        let store = scratch.store();
        let session = store.create(Path::new(cwd), "system", &[], &Places::default());
        drop(session.unwrap());
    };
    create("/work/app");
    scratch
        .database()
        .batch_execute("update project_location set first_seen = 1, last_seen = 1")
        .unwrap();
    create("/work/other");
    create("/work/app");
    create("/");

    let projects = texts(
        &scratch,
        "select s.id || ' ' || p.id || ' ' || p.name || ' ' || l.value as value from session s \
         join project p on p.id = s.project join project_location l on l.project = p.id \
         order by s.id",
    );
    assert_eq!(
        projects,
        [
            "1 1 app /work/app",
            "2 2 other /work/other",
            "3 1 app /work/app",
            "4 3 / /"
        ]
    );
    let seen = texts(
        &scratch,
        "select (l.first_seen = 1) || ' ' || (l.last_seen = s.created_at) as value \
         from project_location l join session s on s.id = 3 where l.value = '/work/app'",
    );
    assert_eq!(seen, ["1 1"]);
    let fi = texts(&scratch, "select distinct fi_version as value from session");
    assert_eq!(fi, [env!("CARGO_PKG_VERSION")]);
}
