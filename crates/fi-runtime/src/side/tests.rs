// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tests of a side question.

use std::{future, io, sync::Mutex};

use fi_core::{
    Call, CallId, Compaction, Content, Effort, Entry, Events, Origin, Part, Preamble, Provider,
    ProviderId, Request, Stop, ToolResult, ToolSpec, Tries, Turn, Usage,
};
use serde_json::value::RawValue;
use tokio::sync::mpsc;

use super::{ASIDE, side_question};

/// Answers with `parts` and ends with `stop`, or fails without them, and keeps what it was asked.
struct Aside {
    stop: Stop,
    parts: Option<Vec<Part>>,
    asked: Mutex<Vec<(String, usize, Vec<String>)>>,
}

impl Provider for Aside {
    type Error = io::Error;

    fn id(&self) -> ProviderId {
        ProviderId::new("aside")
    }

    fn model(&self) -> &'static str {
        "m"
    }

    fn turn(
        &self,
        request: Request<'_>,
        _: &Events,
    ) -> impl Future<Output = Result<Turn, io::Error>> + Send {
        self.asked.lock().unwrap().push((
            request.preamble.system.to_owned(),
            request.preamble.tools.len(),
            request.entries.iter().map(written).collect(),
        ));
        future::ready(match self.parts {
            Some(ref parts) => Ok(Turn {
                parts: parts.clone(),
                native: raw("{}"),
                stop: self.stop,
                usage: Usage::default(),
            }),
            None => Err(io::Error::other("refused")),
        })
    }
}

fn raw(json: &str) -> Box<RawValue> {
    RawValue::from_string(json.to_owned()).unwrap()
}

fn written(entry: &Entry) -> String {
    serde_json::to_string(entry).unwrap()
}

fn text(text: &str) -> Part {
    Part::Text(text.to_owned())
}

fn call() -> Part {
    Part::Call(Call {
        id: CallId::new("1"),
        name: "nu".to_owned(),
        input: raw("{}"),
    })
}

fn user(text: &str) -> Entry {
    Entry::User(vec![Content::Text(text.to_owned())])
}

fn assistant(parts: Vec<Part>) -> Entry {
    Entry::Assistant {
        origin: Origin {
            provider: ProviderId::new("aside"),
            model: "m".to_owned(),
        },
        parts,
        native: raw("[]"),
        usage: Usage::default(),
    }
}

fn results() -> Entry {
    Entry::Results(vec![ToolResult {
        call: CallId::new("1"),
        content: vec![Content::Text("done".to_owned())],
        failed: false,
    }])
}

/// The answer of a provider that gives `parts` to a question after `entries`, and the entries it
/// was sent.
async fn asked(
    parts: Option<Vec<Part>>,
    entries: Vec<Entry>,
    effort: Option<Effort>,
) -> (Result<String, io::Error>, Vec<String>) {
    ended(Stop::Done, parts, entries, effort).await
}

/// The same, of a response that ends with `stop`.
async fn ended(
    stop: Stop,
    parts: Option<Vec<Part>>,
    entries: Vec<Entry>,
    effort: Option<Effort>,
) -> (Result<String, io::Error>, Vec<String>) {
    let provider = Aside {
        stop,
        parts,
        asked: Mutex::default(),
    };
    let tools = [ToolSpec {
        name: "nu".to_owned(),
        description: "runs".to_owned(),
        input: raw("{}"),
        deferred: false,
    }];
    #[expect(
        clippy::default_trait_access,
        reason = "fi-runtime does not depend on uuid"
    )]
    let preamble = Preamble {
        session: Default::default(),
        system: "system",
        tools: &tools,
    };
    let (events, _shown) = mpsc::unbounded_channel();
    let answer = side_question(
        &provider,
        preamble,
        entries,
        effort,
        "why?".to_owned(),
        &events,
        &Tries::default(),
    )
    .await;
    let [(ref system, tools, ref sent)] = provider.asked.lock().unwrap()[..] else {
        panic!("not one request");
    };
    assert_eq!((system.as_str(), tools), ("system", 1));
    (answer, sent.clone())
}

/// The question as it is sent.
fn question() -> String {
    written(&Entry::User(vec![
        Content::Text(ASIDE.to_owned()),
        Content::Text("why?".to_owned()),
    ]))
}

/// `entries` as they are sent, and the question after them.
fn and_the_question(entries: &[Entry]) -> Vec<String> {
    entries.iter().map(written).chain([question()]).collect()
}

#[tokio::test]
async fn the_request_is_the_context_and_the_question_after_it() {
    let contexts = [
        vec![],
        vec![user("hi")],
        vec![user("hi"), assistant(vec![text("hello")])],
        vec![user("hi"), assistant(vec![call()]), results()],
        vec![user("hi"), Entry::Effort(Effort::Low)],
        vec![Entry::Compaction(Compaction::View("earlier".to_owned()))],
    ];
    for entries in contexts {
        let expected = and_the_question(&entries);
        let (_, sent) = asked(Some(vec![text("so")]), entries, None).await;
        assert_eq!(sent, expected);
    }
}

#[tokio::test]
async fn a_response_whose_calls_have_no_results_yet_is_left_out() {
    let entries = vec![user("hi"), assistant(vec![text("let me"), call()])];
    let (_, sent) = asked(Some(vec![text("so")]), entries, None).await;
    assert_eq!(sent, and_the_question(&[user("hi")]));
}

#[tokio::test]
async fn an_effort_that_differs_from_the_stored_one_goes_before_the_question() {
    let entries = || vec![user("hi"), Entry::Effort(Effort::Low)];
    let (_, sent) = asked(Some(vec![]), entries(), Some(Effort::Low)).await;
    assert_eq!(sent, and_the_question(&entries()));

    let (_, sent) = asked(Some(vec![]), entries(), Some(Effort::Max)).await;
    let mut changed = entries();
    changed.push(Entry::Effort(Effort::Max));
    assert_eq!(sent, and_the_question(&changed));
}

#[tokio::test]
async fn the_answer_is_the_text_and_no_call_is_run() {
    let answer = async |parts| asked(Some(parts), vec![], None).await.0.unwrap();
    assert_eq!(answer(vec![text("so "), text("it is")]).await, "so it is");
    assert_eq!(answer(vec![text("so"), call()]).await, "so");
    let none = "it wanted to use a tool: ask it as a message instead";
    assert_eq!(answer(vec![call()]).await, none);
}

#[tokio::test]
async fn a_declined_question_is_said_to_be_and_its_text_is_dropped() {
    for parts in [vec![], vec![text("First, ")], vec![call()]] {
        let (answer, _) = ended(Stop::Refusal, Some(parts), vec![], None).await;
        assert_eq!(answer.unwrap(), "the model declined to answer");
    }
}

#[tokio::test]
async fn a_failure_of_the_provider_is_the_one_returned() {
    let (answer, _) = asked(None, vec![user("hi")], None).await;
    assert_eq!(answer.unwrap_err().to_string(), "refused");
}
