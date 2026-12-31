// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The rows of the requests and of the tool calls.

use std::{
    collections::HashMap,
    time::{Duration, UNIX_EPOCH},
};

use diesel::{RunQueryDsl as _, dsl::sql, sql_types::Text};
use fi_core::{
    CacheMiss, CallId, Effort, Entry, ErrorName, Failure, Journal as _, Lines, ProviderId, Quota,
    Stop, Tokens, ToolRun, Try,
};

use super::{Scratch, create, json, text};
use crate::Aside;

/// A try that says nothing but how it ended.
pub(super) fn made(ended: Result<Stop, Failure>) -> Try {
    Try {
        provider: ProviderId::new("p"),
        subscription: false,
        model: "m".to_owned(),
        effort: None,
        fast: false,
        started_at: UNIX_EPOCH + Duration::from_millis(1500),
        first_token: None,
        duration: Duration::from_millis(20),
        ended,
        answered_by: None,
        request_id: None,
        tokens: None,
        cache_miss: None,
        quota: None,
    }
}

/// The rows of `table`, as JSON of `columns`, in order.
fn rows(scratch: &Scratch, table: &str, columns: &str) -> Vec<String> {
    let query = format!("select json_array({columns}) from {table} order by id");
    sql::<Text>(&query).load(&mut scratch.database()).unwrap()
}

#[test]
fn each_try_is_a_row_and_the_reply_has_the_last_that_did_not_fail() {
    let scratch = Scratch::new("tries");
    let mut session = scratch.session();
    let entry = text("a");
    session.append(&entry).unwrap();
    let named = ErrorName::parse("overloaded_error").unwrap();
    let answered = Try {
        subscription: true,
        effort: Some(Effort::Xhigh),
        fast: true,
        first_token: Some(Duration::from_millis(7)),
        answered_by: Some("m-1".to_owned()),
        request_id: Some("req".to_owned()),
        tokens: Some(Tokens {
            input: 1,
            output: 2,
            thinking: Some(3),
            cache_read: 4,
            cache_write_5m: 5,
            cache_write_1h: 6,
        }),
        cache_miss: Some(CacheMiss {
            reason: "system_changed".to_owned(),
            tokens: Some(8),
        }),
        quota: Some(Quota {
            five_hours: 20,
            seven_days: 910,
        }),
        ..made(Ok(Stop::Pause))
    };
    let tries = [
        made(Err(Failure::Named(named))),
        made(Err(Failure::Status(529))),
        made(Err(Failure::Connection)),
        made(Err(Failure::Broken)),
        made(Err(Failure::Timeout)),
        answered,
        made(Ok(Stop::Tools)),
        made(Err(Failure::Cancelled)),
    ];
    session.tries(&tries, true).unwrap();
    let columns = "entry, stop, error";
    assert_eq!(
        rows(&scratch, "request", columns),
        [
            r#"[null,null,"overloaded_error"]"#,
            r#"[null,null,"http_529"]"#,
            r#"[null,null,"connection"]"#,
            r#"[null,null,"broken"]"#,
            r#"[null,null,"timeout"]"#,
            r#"[null,"pause",null]"#,
            r#"[1,"tools",null]"#,
            r#"[null,null,"cancelled"]"#,
        ]
    );
    let columns = "session, purpose, provider, subscription, model, answered_by, effort, \
                   started_at, first_token_ms, duration_ms, request_id, input, output, thinking, \
                   cache_read, cache_write_5m, cache_write_1h, cache_miss, cache_miss_tokens, \
                   quota_5h, quota_7d, fast";
    let all = rows(&scratch, "request", columns);
    assert_eq!(
        all[5],
        r#"[1,"turn","p",1,"m","m-1","xhigh",1500,7,20,"req",1,2,3,4,5,6,"system_changed",8,20,910,1]"#
    );
    assert_eq!(
        all[0],
        r#"[1,"turn","p",0,"m",null,null,1500,null,20,null,null,null,null,null,null,null,null,null,null,null,0]"#
    );
}

