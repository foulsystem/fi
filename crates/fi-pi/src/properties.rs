// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What holds of the rows of any file.

use std::{convert::Infallible, io::Cursor};

use fi_core::{Entry, Foreign, Part};
use proptest::prelude::*;
use serde_json::{Value, json};

use crate::{Session, Summary};

/// A line with any id and any parent, there or not.
fn line() -> impl Strategy<Value = Value> {
    let call = prop_oneof![Just("c1"), Just("c2"), Just("c3")];
    let calls = proptest::collection::vec(call.clone(), 0..3);
    let stop = prop_oneof![Just("stop"), Just("toolUse"), Just("error")];
    let body = prop_oneof![
        Just(json!({"type": "message", "message": {"role": "user", "content": "u"}})),
        (calls, stop).prop_map(|(calls, stop)| {
            let calls: Vec<Value> = calls
                .into_iter()
                .map(|id| json!({"type": "toolCall", "id": id, "name": "n", "arguments": {}}))
                .collect();
            json!({"type": "message", "message": {
                "role": "assistant", "provider": "p", "model": "m",
                "stopReason": stop, "content": calls,
            }})
        }),
        call.prop_map(|call| json!({"type": "message", "message": {
            "role": "toolResult", "toolCallId": call, "content": "r",
        }})),
        Just(json!({"type": "thinking_level_change", "thinkingLevel": "low"})),
        Just(json!({"type": "compaction", "summary": "s"})),
        Just(json!({"type": "model_change"})),
        Just(json!({"type": "usage", "provider": "p", "model": "m", "usage": {"input": 1_i32}})),
    ];
    let id = 0..8_u8;
    let parent = proptest::option::of(0..10_u8);
    (body, id, parent, 0..60_u8).prop_map(|(mut line, id, parent, second)| {
        line["id"] = json!(id.to_string());
        line["parentId"] = json!(parent.map(|parent| parent.to_string()));
        line["timestamp"] = json!(format!("2026-01-01T00:00:{second:02}Z"));
        line
    })
}

fn read(lines: &[Value]) -> (Vec<Foreign>, Summary) {
    let head = json!({
        "type": "session", "version": 3_i32, "id": "s", "cwd": "/w",
        "timestamp": "2026-01-01T00:00:00Z",
    });
    let text: String = std::iter::once(&head)
        .chain(lines)
        .map(|line| line.to_string() + "\n")
        .collect();
    let mut session = Session::open(Cursor::new(text.into_bytes())).unwrap();
    let mut rows: Vec<Foreign> = Vec::new();
    let summary = session
        .read(|row| {
            rows.push(row);
            Ok::<(), Infallible>(())
        })
        .unwrap();
    (rows, summary)
}

/// The ids of the calls of an entry.
fn calls(entry: &Entry) -> Vec<&str> {
    let Entry::Assistant { ref parts, .. } = *entry else {
        return Vec::new();
    };
    parts
        .iter()
        .filter_map(|part| match *part {
            Part::Call(ref call) => Some(call.id.as_str()),
            Part::Text(_) => None,
        })
        .collect()
}

proptest! {
    #[test]
    fn every_parent_exists_and_every_call_that_is_followed_has_its_result(
        lines in proptest::collection::vec(line(), 0..40),
    ) {
        let (rows, summary) = read(&lines);
        let mut entries: Vec<&Entry> = Vec::new();
        for row in &rows {
            match *row {
                Foreign::Entry { parent, ref entry, .. } => {
                    if let Some(parent) = parent {
                        let before: &Entry = entries.get(parent).copied().unwrap();
                        let waiting = calls(before);
                        if waiting.is_empty() {
                            prop_assert!(!matches!(*entry, Entry::Results(_)));
                        } else {
                            let Entry::Results(ref results) = *entry else {
                                return Err(TestCaseError::fail("a call without a result"));
                            };
                            let answered: Vec<&str> =
                                results.iter().map(|result| result.call.as_str()).collect();
                            prop_assert_eq!(answered, waiting);
                        }
                    }
                    entries.push(entry);
                }
                Foreign::Request { entry, .. } => {
                    prop_assert!(entry.is_none_or(|entry| entry < entries.len()));
                }
            }
        }
        prop_assert!(summary.head.is_none_or(|head| head < entries.len()));
        let mut ids: Vec<&str> = entries.iter().flat_map(|entry| calls(entry)).collect();
        let made = ids.len();
        ids.sort_unstable();
        ids.dedup();
        prop_assert_eq!(ids.len(), made);
        prop_assert!(summary.broken.is_empty());
    }
}
