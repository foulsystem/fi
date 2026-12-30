// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The search of all sessions.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fi_core::{
    CallId, Compaction, Content, Entry, Foreign, Origin, Part, ProviderId, ToolResult, Usage,
};

use super::{Places, Scratch, raw, text};
use crate::{Ending, Hit, Search, Source, StoreError};

/// Noon of a day, so that it is that day in the time zone of the test.
const JANUARY: u64 = 1_767_355_200;
/// Noon of 2026-03-01.
const MARCH: u64 = 1_772_366_400;

/// Imports a session of `entries`, each written at the second it comes with.
fn import(scratch: &Scratch, id: &str, cwd: &str, entries: &[(u64, Entry)]) -> i64 {
    let places = Places::default();
    let at = |second: u64| -> SystemTime { UNIX_EPOCH + Duration::from_secs(second) };
    let source = Source {
        origin: "pi",
        id,
        cwd,
        created_at: at(JANUARY),
        places: &places,
    };
    let imported = scratch
        .store()
        .import(&source, |emit| -> Result<Ending, StoreError> {
            for (number, &(second, ref entry)) in entries.iter().enumerate() {
                emit(Foreign::Entry {
                    parent: number.checked_sub(1),
                    at: at(second),
                    entry: entry.clone(),
                })?;
            }
            Ok(Ending {
                head: entries.len().checked_sub(1),
                latest: entries.last().map(|&(second, _)| at(second)),
            })
        })
        .unwrap();
    match imported {
        crate::Imported::Added(number) => number,
        other @ (crate::Imported::Replaced(_)
        | crate::Imported::Unchanged(_)
        | crate::Imported::Kept(_)) => panic!("{other:?}"),
    }
}

fn found(scratch: &Scratch, words: &str) -> Vec<(i64, i64)> {
    hits(scratch, words, None, None, 10)
        .unwrap()
        .into_iter()
        .map(|hit| (hit.session, hit.entry))
        .collect()
}

fn hits(
    scratch: &Scratch,
    words: &str,
    project: Option<i64>,
    since: Option<&str>,
    limit: u32,
) -> Result<Vec<Hit>, StoreError> {
    scratch.store().search(&Search {
        words,
        project,
        since,
        limit,
    })
}

fn reply(words: &str) -> Entry {
    Entry::Assistant {
        origin: Origin {
            provider: ProviderId::new("p"),
            model: "m".to_owned(),
        },
        parts: vec![Part::Text(words.to_owned())],
        native: raw("{}"),
        usage: Usage::default(),
    }
}

fn result(words: &str) -> Entry {
    Entry::Results(vec![ToolResult {
        call: CallId::new("c"),
        content: vec![Content::Text(words.to_owned())],
        failed: false,
    }])
}

#[test]
fn a_hit_is_the_best_entry_of_a_session_with_what_says_where_it_is() {
    let scratch = Scratch::new("search-hit");
    let long = format!("{} needle {}", "before ".repeat(90), "after\n".repeat(90));
    let session = import(
        &scratch,
        "a",
        "/work/app",
        &[
            (JANUARY, text("A needle in a haystack")),
            (JANUARY + 1, reply("needle needle needle")),
            (MARCH, text(&long)),
        ],
    );
    let found = hits(&scratch, "needle", None, None, 10).unwrap();
    assert_eq!(
        found,
        [Hit {
            session,
            entry: 2,
            date: "2026-01-02".to_owned(),
            project: "app".to_owned(),
            title: Some("A needle in a haystack".to_owned()),
            excerpt: "needle needle needle".to_owned(),
        }]
    );
    let after = hits(&scratch, "needle after", None, None, 10).unwrap();
    assert_eq!(after[0].entry, 3);
    assert_eq!(after[0].date, "2026-03-01");
    let excerpt = &after[0].excerpt;
    assert!(excerpt.contains("needle after after"), "{excerpt}");
    assert!(excerpt.starts_with('…'), "{excerpt}");
    assert!(!excerpt.contains('\n'), "{excerpt}");
    assert!(excerpt.chars().count() <= 300, "{excerpt}");

    // Controls and runs of spaces become one space.
    import(
        &scratch,
        "controls",
        "/work/app",
        &[(JANUARY, text("one  two\u{1b}three"))],
    );
    let controls = hits(&scratch, "three", None, None, 10).unwrap();
    assert_eq!(controls[0].excerpt, "one two three");

    // A word longer than the most an excerpt holds is cut.
    import(
        &scratch,
        "b",
        "/work/app",
        &[(JANUARY, text(&"z".repeat(400)))],
    );
    let cut = hits(&scratch, &"z".repeat(400), None, None, 10).unwrap();
    assert_eq!(cut[0].excerpt, "z".repeat(300));
}

