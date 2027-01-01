// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A tool and its results, as MCP and as fi say them.

use fi_core::{Content, Effect, ToolOutput, ToolSpec};
use rmcp::model::{CallToolResult, ContentBlock, Tool};
use serde_json::value::to_raw_value;

use crate::{Name, schema};

/// How the name of every tool starts.
const PREFIX: &str = "mcp__";
/// The longest name of a tool that Claude's API takes.
const MOST_NAME: usize = 128;

/// The definition of `tool`, as a session stores it.
///
/// # Errors
///
/// Why Claude's API does not take it.
pub(crate) fn spec(server: &Name, tool: Tool) -> Result<ToolSpec, String> {
    let name = format!("{PREFIX}{server}__{}", tool.name);
    let fits = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-';
    if name.len() > MOST_NAME || tool.name.is_empty() || !name.bytes().all(fits) {
        return Err(format!(
            "`{name}` is not at most {MOST_NAME} letters, digits, `_` and `-`"
        ));
    }
    if let Some(problem) = schema::problem(&tool.input_schema) {
        return Err(problem);
    }
    Ok(ToolSpec {
        name,
        description: tool
            .description
            .map(Into::into)
            .or(tool.title)
            .unwrap_or_default(),
        input: to_raw_value(&*tool.input_schema).map_err(|error| error.to_string())?,
        deferred: true,
    })
}

/// The names of the server and of its tool in the name `name`.
pub(crate) fn split(name: &str) -> Option<(&str, &str)> {
    name.strip_prefix(PREFIX)?.split_once("__")
}

/// What the model reads of a result.
pub(crate) fn output(result: CallToolResult) -> ToolOutput {
    let mut content: Vec<Content> = result.content.into_iter().map(piece).collect();
    // With both, they say the same.
    if content.is_empty()
        && let Some(structured) = result.structured_content
    {
        content.push(Content::Text(structured.to_string()));
    }
    ToolOutput {
        content,
        failed: result.is_error == Some(true),
        effect: Effect::Ran,
    }
}

#[expect(
    clippy::wildcard_enum_match_arm,
    reason = "all else, known or not, is for the model to read as JSON"
)]
fn piece(block: ContentBlock) -> Content {
    match block {
        ContentBlock::Text(text) => Content::Text(text.text),
        ContentBlock::Image(image) => Content::Media {
            mime: image.mime_type,
            data: image.data,
        },
        other => Content::Text(
            serde_json::to_string(&other).unwrap_or_else(|error| format!("not shown: {error}")),
        ),
    }
}

#[cfg(test)]
mod tests {
    use fi_core::{Content, Effect, ToolOutput};
    use rmcp::model::Tool;
    use serde_json::{Value, from_value, json};

    use super::{output, spec, split};
    use crate::Name;

    fn named(name: &str) -> Tool {
        from_value(json!({"name": name, "inputSchema": {"type": "object"}})).unwrap()
    }

    #[test]
    fn a_name_says_its_server_and_its_tool() {
        let server = Name::new("a-1").unwrap();
        for tool in ["x", "_x", "x__y", &"x".repeat(118)] {
            let spec = spec(&server, named(tool)).unwrap();
            assert_eq!(split(&spec.name), Some(("a-1", tool)));
            assert!(spec.deferred);
        }
        for tool in ["", "x.y", "x y", "é", &"x".repeat(119)] {
            assert!(spec(&server, named(tool)).is_err(), "{tool}");
        }
        assert_eq!(split("nu"), None);
        assert_eq!(split("mcp__a"), None);
    }

    #[test]
    fn a_tool_without_a_description_has_its_title() {
        let server = Name::new("a").unwrap();
        let tool = json!({"name": "x", "inputSchema": {"oneOf": []}});
        assert!(spec(&server, from_value(tool).unwrap()).is_err());
        for (given, expected) in [
            (json!({}), ""),
            (json!({"title": "t"}), "t"),
            (json!({"title": "t", "description": "d"}), "d"),
        ] {
            let mut tool = json!({"name": "x", "inputSchema": {"type": "object"}});
            let fields = given.as_object().unwrap().clone();
            tool.as_object_mut().unwrap().extend(fields);
            let spec = spec(&server, from_value(tool).unwrap()).unwrap();
            assert_eq!(spec.description, expected);
            assert_eq!(spec.input.get(), r#"{"type":"object"}"#);
        }
    }

    #[test]
    fn what_is_neither_text_nor_an_image_is_json() {
        let result = |result: Value| output(from_value(result).unwrap());
        let text = |text: &str| Content::Text(text.to_owned());
        let link = json!({"type": "resource_link", "uri": "file:///a", "name": "a"});
        let all = result(json!({
            "content": [
                {"type": "text", "text": "t"},
                {"type": "image", "data": "aaaa", "mimeType": "image/png"},
                link,
            ],
            "structuredContent": {"a": 1_i32},
            "isError": true,
        }));
        assert!(all.failed);
        assert_eq!(all.effect, Effect::Ran);
        let [ref first, ref image, Content::Text(ref other)] = *all.content else {
            panic!("{all:?}");
        };
        assert_eq!(*first, text("t"));
        let (mime, data) = ("image/png".to_owned(), "aaaa".to_owned());
        assert_eq!(*image, Content::Media { mime, data });
        assert_eq!(serde_json::from_str::<Value>(other).unwrap(), link);

        let expected = ToolOutput {
            content: vec![text(r#"{"a":1}"#)],
            failed: false,
            effect: Effect::Ran,
        };
        let structured = json!({"content": [], "structuredContent": {"a": 1_i32}});
        assert_eq!(result(structured), expected);
    }
}
