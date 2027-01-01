// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What fi sends. Everything but `messages` and `diagnostics` is the same all session, so that
//! each request finds the previous one in the prompt cache. The models of
//! [`one_effort`](models::one_effort) are the exception. What a subscription changes is in
//! `claude_code`.

use anthropic::{
    Nullable,
    types::beta::{
        AnthropicBeta,
        messages::{
            BetaBase64ImageSource, BetaBase64ImageSourceMediaType, BetaBase64PdfSource,
            BetaCacheControl, BetaCacheControlEphemeral, BetaCacheControlEphemeralTtl,
            BetaContentBlock, BetaContentBlockParam, BetaDiagnosticsParam, BetaEffortLevel,
            BetaFallbacksParam, BetaImageBlockParam, BetaMessage, BetaMessageContentParam,
            BetaMessageParam, BetaOutputConfig, BetaRequestDocumentBlock, BetaStopReason,
            BetaSystemMessageOutputConfig, BetaSystemMessageParam,
            BetaSystemMessageParamContentBlock, BetaTextBlockParam, BetaThinkingConfigAdaptive,
            BetaThinkingConfigParam, BetaThinkingDisplayMode, BetaTool, BetaToolInputSchema,
            BetaToolResultBlockParam, BetaToolResultBlockParamContentItem,
            BetaToolSearchToolBm25_20251119, BetaToolSearchToolBm25_20251119Type, BetaToolUnion,
            BetaToolUseBlockParam, MessageCreateParams, MessageCreateSystem,
        },
    },
};
use std::{collections::HashSet, mem};

use fi_core::{Compaction, Content, Effort, Entry, Part, Request, ToolResult, ToolSpec};

use super::response;
use crate::{AnthropicError, CacheLifetime, Credential, claude_code, models};

/// The longest response asked for.
pub(crate) const MAX_TOKENS: i64 = 128_000;

/// The request for the next response of a conversation.
pub(crate) fn params(
    credential: Credential,
    model: &str,
    lifetime: CacheLifetime,
    request: Request<'_>,
) -> Result<MessageCreateParams, AnthropicError> {
    let mut messages: Vec<BetaMessageParam> = Vec::new();
    let one_effort: bool = models::one_effort(model);
    let mut top: Option<Effort> = if one_effort {
        effort(model, request.entries)
    } else {
        None
    };
    let mut previous: Nullable<String> = Nullable::Null;
    // The results of the calls of a refused response, which are left out with it.
    let mut refused = false;
    for entry in request.entries {
        let skipped = mem::take(&mut refused);
        match *entry {
            Entry::User(ref content) => push_user(&mut messages, blocks(content)?),
            Entry::Assistant {
                ref origin,
                ref parts,
                ref native,
                ..
            } => {
                if origin.provider.as_str() == credential.id() {
                    let mut message: BetaMessage =
                        serde_json::from_str(native.get()).map_err(AnthropicError::Native)?;
                    // The API says to discard the partial output of a refusal.
                    if message.stop_reason.as_ref().map(BetaStopReason::as_str) == Some("refusal") {
                        refused = true;
                        continue;
                    }
                    previous = Nullable::Some(message.id.clone());
                    message.content = sent_back(message.content);
                    if !message.content.is_empty() {
                        messages.push(message.into());
                    }
                } else {
                    let blocks: Vec<BetaContentBlockParam> = neutral(credential, parts)?;
                    if !blocks.is_empty() {
                        messages.push(BetaMessageParam::assistant(blocks));
                    }
                }
            }
            Entry::Results(_) if skipped => {}
            Entry::Results(ref results) => {
                let blocks: Vec<BetaContentBlockParam> =
                    results.iter().map(result).collect::<Result<_, _>>()?;
                messages.push(BetaMessageParam::user(blocks));
            }
            Entry::Effort(_) if one_effort => {}
            // The first one is the top-level value, a later one a message at its place.
            Entry::Effort(level) => {
                if top.is_some() {
                    messages.push(change(level));
                } else {
                    top = Some(level);
                }
            }
            Entry::Compaction(Compaction::View(ref view)) => {
                push_user(&mut messages, blocks(&[Content::Text(view.clone())])?);
            }
            Entry::Compaction(Compaction::Native { .. }) => return Err(AnthropicError::Compaction),
            Entry::Report(ref report) => {
                push_user(&mut messages, blocks(&[Content::Text(report.to_string())])?);
            }
        }
    }
    drop_lost_searches(&mut messages);
    // Other sessions read these, long after this one: the hour is worth its price for so little.
    // All share the tools, and those of the same directory the system prompt too.
    let shared = cache_control(CacheLifetime::OneHour);
    let tools = tools(credential, request.preamble.tools, shared.clone())?;
    let mut betas = match credential {
        Credential::Key => Vec::new(),
        Credential::Login => claude_code::betas(),
    };
    betas.push(AnthropicBeta::ServerSideFallback2026_07_01);
    if !one_effort {
        betas.push(AnthropicBeta::MidConversationOutputConfig2026_07_01);
    }
    let mut params = MessageCreateParams::new(model, messages, MAX_TOKENS)
        .system(system(credential, request, shared))
        .tools(tools)
        .betas(betas)
        // After a refusal, Anthropic picks another model by the kind of refusal.
        .fallbacks(BetaFallbacksParam::Default)
        // Readable, so that the user can follow it.
        .thinking(BetaThinkingConfigParam::Adaptive(
            BetaThinkingConfigAdaptive::new().display(BetaThinkingDisplayMode::Summarized),
        ))
        // Moves forward with the conversation.
        .cache_control(cache_control(lifetime))
        .diagnostics(BetaDiagnosticsParam::new().previous_message_id(previous));
    if let Some(level) = top {
        params = params.output_config(BetaOutputConfig::new().effort(effort_level(level)));
    }
    Ok(params)
}

