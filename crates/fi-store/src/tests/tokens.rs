// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The tokens of each message, from what the provider counted.

use diesel::{QueryDsl as _, RunQueryDsl as _, connection::SimpleConnection as _};
use fi_core::{Compaction, Effort, Entry, Journal as _, Origin, ProviderId, Usage};

use super::{Scratch, Session, append, entry, raw};

/// A response of `model` to a prompt of `prompt` tokens, `output` tokens long.
fn answered(model: &str, prompt: u64, output: u64) -> Entry {
    Entry::Assistant {
        origin: Origin {
            provider: ProviderId::new("p"),
            model: model.to_owned(),
        },
        parts: Vec::new(),
        native: raw("{}"),
        usage: Usage {
            input: 1,
            output,
            cache_read: prompt - 3,
            cache_write: 2,
            fast: false,
        },
    }
}

fn answer(session: &mut Session, prompt: u64, output: u64) {
    session.append(&answered("m", prompt, output)).unwrap();
}

/// The tokens of every entry, oldest first.
fn tokens(scratch: &Scratch) -> Vec<Option<i64>> {
    entry::table
        .order(entry::id)
        .select(entry::message_tokens)
        .load(&mut scratch.database())
        .unwrap()
}

/// What two responses with `between` them, the first of 100 tokens in and 10 out, the second of
/// `prompt` in and 5 out, give each entry.
fn between(name: &str, between: &[Entry], prompt: u64) -> Vec<Option<i64>> {
    let scratch = Scratch::new(name);
    let mut session = scratch.session();
    append(&mut session, &["a"]);
    answer(&mut session, 100, 10);
    for entry in between {
        session.append(entry).unwrap();
    }
    answer(&mut session, prompt, 5);
    tokens(&scratch)
}

#[test]
fn the_one_message_added_between_two_responses_has_what_the_prompt_grew_by() {
    let user = super::text("b");
    assert_eq!(
        between("tokens-one", std::slice::from_ref(&user), 150),
        [None, Some(10), Some(40), Some(5)]
    );
}

#[test]
fn two_messages_added_together_have_no_count() {
    let added = [super::text("b"), super::text("c")];
    assert_eq!(
        between("tokens-two", &added, 150),
        [None, Some(10), None, None, Some(5)]
    );
}

#[test]
fn an_effort_is_no_added_message() {
    let added = [super::text("b"), Entry::Effort(Effort::Low)];
    assert_eq!(
        between("tokens-effort", &added, 150),
        [None, Some(10), Some(40), None, Some(5)]
    );
}

#[test]
fn a_prompt_that_grew_by_nothing_or_shrank_gives_no_count() {
    for (name, prompt) in [("tokens-none", 110), ("tokens-less", 50)] {
        assert_eq!(
            between(name, &[super::text("b")], prompt),
            [None, Some(10), None, Some(5)],
            "{prompt}"
        );
    }
}

#[test]
fn a_compaction_between_two_responses_stops_the_count() {
    let view = Entry::Compaction(Compaction::View("view".to_owned()));
    assert_eq!(
        between("tokens-compaction", std::slice::from_ref(&view), 150),
        [None, Some(10), None, Some(5)]
    );
    assert_eq!(
        between("tokens-after-compaction", &[view, super::text("b")], 150),
        [None, Some(10), None, None, Some(5)]
    );
}

#[test]
fn a_change_of_model_stops_the_count() {
    let scratch = Scratch::new("tokens-model");
    let mut session = scratch.session();
    answer(&mut session, 100, 10);
    append(&mut session, &["b"]);
    session.append(&answered("other", 150, 0)).unwrap();
    // A response without a token has no count either.
    assert_eq!(tokens(&scratch), [Some(10), None, None]);
}

#[test]
fn a_branch_counts_what_follows_its_own_entries() {
    let scratch = Scratch::new("tokens-branch");
    let mut session = scratch.session();
    append(&mut session, &["a"]);
    answer(&mut session, 100, 10);
    append(&mut session, &["b"]);
    answer(&mut session, 150, 5);
    let ids = scratch.numbers(session.id());

    session.branch(Some(ids[1])).unwrap();
    append(&mut session, &["c"]);
    answer(&mut session, 130, 5);
    // Counted once: the count of an entry never changes.
    session.branch(Some(ids[2])).unwrap();
    answer(&mut session, 190, 5);

    assert_eq!(
        tokens(&scratch),
        [
            None,
            Some(10),
            Some(40),
            Some(5),
            Some(20),
            Some(5),
            Some(5)
        ]
    );
}

#[test]
fn a_response_before_that_cannot_be_read_is_an_error() {
    let scratch = Scratch::new("tokens-unreadable");
    let mut session = scratch.session();
    answer(&mut session, 100, 10);
    append(&mut session, &["b"]);
    scratch
        .database()
        .batch_execute("update entry set body = '{}' where kind = 'assistant'")
        .unwrap();

    let refused = session.append(&answered("m", 150, 5));

    assert!(refused.is_err(), "{refused:?}");
}
