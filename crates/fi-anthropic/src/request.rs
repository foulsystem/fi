//! What fi sends. Everything but `messages` and `diagnostics` is the same all session, so that
//! each request finds the previous one in the prompt cache. What a subscription changes is in
//! `claude_code`.

use anthropic::{
    Nullable,
    types::beta::{
        AnthropicBeta,
        messages::{
            BetaBase64ImageSource, BetaBase64ImageSourceMediaType, BetaBase64PdfSource,
            BetaCacheControl, BetaCacheControlEphemeral, BetaCacheControlEphemeralTtl,
            BetaContentBlock, BetaContentBlockParam, BetaDiagnosticsParam, BetaEffortLevel,
            BetaImageBlockParam, BetaMessage, BetaMessageParam, BetaOutputConfig,
            BetaRequestDocumentBlock, BetaSystemMessageOutputConfig, BetaSystemMessageParam,
            BetaSystemMessageParamContentBlock, BetaTextBlockParam, BetaTool, BetaToolInputSchema,
            BetaToolResultBlockParam, BetaToolResultBlockParamContentItem, BetaToolUnion,
            BetaToolUseBlockParam, MessageCreateParams, MessageCreateSystem,
        },
    },
};
use fi_core::{Compaction, Content, Effort, Entry, Part, Request, ToolResult, ToolSpec};

use crate::{
    AnthropicError, Credential,
    claude_code::{self, SessionId},
};

/// The longest response asked for.
const MAX_TOKENS: i64 = 128_000;

/// The request for the next response of a conversation, with a key.
pub(crate) fn params(
    model: &str,
    request: Request<'_>,
) -> Result<MessageCreateParams, AnthropicError> {
    build(Credential::Key, model, request)
}

/// The same with a subscription.
pub(crate) fn login_params(
    model: &str,
    request: Request<'_>,
    session: SessionId,
) -> Result<MessageCreateParams, AnthropicError> {
    build(Credential::Login(session), model, request)
}

fn build(
    credential: Credential,
    model: &str,
    request: Request<'_>,
) -> Result<MessageCreateParams, AnthropicError> {
    let mut messages: Vec<BetaMessageParam> = Vec::new();
    let mut effort: Option<Effort> = None;
    let mut previous: Nullable<String> = Nullable::Null;
    for entry in request.entries {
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
                    previous = Nullable::Some(message.id.clone());
                    message.content.retain(|block| {
                        !matches!(*block, BetaContentBlock::Text(ref text) if text.text.is_empty())
                    });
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
            Entry::Results(ref results) => {
                let blocks: Vec<BetaContentBlockParam> =
                    results.iter().map(result).collect::<Result<_, _>>()?;
                messages.push(BetaMessageParam::user(blocks));
            }
            // The first one is the top-level value, a later one a message at its place.
            Entry::Effort(level) => {
                if effort.is_some() {
                    messages.push(change(level));
                } else {
                    effort = Some(level);
                }
            }
            Entry::Compaction(Compaction::View(ref view)) => {
                push_user(&mut messages, blocks(&[Content::Text(view.clone())])?);
            }
            Entry::Compaction(Compaction::Native { .. }) => return Err(AnthropicError::Compaction),
        }
    }
    let tools: Vec<BetaToolUnion> = request
        .preamble
        .tools
        .iter()
        .map(|spec| tool(credential, spec))
        .collect::<Result<_, _>>()?;
    let mut betas = match credential {
        Credential::Key => Vec::new(),
        Credential::Login(_) => claude_code::betas(),
    };
    betas.push(AnthropicBeta::MidConversationOutputConfig2026_07_01);
    let mut params = MessageCreateParams::new(model, messages, MAX_TOKENS)
        .cache_control(BetaCacheControl::Ephemeral(
            BetaCacheControlEphemeral::new().ttl(BetaCacheControlEphemeralTtl::OneHour),
        ))
        .system(system(credential, request.preamble.system, request.entries))
        .tools(tools)
        .betas(betas)
        .diagnostics(BetaDiagnosticsParam::new().previous_message_id(previous));
    if let Some(level) = effort {
        params = params.output_config(BetaOutputConfig::new().effort(effort_level(level)));
    }
    Ok(params)
}

fn system(credential: Credential, system: &str, entries: &[Entry]) -> MessageCreateSystem {
    match credential {
        Credential::Key => system.into(),
        Credential::Login(_) => {
            let mut blocks = vec![
                BetaTextBlockParam::new(claude_code::billing(first_user_text(entries))),
                BetaTextBlockParam::new(claude_code::IDENTITY),
            ];
            // The API rejects an empty block.
            if !system.is_empty() {
                blocks.push(BetaTextBlockParam::new(system));
            }
            MessageCreateSystem::Blocks(blocks)
        }
    }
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
            Entry::Compaction(_) | Entry::Assistant { .. } | Entry::Effort(_) => None,
        })
        .unwrap_or_default()
}

/// The name a tool is sent under.
fn sent_name(credential: Credential, name: &str) -> &str {
    match credential {
        Credential::Key => name,
        Credential::Login(_) => claude_code::tool_name(name),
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

fn tool(credential: Credential, spec: &ToolSpec) -> Result<BetaToolUnion, AnthropicError> {
    let schema: BetaToolInputSchema =
        serde_json::from_str(spec.input.get()).map_err(|source| AnthropicError::Schema {
            name: spec.name.clone(),
            source,
        })?;
    Ok(BetaTool::new(sent_name(credential, &spec.name), schema)
        .description(spec.description.clone())
        .into())
}
