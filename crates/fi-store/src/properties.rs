// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Every entry comes back as it was stored.

use fi_core::{
    CallId, Compaction, Content, Effort, Ended, Entry, Journal as _, Origin, Part, ProviderId,
    Report, ToolResult, Usage,
};
use proptest::prelude::*;
use serde_json::value::RawValue;

use crate::tests::{Scratch, json, raw};

/// What may be between two tokens of JSON.
fn gap() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec!["", " ", "\n", "\r\n", "\t", "\n\n  "])
}

/// An object with gaps, line breaks included, between its tokens.
fn native() -> impl Strategy<Value = Box<RawValue>> {
    let value = prop_oneof![
        any::<String>().prop_map(|text| serde_json::to_string(&text).unwrap()),
        prop::sample::select(vec!["1.0", "1e2", "null", r#""\u00e9\n""#, "[ ]"])
            .prop_map(str::to_owned),
    ];
    let field = (gap(), gap(), value, gap());
    prop::collection::vec(field, 0..4).prop_map(|fields| {
        let fields: Vec<String> = fields
            .into_iter()
            .enumerate()
            .map(|(n, (a, b, value, c))| format!("{a}\"k{n}\"{b}:{a}{value}{c}"))
            .collect();
        raw(&format!("{{{}}}", fields.join(",")))
    })
}

fn origin() -> Origin {
    Origin {
        provider: ProviderId::new("p"),
        model: "m".to_owned(),
    }
}

fn entry() -> impl Strategy<Value = Entry> {
    prop_oneof![
        any::<String>().prop_map(|text| Entry::User(vec![Content::Text(text)])),
        (any::<String>(), native()).prop_map(|(text, native)| Entry::Assistant {
            origin: origin(),
            parts: vec![Part::Text(text)],
            native,
            usage: Usage::default(),
        }),
        (any::<String>(), any::<bool>()).prop_map(|(text, failed)| {
            Entry::Results(vec![ToolResult {
                call: CallId::new("c"),
                content: vec![Content::Text(text)],
                failed,
            }])
        }),
        native().prop_map(|native| {
            Entry::Compaction(Compaction::Native {
                origin: origin(),
                native,
            })
        }),
        any::<String>().prop_map(|view| Entry::Compaction(Compaction::View(view))),
        Just(Entry::Effort(Effort::Low)),
        any::<(i64, i64, String, String)>().prop_map(|(session, entry, task, text)| {
            Entry::Report(Report {
                session,
                entry,
                task,
                ended: Ended::Failed(text.clone()),
                text,
            })
        }),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn every_entry_comes_back_byte_for_byte(entries in prop::collection::vec(entry(), 1..8)) {
        let scratch = Scratch::new("properties");
        let mut session = scratch.session();
        let mut context: Vec<Entry> = Vec::new();
        for entry in entries {
            session.append(&entry).unwrap();
            if matches!(entry, Entry::Compaction(_)) {
                context.clear();
            }
            context.push(entry);
            prop_assert_eq!(json(&session.context().unwrap()), json(&context));
        }
    }
}