#[test]
fn a_try_says_which_fi_made_it() {
    let scratch = Scratch::new("tries-fi");
    for commit in [None, Some("abc-dirty")] {
        let store = scratch.store().built_from(commit);
        let mut session = create(store, &[]).unwrap();
        session.tries(&[made(Ok(Stop::Done))], false).unwrap();
    }
    let version = env!("CARGO_PKG_VERSION");
    assert_eq!(
        rows(&scratch, "request", "fi_version, fi_commit"),
        [
            format!(r#"["{version}",null]"#),
            format!(r#"["{version}","abc-dirty"]"#),
        ]
    );
}

#[test]
fn a_session_knows_the_model_it_last_asked_for() {
    let scratch = Scratch::new("asked-model");
    let mut session = scratch.session();
    assert_eq!(session.asked_model().unwrap(), None);
    for model in ["a", "b"] {
        let asked = Try {
            model: model.to_owned(),
            ..made(Ok(Stop::Done))
        };
        session.tries(&[asked], false).unwrap();
        assert_eq!(session.asked_model().unwrap().as_deref(), Some(model));
    }
}

#[test]
fn without_a_reply_no_try_has_an_entry() {
    let scratch = Scratch::new("tries-alone");
    let mut session = scratch.session();
    session.append(&text("a")).unwrap();
    session
        .tries(&[made(Ok(Stop::Done)), made(Ok(Stop::Length))], false)
        .unwrap();
    session.tries(&[made(Ok(Stop::Refusal))], false).unwrap();
    assert_eq!(
        rows(&scratch, "request", "entry, stop"),
        [
            r#"[null,"done"]"#,
            r#"[null,"length"]"#,
            r#"[null,"refusal"]"#
        ]
    );
}

#[test]
fn each_call_is_a_row_of_the_results() {
    let scratch = Scratch::new("calls");
    let mut session = scratch.session();
    let run = |call: &str, failed, lines| ToolRun {
        call: CallId::new(call),
        tool: "my_tool".to_owned(),
        started_at: UNIX_EPOCH + Duration::from_millis(9),
        duration: Duration::from_millis(3),
        failed,
        output_bytes: 12,
        lines,
    };
    session.append(&text("a")).unwrap();
    session.append(&Entry::Results(Vec::new())).unwrap();
    let lines = Some(Lines {
        added: 2,
        removed: 1,
    });
    session
        .calls(&[run("c1", false, lines), run("c2", true, None)])
        .unwrap();
    let columns = "session, entry, call, tool, started_at, duration_ms, failed, output_bytes, \
                   lines_added, lines_removed";
    assert_eq!(
        rows(&scratch, "tool_call", columns),
        [
            r#"[1,2,"c1","my_tool",9,3,0,12,2,1]"#,
            r#"[1,2,"c2","my_tool",9,3,1,12,null,null]"#,
        ]
    );
}

#[test]
fn a_session_keeps_the_rows_of_each_credential_until_it_is_removed() {
    let scratch = Scratch::new("credentials");
    let mut session = create(scratch.store(), &[]).unwrap();
    let id = session.id();
    session.append(&text("a")).unwrap();
    session.tries(&[made(Ok(Stop::Done))], true).unwrap();
    drop(session);
    let mut resumed = scratch.resume(id).unwrap();
    let logged = Try {
        subscription: true,
        ..made(Ok(Stop::Done))
    };
    resumed.append(&text("b")).unwrap();
    resumed.tries(&[logged], true).unwrap();
    resumed.calls(&[]).unwrap();
    drop(resumed);
    assert_eq!(
        rows(&scratch, "request", "entry, subscription"),
        ["[1,0]", "[2,1]"]
    );
    let mut other = scratch.session();
    other.append(&text("c")).unwrap();
    other.tries(&[made(Ok(Stop::Done))], true).unwrap();
    scratch.store().remove(id).unwrap();
    assert_eq!(
        rows(&scratch, "request", "session"),
        [format!("[{}]", id + 1)]
    );
}

#[test]
fn a_side_question_leaves_rows_without_an_entry_and_the_session_as_it_was() {
    let scratch = Scratch::new("tries-aside");
    let mut session = scratch.session();
    session.append(&text("a")).unwrap();
    let id = session.id();
    let columns = "head, last_active_at, title";
    let before = rows(&scratch, "session", columns);

    let cancelled = made(Err(Failure::Cancelled));
    let store = scratch.store().built_from(Some("abc"));
    store
        .side_tries(id, Aside::Question, &[cancelled, made(Ok(Stop::Done))])
        .unwrap();

    let written = "session, entry, purpose, stop, error, fi_commit";
    assert_eq!(
        rows(&scratch, "request", written),
        [
            r#"[1,null,"btw",null,"cancelled","abc"]"#,
            r#"[1,null,"btw","done",null,"abc"]"#,
        ]
    );
    assert_eq!(rows(&scratch, "session", columns), before);
    assert_eq!(session.history(None).unwrap().len(), 1);
}

#[test]
fn a_refresh_counts_for_the_response_whose_request_it_repeats_unless_it_failed() {
    let scratch = Scratch::new("tries-refresh");
    let mut session = scratch.session();
    session.append(&text("a")).unwrap();
    session.append(&text("b")).unwrap();
    let id = session.id();
    assert_eq!(session.refreshed().unwrap(), HashMap::new());

    let at = |seconds| UNIX_EPOCH + Duration::from_secs(seconds);
    let store = scratch.store();
    let refresh = |entry, seconds, ended| {
        let request = Try {
            started_at: at(seconds),
            ..made(ended)
        };
        store
            .side_tries(id, Aside::Refresh(entry), &[request])
            .unwrap();
    };
    refresh(1, 10, Ok(Stop::Length));
    refresh(1, 20, Ok(Stop::Length));
    refresh(1, 30, Err(Failure::Timeout));
    refresh(2, 40, Err(Failure::Timeout));
    store
        .side_tries(id, Aside::Question, &[made(Ok(Stop::Done))])
        .unwrap();
    assert_eq!(session.refreshed().unwrap(), HashMap::from([(1, at(20))]));
    assert_eq!(
        rows(&scratch, "request", "entry, purpose")[0],
        r#"[1,"refresh"]"#
    );
}

#[test]
fn a_session_in_use_is_read_as_it_is_stored() {
    let scratch = Scratch::new("snapshot");
    let mut session = scratch.session();
    session.append(&text("a")).unwrap();
    session.append(&text("b")).unwrap();
    session.branch(Some(1)).unwrap();
    session.append(&text("c")).unwrap();

    let read = scratch.store().snapshot(session.id()).unwrap();
    let entries: Vec<Entry> = read
        .history
        .into_iter()
        .map(|record| record.entry)
        .collect();
    assert_eq!(json(&entries), json(&[text("a"), text("c")]));
    assert_eq!(read.directory, session.directory());
    let preamble = scratch.store().snapshot(session.id()).unwrap();
    let preamble = preamble.preamble();
    assert_eq!(preamble.session, session.preamble().session);
    assert_eq!(preamble.system, "system");
    assert!(preamble.tools.is_empty());
    assert!(scratch.store().snapshot(7).is_err());
}