/// What the API takes back of a response. Of a model that declined, that is only the texts and the
/// searches that ran. The `fallback` blocks keep their places, which tell the API whose the
/// thinking is.
fn sent_back(mut content: Vec<BetaContentBlock>) -> Vec<BetaContentBlock> {
    let answer = content.split_off(response::handover(&content));
    let ran: HashSet<String> = content
        .iter()
        .filter_map(|block| {
            if let BetaContentBlock::ToolSearchToolResult(ref found) = *block {
                Some(found.tool_use_id.clone())
            } else {
                None
            }
        })
        .collect();
    content.retain(|block| {
        if let BetaContentBlock::ServerToolUse(ref search) = *block {
            return ran.contains(&search.id);
        }
        !matches!(
            block.kind(),
            "thinking" | "redacted_thinking" | "connector_text" | "tool_use"
        )
    });
    content.extend(answer);
    content.retain(
        |block| !matches!(*block, BetaContentBlock::Text(ref text) if text.text.is_empty()),
    );
    content
}

/// Leaves out each search for tools that the API can no longer run.
///
/// A response can stop for calls, or pause, with a search that did not run. The API runs it at the
/// start of the next response, but refuses the request when anything but the results of those calls
/// follows: a prompt after a cancel, for example. The model searches again if it still needs to.
fn drop_lost_searches(messages: &mut Vec<BetaMessageParam>) {
    let waiting: Option<usize> = match **messages {
        [.., BetaMessageParam::Assistant(_)] => messages.len().checked_sub(1),
        [
            ..,
            BetaMessageParam::Assistant(_),
            BetaMessageParam::User(ref user),
        ] if matches!(user.content, BetaMessageContentParam::Blocks(ref blocks)
                if blocks.iter().all(|block| matches!(*block, BetaContentBlockParam::ToolResult(_)))) =>
        {
            messages.len().checked_sub(2)
        }
        _ => None,
    };
    let ran: HashSet<String> = messages
        .iter_mut()
        .filter_map(answer)
        .flatten()
        .filter_map(|block| {
            if let BetaContentBlockParam::ToolSearchToolResult(ref found) = *block {
                Some(found.tool_use_id.clone())
            } else {
                None
            }
        })
        .collect();
    let mut at = 0;
    messages.retain_mut(|message| {
        let waits = waiting == Some(at);
        at += 1;
        let Some(blocks) = answer(message) else {
            return true;
        };
        blocks.retain(|block| {
            if let BetaContentBlockParam::ServerToolUse(ref search) = *block {
                waits || ran.contains(&search.id)
            } else {
                true
            }
        });
        !blocks.is_empty()
    });
}

