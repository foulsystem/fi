// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A side question: asked from the context of a session, and no part of it.

use fi_core::{Content, Effort, Entry, Events, Part, Preamble, Provider, Request, Stop, Tries};
use metrics::counter;

#[cfg(test)]
mod tests;

/// What the model reads before a side question.
const ASIDE: &str = "A side question of the user, apart from the work. Answer it briefly from \
                     what you already know. No tool is run for it.";

/// What stands for an answer without text.
const NO_TEXT: &str = "it wanted to use a tool: ask it as a message instead";

/// What stands for the answer of a model that declined, whose text is incomplete.
const DECLINED: &str = "the model declined to answer";

/// Asks `question` after `entries`, the context of a session, in one turn whose calls are not run,
/// and returns the text of the answer. Nothing is stored: the caller keeps what `tries` gets, also
/// when this is dropped.
///
/// The request is the next one of the session but for its last entry, so that the cache is read.
/// `effort` is that of the next prompt, which is stored before it when it differs. It is none while
/// a prompt runs, whose next request has the stored one.
///
/// # Errors
///
/// When the provider fails.
pub async fn side_question<P: Provider>(
    provider: &P,
    preamble: Preamble<'_>,
    mut entries: Vec<Entry>,
    effort: Option<Effort>,
    question: String,
    events: &Events,
    tries: &Tries,
) -> Result<String, P::Error> {
    // Its calls have no results yet, and the API refuses that.
    if entries.last().is_some_and(calls) {
        entries.pop();
    }
    let stored = entries.iter().rev().find_map(|entry| {
        if let Entry::Effort(stored) = *entry {
            Some(stored)
        } else {
            None
        }
    });
    if let Some(effort) = effort
        && stored != Some(effort)
    {
        entries.push(Entry::Effort(effort));
    }
    entries.push(Entry::User(vec![
        Content::Text(ASIDE.to_owned()),
        Content::Text(question),
    ]));
    let request = Request {
        preamble,
        entries: &entries,
        tries,
    };
    let turn = provider.turn(request, events).await?;
    for (kind, tokens) in [
        ("input", turn.usage.input),
        ("output", turn.usage.output),
        ("cache_read", turn.usage.cache_read),
        ("cache_write", turn.usage.cache_write),
    ] {
        counter!("fi_tokens_total", "model" => provider.model().to_owned(), "kind" => kind, "purpose" => "btw")
            .increment(tokens);
    }
    if turn.stop == Stop::Refusal {
        return Ok(DECLINED.to_owned());
    }
    let text: String = turn
        .parts
        .iter()
        .filter_map(|part| match *part {
            Part::Text(ref text) => Some(text.as_str()),
            Part::Call(_) => None,
        })
        .collect();
    Ok(if text.is_empty() {
        NO_TEXT.to_owned()
    } else {
        text
    })
}

/// Whether `entry` is a response with calls.
fn calls(entry: &Entry) -> bool {
    if let Entry::Assistant { ref parts, .. } = *entry {
        parts.iter().any(|part| matches!(*part, Part::Call(_)))
    } else {
        false
    }
}
