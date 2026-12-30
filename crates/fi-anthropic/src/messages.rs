// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `POST /v1/messages`, streamed: one turn of a conversation.
//! Reference: <https://platform.claude.com/docs/en/api/beta/messages/create>.

pub(crate) mod request;
pub(crate) mod response;
mod retry;

use std::time::Instant;

use anthropic::{
    StreamError,
    types::beta::messages::{
        BetaContentBlockDelta, BetaMessage, BetaMessageStreamEvent, BetaStopReason,
        MessageCreateParams,
    },
};
use fi_core::{Entry, Event, Events, Failure, Provider, ProviderId, Request, ToolSpec, Try, Turn};
use metrics::histogram;
use tokio::time::sleep;
use tracing::{info, warn};
use uuid::Uuid;

use crate::{Anthropic, AnthropicError, Credential, ID, claude_code};

impl Provider for Anthropic {
    type Error = AnthropicError;

    fn id(&self) -> ProviderId {
        ProviderId::new(self.credential.id())
    }

    fn model(&self) -> &str {
        &self.model
    }

    async fn turn(&self, request: Request<'_>, events: &Events) -> Result<Turn, AnthropicError> {
        let session = request.preamble.session;
        // The tools whose names the request changes.
        let renamed: &[ToolSpec] = match self.credential {
            Credential::Key => &[],
            Credential::Login => request.preamble.tools,
        };
        let tries = request.tries;
        // The one in force, which the request says where it changed.
        let effort = request.entries.iter().rev().find_map(|entry| {
            if let Entry::Effort(level) = *entry {
                Some(level)
            } else {
                None
            }
        });
        let params = request::params(self.credential, &self.model, self.cache, request)?;
        let mut retried: u32 = 0;
        let message = loop {
            let sent = {
                // Both credentials are one provider, told apart by `subscription`.
                let subscription = self.subscription();
                let mut running =
                    tries.start(ProviderId::new(ID), subscription, &self.model, effort);
                let sent = self
                    .message(params.clone(), session, events, &mut running.record)
                    .await;
                running.record.ended = match sent {
                    Ok(ref message) => {
                        response::stop(message.stop_reason.as_ref().map(BetaStopReason::as_str))
                            .or(Err(Failure::Broken))
                    }
                    Err(ref error) => Err(response::failure(error)),
                };
                sent
            };
            let error = match sent {
                Ok(message) => break message,
                Err(error) => error,
            };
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
        let mut call = self
            .client
            .beta()
            .messages()
            .create_stream(params)
            .max_retries(0);
        if let Credential::Login = self.credential {
            for (name, value) in claude_code::headers(session) {
                call = call.header(name, value);
            }
        }
        let mut start: Option<Instant> = Some(Instant::now());
        let mut stream = call.accumulate().await.map_err(|error| {
            let status: Option<u16> = error.status().map(|status| status.as_u16());
            // Never the text of an error: the API may quote the request in it.
            warn!(request_id = error.request_id(), status, "request failed");
            record.request_id = error.request_id().map(str::to_owned);
            AnthropicError::Request(error)
        })?;
        info!(request_id = stream.request_id(), "response");
        let request_id: Option<String> = stream.request_id().map(str::to_owned);
        record.request_id.clone_from(&request_id);
        let status: Option<u16> = Some(stream.status().as_u16());
        let broken = |error: StreamError| {
            warn!(request_id = request_id.as_deref(), status, "request failed");
            AnthropicError::Stream(error)
        };
        while let Some(event) = stream.try_next().await.map_err(&broken)? {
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
            if let Some(text) = event.text_delta() {
                // Nobody listening is not a reason to stop.
                drop(events.send(Event::Text(text.to_owned())));
            }
            if let Some(piece) = thinking(&event) {
                drop(events.send(Event::Thinking(piece.to_owned())));
            }
        }
        let message = stream.final_message().await.map_err(broken)?;
        response::announced(record, &message, self.cache);
        Ok(message)
    }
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