/// The blocks of a message of the model.
fn answer(message: &mut BetaMessageParam) -> Option<&mut Vec<BetaContentBlockParam>> {
    if let BetaMessageParam::Assistant(ref mut assistant) = *message
        && let BetaMessageContentParam::Blocks(ref mut blocks) = assistant.content
    {
        Some(blocks)
    } else {
        None
    }
}

/// The effort of the next response of `model`: the last one of `entries`, as it is sent.
pub(crate) fn effort(model: &str, entries: &[Entry]) -> Option<Effort> {
    entries.iter().rev().find_map(|entry| {
        if let Entry::Effort(level) = *entry {
            Some(models::taken(model, level))
        } else {
            None
        }
    })
}

/// What keeps the prompt of a request in the cache.
fn cache_control(lifetime: CacheLifetime) -> BetaCacheControl {
    let ttl = match lifetime {
        CacheLifetime::OneHour => BetaCacheControlEphemeralTtl::OneHour,
        CacheLifetime::FiveMinutes => BetaCacheControlEphemeralTtl::FiveMinutes,
    };
    BetaCacheControl::Ephemeral(BetaCacheControlEphemeral::new().ttl(ttl))
}

fn system(
    credential: Credential,
    request: Request<'_>,
    cache: BetaCacheControl,
) -> MessageCreateSystem {
    let mut blocks = match credential {
        Credential::Key => Vec::new(),
        // The first one differs between sessions, and the cache is shared all the same.
        Credential::Login => vec![
            BetaTextBlockParam::new(claude_code::billing(first_user_text(request.entries))),
            BetaTextBlockParam::new(claude_code::IDENTITY),
        ],
    };
    // The API rejects an empty block.
    if !request.preamble.system.is_empty() {
        blocks.push(BetaTextBlockParam::new(request.preamble.system).cache_control(cache));
    }
    MessageCreateSystem::Blocks(blocks)
}

/// The first text of the first message sent with the role of the user.
fn first_user_text(entries: &[Entry]) -> &str {
    entries
        .iter()
        .find_map(|entry| match *entry {
            Entry::User(ref content) => {
                let mut sent = content
                    .iter()
                    .filter(|piece| !matches!(**piece, Content::Text(ref text) if text.is_empty()))
                    .peekable();
                // A message without blocks is not sent.
                sent.peek()?;
                let text = sent.find_map(|piece| match *piece {
                    Content::Text(ref text) => Some(text.as_str()),
                    Content::Media { .. } => None,
                });
                Some(text.unwrap_or_default())
            }
            Entry::Results(_) => Some(""),
            Entry::Compaction(Compaction::View(ref view)) if !view.is_empty() => Some(view),
            // A report follows the call that started its child, so it is never the first.
            Entry::Compaction(_)
            | Entry::Assistant { .. }
            | Entry::Effort(_)
            | Entry::Report(_) => None,
        })
        .unwrap_or_default()
}

/// The name a tool is sent under.
fn sent_name(credential: Credential, name: &str) -> &str {
    match credential {
        Credential::Key => name,
        Credential::Login => claude_code::tool_name(name),
    }
}

/// The API rejects a message without blocks.
fn push_user(messages: &mut Vec<BetaMessageParam>, blocks: Vec<BetaContentBlockParam>) {
    if !blocks.is_empty() {
        messages.push(BetaMessageParam::user(blocks));
    }
}

/// The blocks of a message or of a tool result, without the empty texts the API rejects.
fn blocks<B>(content: &[Content]) -> Result<Vec<B>, AnthropicError>
where
    B: From<BetaTextBlockParam> + From<BetaImageBlockParam> + From<BetaRequestDocumentBlock>,
{
    let mut blocks: Vec<B> = Vec::with_capacity(content.len());
    for piece in content {
        match *piece {
            Content::Text(ref text) if text.is_empty() => {}
            Content::Text(ref text) => blocks.push(BetaTextBlockParam::new(text).into()),
            Content::Media { ref mime, ref data } if mime.starts_with("image/") => {
                let source = BetaBase64ImageSource::builder()
                    .data(data)
                    .media_type(BetaBase64ImageSourceMediaType::from_raw(mime))
                    .build();
                blocks.push(BetaImageBlockParam::new(source).into());
            }
            Content::Media { ref mime, ref data } if mime == "application/pdf" => {
                let source = BetaBase64PdfSource::new(data);
                blocks.push(BetaRequestDocumentBlock::new(source).into());
            }
            Content::Media { ref mime, .. } => return Err(AnthropicError::Media(mime.clone())),
        }
    }
    Ok(blocks)
}

