// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `POST /v1/messages`, streamed: one turn of a conversation.
//! Reference: <https://platform.claude.com/docs/en/api/beta/messages/create>.

pub(crate) mod request;
pub(crate) mod response;
mod retry;

use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use anthropic::{
    Call, CallError, Nullable, StreamError,
    types::beta::messages::{
        BetaContentBlockDelta, BetaContentBlockStartEventContentBlock, BetaMessage,
        BetaMessageStreamEvent, BetaSpeed, BetaStopReason, MessageCreateParams,
    },
};
use fi_core::{
    Effort, Event, Events, Failure, Provider, ProviderId, Request, Running, ToolSpec, Tries, Try,
    Turn,
};
use metrics::{counter, histogram};
use tokio::time::sleep;
use tracing::{info, warn};
use uuid::Uuid;

use crate::{Anthropic, AnthropicError, Credential, ID, claude_code, models};

/// The longest silence of a response that is being streamed. The longest one measured is 1.9 s: a
/// response given up by mistake is paid for twice.
const LONGEST_SILENCE: Duration = Duration::from_secs(90);

impl Provider for Anthropic {
    type Error = AnthropicError;

    fn id(&self) -> ProviderId {
        ProviderId::new(self.credential.id())
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn cache_needs_same_effort(&self) -> bool {
        models::one_effort(&self.model)
    }

    fn fast(&self) -> bool {
        self.fast.load(Ordering::Relaxed)
    }

    async fn turn(&self, request: Request<'_>, events: &Events) -> Result<Turn, AnthropicError> {
        let session = request.preamble.session;
        // The tools whose names the request changes.
        let renamed: &[ToolSpec] = match self.credential {
            Credential::Key => &[],
            Credential::Login => request.preamble.tools,
        };
        let tries = request.tries;
        let effort = request::effort(&self.model, request.entries);
        let mut params = request::params(self.credential, &self.model, self.cache, request)?;
        let mut retried: u32 = 0;
        let message = loop {
            params.speed = self.speed();
            let sent = {
                let mut running = self.start(tries, effort);
                let sent = self
                    .message(params.clone(), session, events, &mut running.record)
                    .await;
                match sent {
                    Ok(ref message) => self.answered(&mut running, message),
                    Err(ref error) => running.record.ended = Err(response::failure(error)),
                }
                sent
            };
            let error = match sent {
                Ok(message) => break message,
                Err(error) => error,
            };
            if self.fast()
                && let Some(reason) = retry::refused_fast(&error)
            {
                // Its cache is another: going back and forth would write the context each time.
                self.fast.store(false, Ordering::Relaxed);
                drop(events.send(Event::Slowed { reason }));
                continue;
            }
            let (reason, wait) = retry::next(error, retried)?;
            // Nobody listening is not a reason to stop.
            drop(events.send(Event::Retry { reason, wait }));
            sleep(wait).await;
            retried += 1;
        };
        response::turn(&message, events, renamed)
    }
}

impl Anthropic {
    /// Keeps the prompt of `request`, which was sent before, in the cache for another lifetime. It
    /// is sent again without asking for a response, which costs what reading the cache does. One
    /// try: by the time of another, the cache may be lost, and would be written anew.
    ///
    /// # Errors
    ///
    /// When the request cannot be made, or fails.
    pub async fn refresh(&self, request: Request<'_>) -> Result<(), AnthropicError> {
        let session = request.preamble.session;
        let mut running = self.start(request.tries, request::effort(&self.model, request.entries));
        let record = &mut running.record;
        let mut params = request::params(self.credential, &self.model, self.cache, request)?;
        params.max_tokens = 0;
        params.speed = self.speed();
        // The API refuses to stream a response without tokens.
        let call = self.client.beta().messages().create(params);
        let answered = self.signed(call, session).with_response().await;
        let answer = answered.map_err(|error| {
            let error = failed(error, record);
            record.ended = Err(response::failure(&error));
            error
        })?;
        let header = |name: &'static str| answer.headers().get(name)?.to_str().ok();
        record.request_id = header("request-id").map(str::to_owned);
        record.quota = response::quota(header);
        info!(request_id = record.request_id.as_deref(), "cache refreshed");
        self.answered(&mut running, answer.body());
        let used = running.record.tokens.unwrap_or_default();
        for (kind, tokens) in [
            ("input", used.input),
            ("output", used.output),
            ("cache_read", used.cache_read),
            (
                "cache_write",
                used.cache_write_5m.saturating_add(used.cache_write_1h),
            ),
        ] {
            counter!("fi_tokens_total", "model" => self.model.clone(), "kind" => kind, "purpose" => "refresh")
                .increment(tokens);
        }
        Ok(())
    }