#[test]
fn what_the_user_and_the_model_wrote_is_found_and_nothing_else() {
    let scratch = Scratch::new("search-kinds");
    import(
        &scratch,
        "a",
        "/work/app",
        &[
            (JANUARY, text("alpha")),
            (JANUARY, reply("beta")),
            (JANUARY, result("gamma")),
            (
                JANUARY,
                Entry::Compaction(Compaction::View("delta".to_owned())),
            ),
        ],
    );
    assert_eq!(found(&scratch, "alpha"), [(1, 1)]);
    assert_eq!(found(&scratch, "beta"), [(1, 2)]);
    assert_eq!(found(&scratch, "gamma"), []);
    assert_eq!(found(&scratch, "delta"), []);
}

#[test]
fn accents_and_case_do_not_count_and_syntax_is_words() {
    let scratch = Scratch::new("search-words");
    import(&scratch, "a", "/work/app", &[(JANUARY, text("Élan vital"))]);
    import(
        &scratch,
        "b",
        "/work/app",
        &[(JANUARY, text("one AND two* \"three\" four"))],
    );
    assert_eq!(found(&scratch, "elan"), [(1, 1)]);
    assert_eq!(found(&scratch, "ÉLAN VITAL"), [(1, 1)]);
    assert_eq!(found(&scratch, "vital elan"), [(1, 1)]);
    // A phrase keeps its order.
    assert_eq!(found(&scratch, "\"elan vital\""), [(1, 1)]);
    assert_eq!(found(&scratch, "\"vital elan\""), []);
    assert_eq!(found(&scratch, "\"vital elan"), []);
    // Every word is needed.
    assert_eq!(found(&scratch, "elan three"), []);
    for words in [
        "AND",
        "two*",
        "one AND",
        "three\" four",
        "one\0two",
        "- two",
        "NEAR(one two)",
    ] {
        let expected: &[(i64, i64)] = if words.starts_with("NEAR") {
            &[]
        } else {
            &[(2, 2)]
        };
        assert_eq!(found(&scratch, words), expected, "{words:?}");
    }
    assert_eq!(found(&scratch, "thr*"), []);
    for nothing in ["", "  ", "*", "\"\"", "\" - \""] {
        assert_eq!(found(&scratch, nothing), [], "{nothing:?}");
    }
}

#[test]
fn the_search_can_be_of_one_project_from_a_day_with_a_limit() {
    let scratch = Scratch::new("search-filters");
    import(&scratch, "a", "/work/app", &[(JANUARY, text("word"))]);
    import(&scratch, "b", "/work/lib", &[(MARCH, text("word"))]);
    import(&scratch, "c", "/work/app", &[(MARCH, text("word"))]);
    // As good as each other: the latest first.
    assert_eq!(found(&scratch, "word"), [(3, 3), (2, 2), (1, 1)]);
    let sessions = |project, since, limit| -> Vec<i64> {
        hits(&scratch, "word", project, since, limit)
            .unwrap()
            .into_iter()
            .map(|hit| hit.session)
            .collect()
    };
    assert_eq!(sessions(None, None, 2), [3, 2]);
    assert_eq!(sessions(Some(1), None, 10), [3, 1]);
    assert_eq!(sessions(Some(2), None, 10), [2]);
    assert_eq!(sessions(None, Some("2026-01-02"), 10), [3, 2, 1]);
    assert_eq!(sessions(None, Some("2026-01-03"), 10), [3, 2]);
    assert_eq!(sessions(Some(1), Some("2026-03-02"), 10), [0; 0]);

    let unknown = hits(&scratch, "word", Some(9), None, 10);
    assert_eq!(unknown.unwrap_err().to_string(), "no project 9");
    for day in ["yesterday", "2026-1-2", "2026-02-30", "now"] {
        let refused = hits(&scratch, "word", None, Some(day), 10);
        assert_eq!(
            refused.unwrap_err().to_string(),
            format!("{day} is not a date: write it as 2026-01-31"),
        );
    }
}

#[test]
fn a_session_that_was_removed_is_not_found() {
    let scratch = Scratch::new("search-removed");
    let session = import(&scratch, "a", "/work/app", &[(JANUARY, text("word"))]);
    import(&scratch, "b", "/work/app", &[(JANUARY, text("word"))]);
    scratch.store().remove(session).unwrap();
    assert_eq!(found(&scratch, "word"), [(2, 2)]);
}

#[test]
fn an_entry_says_its_session() {
    let scratch = Scratch::new("search-session-of");
    import(&scratch, "a", "/work/app", &[(JANUARY, text("one"))]);
    import(&scratch, "b", "/work/app", &[(JANUARY, text("two"))]);
    assert_eq!(scratch.store().session_of(2).unwrap(), 2);
    let missing = scratch.store().session_of(3);
    assert_eq!(missing.unwrap_err().to_string(), "no entry 3");
}