/// The response of another provider, without its reasoning.
fn neutral(
    credential: Credential,
    parts: &[Part],
) -> Result<Vec<BetaContentBlockParam>, AnthropicError> {
    let mut blocks: Vec<BetaContentBlockParam> = Vec::with_capacity(parts.len());
    for part in parts {
        match *part {
            Part::Text(ref text) if text.is_empty() => {}
            Part::Text(ref text) => blocks.push(BetaTextBlockParam::new(text).into()),
            Part::Call(ref call) => {
                let input: serde_json::Value =
                    serde_json::from_str(call.input.get()).map_err(|source| {
                        AnthropicError::Input {
                            call: call.id.as_str().to_owned(),
                            source,
                        }
                    })?;
                let block = BetaToolUseBlockParam::builder()
                    .id(call.id.as_str())
                    .name(sent_name(credential, &call.name))
                    .input(input)
                    .build();
                blocks.push(block.into());
            }
        }
    }
    Ok(blocks)
}

fn result(result: &ToolResult) -> Result<BetaContentBlockParam, AnthropicError> {
    let mut block = BetaToolResultBlockParam::new(result.call.as_str());
    let content: Vec<BetaToolResultBlockParamContentItem> = blocks(&result.content)?;
    if !content.is_empty() {
        block = block.content(content);
    }
    if result.failed {
        block = block.is_error(true);
    }
    Ok(block.into())
}

/// A change of effort in the middle of a conversation.
fn change(level: Effort) -> BetaMessageParam {
    let config = BetaSystemMessageOutputConfig::new().effort(effort_level(level));
    let content: Vec<BetaSystemMessageParamContentBlock> = Vec::new();
    BetaMessageParam::System(BetaSystemMessageParam::new(content).output_config(config))
}

fn effort_level(effort: Effort) -> BetaEffortLevel {
    match effort {
        Effort::Low => BetaEffortLevel::Low,
        Effort::Medium => BetaEffortLevel::Medium,
        Effort::High => BetaEffortLevel::High,
        Effort::Xhigh => BetaEffortLevel::XHigh,
        Effort::Max => BetaEffortLevel::Max,
    }
}

/// The tools, with `cache` on the last one that is in the prompt. The deferred ones are not: they
/// come after the tool that finds them, and the API refuses `cache_control` on them.
fn tools(
    credential: Credential,
    specs: &[ToolSpec],
    cache: BetaCacheControl,
) -> Result<Vec<BetaToolUnion>, AnthropicError> {
    let (deferred, loaded): (Vec<&ToolSpec>, Vec<&ToolSpec>) =
        specs.iter().partition(|spec| spec.deferred);
    let mut tools: Vec<BetaTool> = loaded
        .into_iter()
        .map(|spec| tool(credential, spec))
        .collect::<Result<_, _>>()?;
    if deferred.is_empty() {
        if let Some(last) = tools.pop() {
            tools.push(last.cache_control(cache));
        }
        return Ok(tools.into_iter().map(Into::into).collect());
    }
    let search = BetaToolSearchToolBm25_20251119::new(
        BetaToolSearchToolBm25_20251119Type::ToolSearchToolBm25_20251119,
    )
    .cache_control(cache);
    let mut all: Vec<BetaToolUnion> = tools.into_iter().map(Into::into).collect();
    all.push(search.into());
    for spec in deferred {
        all.push(tool(credential, spec)?.defer_loading(true).into());
    }
    Ok(all)
}

fn tool(credential: Credential, spec: &ToolSpec) -> Result<BetaTool, AnthropicError> {
    let schema: BetaToolInputSchema =
        serde_json::from_str(spec.input.get()).map_err(|source| AnthropicError::Schema {
            name: spec.name.clone(),
            source,
        })?;
    Ok(BetaTool::new(sent_name(credential, &spec.name), schema)
        .description(spec.description.clone())
        // The input of a long `write` would else only arrive once it is complete.
        .eager_input_streaming(true))
}