    /// Starts the record of a request.
    fn start<'a>(&self, tries: &'a Tries, effort: Option<Effort>) -> Running<'a> {
        // Both credentials are one provider, told apart by `subscription`.
        let mut running = tries.start(
            ProviderId::new(ID),
            self.subscription(),
            &self.model,
            effort,
        );
        running.record.fast = self.fast();
        running
    }

    /// The speed to ask for. The standard one is not named: not every model takes the field.
    fn speed(&self) -> Nullable<BetaSpeed> {
        if self.fast() {
            Nullable::Some(BetaSpeed::Fast)
        } else {
            Nullable::Unset
        }
    }

    /// Records what the whole `message` says of its request, and of the models that declined it.
    fn answered(&self, running: &mut Running<'_>, message: &BetaMessage) {
        response::announced(&mut running.record, message, self.cache);
        running.record.ended =
            response::stop(message.stop_reason.as_ref().map(BetaStopReason::as_str))
                .or(Err(Failure::Broken));
        for (model, tokens) in response::declined(message, self.cache) {
            // The API does not say it of them, but runs those that have fast mode in it.
            let fast = self.fast() && models::has_fast(&model);
            running.declined(model, fast, tokens);
        }
    }

    /// `call` with the headers of the credential, and without the retries of the SDK.
    fn signed<T>(&self, call: Call<T>, session: Uuid) -> Call<T> {
        let mut call = call.max_retries(0);
        if let Credential::Login = self.credential {
            for (name, value) in claude_code::headers(session) {
                call = call.header(name, value);
            }
        }
        call
    }

    /// One try: sends the request and reads the whole response. Puts in `record` what it learns
    /// on the way.
    async fn message(
        &self,
        params: MessageCreateParams,
        session: Uuid,
        events: &Events,
        record: &mut Try,
    ) -> Result<BetaMessage, AnthropicError> {
        // fi retries the whole turn itself: the SDK does not retry a response that broke off.
        let call = self.client.beta().messages().create_stream(params);
        let call = self.signed(call, session).read_timeout(LONGEST_SILENCE);
        let mut start: Option<Instant> = Some(Instant::now());
        let mut stream = call
            .accumulate()
            .await
            .map_err(|error| failed(error, record))?;
        info!(request_id = stream.request_id(), "response");
        let request_id: Option<String> = stream.request_id().map(str::to_owned);
        record.request_id.clone_from(&request_id);
        record.quota = response::quota(|name| stream.header(name));
        let status: Option<u16> = Some(stream.status().as_u16());
        let broken = |error: StreamError| {
            warn!(request_id = request_id.as_deref(), status, "request failed");
            AnthropicError::Stream(error)
        };
        while let Some(event) = stream.try_next().await.map_err(broken)? {
            if (event.text_delta().is_some() || is_tool_input(&event))
                && let Some(start) = start.take()
            {
                let first_token = start.elapsed();
                histogram!("fi_first_token_seconds", "model" => self.model.clone())
                    .record(first_token);
                record.first_token = Some(first_token);
            }
            // The events that bring the tokens, so that a response that breaks off has them.
            if matches!(
                event,
                BetaMessageStreamEvent::MessageStart(_) | BetaMessageStreamEvent::MessageDelta(_)
            ) && let Some(message) = stream.message_so_far()
            {
                response::announced(record, message, self.cache);
            }
            if let BetaMessageStreamEvent::ContentBlockStart(ref start) = event
                && let BetaContentBlockStartEventContentBlock::Fallback(ref fallback) =
                    start.content_block
            {
                let category = fallback.trigger.category.as_ref();
                drop(events.send(Event::Fallback {
                    from: fallback.from.model.as_str().to_owned(),
                    to: fallback.to.model.as_str().to_owned(),
                    category: category.map(|kind| kind.as_str().to_owned()),
                }));
            }
            if let Some(text) = event.text_delta() {
                // Nobody listening is not a reason to stop.
                drop(events.send(Event::Text(text.to_owned())));
            }
            if let Some(piece) = thinking(&event) {
                drop(events.send(Event::Thinking(piece.to_owned())));
            }
        }
        stream.final_message().await.map_err(broken)
    }
}

/// Logs that a request failed with `error`, and puts in `record` what the API calls it.
fn failed(error: CallError, record: &mut Try) -> AnthropicError {
    let status: Option<u16> = error.status().map(|status| status.as_u16());
    // Never the text of an error: the API may quote the request in it.
    warn!(request_id = error.request_id(), status, "request failed");
    record.request_id = error.request_id().map(str::to_owned);
    AnthropicError::Request(error)
}

/// The piece of readable thinking the event brings, if it brings one.
fn thinking(event: &BetaMessageStreamEvent) -> Option<&str> {
    if let BetaMessageStreamEvent::ContentBlockDelta(ref event) = *event
        && let BetaContentBlockDelta::Thinking(ref delta) = event.delta
        && !delta.thinking.is_empty()
    {
        Some(&delta.thinking)
    } else {
        None
    }
}

/// Whether the event brings a piece of the input of a tool.
fn is_tool_input(event: &BetaMessageStreamEvent) -> bool {
    if let BetaMessageStreamEvent::ContentBlockDelta(ref event) = *event {
        matches!(event.delta, BetaContentBlockDelta::InputJson(_))
    } else {
        false
    }
}
