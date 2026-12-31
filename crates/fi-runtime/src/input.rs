// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The input of a call, read strictly: what a tool does not take is an error.

use std::{
    num::{NonZeroU64, NonZeroUsize},
    time::Duration,
};

use fi_tools::Edit;
use serde_json::{Map, Value};

/// The name of the tool that runs Nushell.
pub(crate) const NU: &str = "nu";
/// The name of the tool that reads a file.
pub(crate) const READ: &str = "read";
/// The name of the tool that replaces pieces of a file.
pub(crate) const EDIT: &str = "edit";
/// The name of the tool that writes a file.
pub(crate) const WRITE: &str = "write";
/// How long a command may run when the call does not say.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(600);

/// Why an input was refused. The model reads it.
#[derive(Debug, thiserror::Error)]
pub(crate) enum InputError {
    #[error("unknown tool {0}")]
    Unknown(String),
    #[error("the input is not a JSON object")]
    Object(#[source] serde_json::Error),
    #[error("the input was not valid JSON: send the call again")]
    Json,
    #[error("unknown field `{0}`")]
    Field(String),
    #[error("`{0}` must be given, as a string")]
    Text(&'static str),
    #[error("`{0}` must be an integer of at least 1")]
    Number(&'static str),
    #[error(r#"`edits` must be given, as a list of {{"old": …, "new": …}}"#)]
    Edits,
}

/// What a call asks for. A path may be relative.
pub(crate) enum Input {
    Nu {
        command: String,
        timeout: Duration,
    },
    Read {
        path: String,
        offset: Option<NonZeroUsize>,
        limit: Option<NonZeroUsize>,
    },
    Edit {
        path: String,
        edits: Vec<Edit>,
    },
    Write {
        path: String,
        content: String,
    },
}

/// The fields of an input that nothing has taken yet.
type Fields = Map<String, Value>;

impl Input {
    /// The input `input` of the tool named `tool`.
    pub(crate) fn parse(tool: &str, input: &str) -> Result<Self, InputError> {
        let take: fn(&mut Fields) -> Result<Self, InputError> = match tool {
            NU => nu,
            READ => read,
            EDIT => edit,
            WRITE => write,
            _ => return Err(InputError::Unknown(tool.to_owned())),
        };
        let mut fields = fields(input)?;
        let input = take(&mut fields)?;
        nothing_left(&fields)?;
        Ok(input)
    }
}

/// The fields of `input`, that of any tool.
pub(crate) fn fields(input: &str) -> Result<Fields, InputError> {
    let fields: Fields = serde_json::from_str(input).map_err(InputError::Object)?;
    // What the SDK gives for a streamed input that is not JSON.
    if fields.len() == 1 && fields.contains_key("INVALID_JSON") {
        return Err(InputError::Json);
    }
    Ok(fields)
}

fn nu(fields: &mut Fields) -> Result<Input, InputError> {
    let command = text(fields, "command")?;
    let seconds: Option<NonZeroU64> = number(fields, "timeout_secs")?;
    let timeout = seconds.map_or(TIMEOUT, |seconds| Duration::from_secs(seconds.get()));
    Ok(Input::Nu { command, timeout })
}

fn read(fields: &mut Fields) -> Result<Input, InputError> {
    Ok(Input::Read {
        path: text(fields, "path")?,
        offset: number(fields, "offset")?,
        limit: number(fields, "limit")?,
    })
}

fn edit(fields: &mut Fields) -> Result<Input, InputError> {
    let path = text(fields, "path")?;
    let Some(Value::Array(edits)) = fields.remove("edits") else {
        return Err(InputError::Edits);
    };
    let edits = edits
        .into_iter()
        .map(|edit| {
            let Value::Object(mut fields) = edit else {
                return Err(InputError::Edits);
            };
            let edit = Edit {
                old: text(&mut fields, "old")?,
                new: text(&mut fields, "new")?,
            };
            nothing_left(&fields)?;
            Ok(edit)
        })
        .collect::<Result<Vec<Edit>, InputError>>()?;
    Ok(Input::Edit { path, edits })
}

fn write(fields: &mut Fields) -> Result<Input, InputError> {
    Ok(Input::Write {
        path: text(fields, "path")?,
        content: text(fields, "content")?,
    })
}

fn text(fields: &mut Fields, name: &'static str) -> Result<String, InputError> {
    if let Some(Value::String(text)) = fields.remove(name) {
        Ok(text)
    } else {
        Err(InputError::Text(name))
    }
}

/// The integer of at least 1 in `name`, when the field is there.
fn number<N: TryFrom<NonZeroU64>>(
    fields: &mut Fields,
    name: &'static str,
) -> Result<Option<N>, InputError> {
    fields
        .remove(name)
        .map(|value| {
            value
                .as_u64()
                .and_then(NonZeroU64::new)
                .and_then(|number| N::try_from(number).ok())
                .ok_or(InputError::Number(name))
        })
        .transpose()
}

fn nothing_left(fields: &Fields) -> Result<(), InputError> {
    match fields.keys().next() {
        Some(name) => Err(InputError::Field(name.clone())),
        None => Ok(()),
    }
}
