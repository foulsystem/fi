// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `mcp.toml`, and the servers it describes.

use std::{
    collections::BTreeMap,
    env, fs, io,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
};

use fi_mcp::{Host, Name, Server, ServerError, Value};
pub(crate) use fi_mcp::{Listed, Servers};
use serde::Deserialize;

use super::FILE;
use crate::{FiError, xdg_dir};

/// Why `mcp.toml` cannot be used. No text of it is a value that the file holds.
#[derive(Debug, thiserror::Error)]
pub(crate) enum McpError {
    #[error("cannot read {}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("cannot parse {}, line {line}: {why}", path.display())]
    Parse {
        path: PathBuf,
        line: usize,
        why: String,
    },
    #[error(
        "{}: {name:?} takes `command`, with `args` and `env`, or `url`, with `headers`",
        path.display()
    )]
    Kind { path: PathBuf, name: String },
    #[error("{}: {name:?} cannot be used", path.display())]
    Server {
        path: PathBuf,
        name: String,
        #[source]
        source: ServerError,
    },
}

/// The servers of `mcp.toml` in `user`, which start in `here` with the variables `env` once they are
/// needed. None when there is none.
pub(crate) fn new(
    user: &Path,
    here: &Path,
    env: &[(String, String)],
) -> Result<Option<Servers>, FiError> {
    let path = user.join(FILE);
    let Described { servers, exposed } = read(&path)?;
    if servers.is_empty() {
        return Ok(None);
    }
    if exposed {
        eprintln!(
            "warning: other users can read the values in {}: run chmod 600 on it, or name a variable with {{ env = \"NAME\" }}",
            path.display()
        );
    }
    let host = Host {
        env: env.to_vec(),
        variable: Box::new(|name| env::var(name).ok()),
        directory: here.to_owned(),
        logs: xdg_dir("XDG_STATE_HOME", ".local/state")?.join("mcp"),
    };
    Ok(Some(Servers::new(servers, host)))
}

/// What the file says.
#[derive(Debug, Default)]
struct Described {
    servers: BTreeMap<Name, Server>,
    /// Whether other users can read a value of `env` or `headers` in it.
    exposed: bool,
}

/// A table of the file.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, expecting = "a table for each server")]
struct Entry {
    command: Option<String>,
    args: Option<Vec<String>>,
    env: Option<Values>,
    url: Option<String>,
    headers: Option<Values>,
}

/// `env` or `headers`. Read by hand, since an error of serde would quote a value.
#[derive(Default, Deserialize)]
#[serde(try_from = "toml::Value")]
struct Values(Vec<(String, Value)>);

impl TryFrom<toml::Value> for Values {
    type Error = &'static str;

    fn try_from(value: toml::Value) -> Result<Self, Self::Error> {
        let toml::Value::Table(table) = value else {
            return Err("`env` and `headers` are tables");
        };
        let values = table.into_iter().map(|(name, value)| {
            let value = parsed(value).ok_or(r#"a value is a string or { env = "NAME" }"#)?;
            Ok((name, value))
        });
        values.collect::<Result<_, _>>().map(Self)
    }
}

fn parsed(value: toml::Value) -> Option<Value> {
    if let toml::Value::Table(mut table) = value {
        let Some(toml::Value::String(name)) = table.remove("env") else {
            return None;
        };
        return table.is_empty().then_some(Value::Variable(name));
    }
    if let toml::Value::String(text) = value {
        return Some(Value::Literal(text));
    }
    None
}

fn read(path: &Path) -> Result<Described, McpError> {
    let failed = |source| McpError::Read {
        path: path.to_owned(),
        source,
    };
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Described::default()),
        Err(error) => return Err(failed(error)),
    };
    let entries: BTreeMap<String, Entry> = toml::from_str(&text).map_err(|error| {
        let line = line(&text, &error);
        McpError::Parse {
            path: path.to_owned(),
            line,
            why: why(&error, text.lines().nth(line - 1).unwrap_or_default()),
        }
    })?;
    let literal = entries.values().any(|entry| {
        let values = entry.env.iter().chain(&entry.headers);
        values
            .flat_map(|values| &values.0)
            .any(|value| matches!(value.1, Value::Literal(_)))
    });
    let mode = fs::metadata(path).map_err(failed)?.permissions().mode();
    let servers = entries
        .into_iter()
        .map(|(name, entry)| server(path, name, entry));
    Ok(Described {
        servers: servers.collect::<Result<_, _>>()?,
        exposed: literal && mode & 0o044 != 0,
    })
}

fn server(path: &Path, name: String, entry: Entry) -> Result<(Name, Server), McpError> {
    let server = match entry {
        Entry {
            command: Some(command),
            args,
            env,
            url: None,
            headers: None,
        } => Ok(Server::local(
            command,
            args.unwrap_or_default(),
            env.unwrap_or_default().0,
        )),
        Entry {
            command: None,
            args: None,
            env: None,
            url: Some(url),
            headers,
        } => Server::remote(&url, headers.unwrap_or_default().0),
        Entry { .. } => {
            return Err(McpError::Kind {
                path: path.to_owned(),
                name,
            });
        }
    };
    server
        .and_then(|server| Ok((Name::new(&name)?, server)))
        .map_err(|source| McpError::Server {
            path: path.to_owned(),
            name,
            source,
        })
}

/// The line of `text` that `error` is about. Its own text would quote that line.
fn line(text: &str, error: &toml::de::Error) -> usize {
    let start = error.span().map_or(0, |span| span.start);
    let before = text.bytes().take(start);
    before.filter(|byte| *byte == b'\n').count() + 1
}

/// What is wrong in `line`, without the string that serde quotes when it expected something else.
fn why(error: &toml::de::Error, line: &str) -> String {
    let message = error.message();
    // `[grep.app]`, from someone who names a server after its site.
    if message.starts_with("unknown field ") && line.trim_start().starts_with('[') {
        return format!("{message}. The name of a server has no dot");
    }
    match message.rsplit_once(", expected ") {
        Some((found, expected)) if found.starts_with("invalid type: string ") => {
            format!("invalid type: string, expected {expected}")
        }
        _ => message.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::{error::Error as _, fs, os::unix::fs::PermissionsExt as _};

    use tempfile::TempDir;

    use super::{Described, McpError};

    const MARKER: &str = "s3cret";

    /// Reads a file that holds `text` and that `mode` opens to others, or none at all.
    fn read(text: Option<&str>, mode: u32) -> Result<Described, McpError> {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join("mcp.toml");
        if let Some(text) = text {
            fs::write(&path, text).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        }
        super::read(&path)
    }

    #[test]
    fn no_file_and_an_empty_one_have_no_server() {
        for text in [None, Some("")] {
            let read = read(text, 0o644).unwrap();
            assert!(read.servers.is_empty() && !read.exposed);
        }
    }

    #[test]
    fn a_server_is_local_or_remote_and_shows_no_value() {
        let text = format!(
            r#"
            [docs]
            command = "npx"
            args = ["-y", "{MARKER}"]
            env = {{ API_KEY = "{MARKER}", OTHER = {{ env = "FROM" }} }}
            [notion-2]
            url = "https://mcp.notion.com/{MARKER}"
            headers = {{ Authorization = {{ env = "NOTION_AUTH" }}, X = "{MARKER}" }}
            [bare]
            command = "server"
        "#
        );
        let read = read(Some(&text), 0o600).unwrap();
        let shown = format!("{read:?}");
        for part in ["npx", "API_KEY", "FROM", "mcp.notion.com", "NOTION_AUTH"] {
            assert!(shown.contains(part), "{shown}");
        }
        assert!(!shown.contains(MARKER), "{shown}");
        let names: Vec<&str> = read.servers.keys().map(super::Name::as_str).collect();
        assert_eq!(names, ["bare", "docs", "notion-2"]);
    }

    #[test]
    fn a_value_that_others_can_read_is_reported() {
        let literal = "[a]\nurl = 'http://a'\nheaders = { X = 'x' }";
        let variable = "[a]\nurl = 'http://a'\nheaders = { X = { env = 'X' } }";
        for (text, mode, exposed) in [
            (literal, 0o644, true),
            (literal, 0o640, true),
            (literal, 0o600, false),
            (variable, 0o644, false),
            ("[a]\ncommand = 'a'\nenv = { X = 'x' }", 0o604, true),
            ("[a]\ncommand = 'a'", 0o644, false),
        ] {
            let read = read(Some(text), mode).unwrap();
            assert_eq!(read.exposed, exposed, "{text} {mode:o}");
        }
    }

    #[test]
    fn an_error_names_what_is_wrong_and_no_value() {
        let secret = format!("'{MARKER}'");
        for (text, said) in [
            ("[a]\ncomand = 'x'", "line 2: unknown field `comand`"),
            (
                "[a]\nurl = 'http://a'\n[grep.app]\nurl = 'http://b'",
                "line 3: unknown field `app`, expected one of `command`, `args`, `env`, `url`, `headers`. The name of a server has no dot",
            ),
            (
                "['grep.app']\nurl = 'http://a'",
                "\"grep.app\" is not a name",
            ),
            ("[a]", "\"a\" takes `command`"),
            ("[a]\ncommand = 'x'\nurl = 'http://a'", "\"a\" takes"),
            ("[a]\ncommand = 'x'\nheaders = {}", "\"a\" takes"),
            ("[a]\nurl = 'http://a'\nenv = {}", "\"a\" takes"),
            ("[a]\nurl = 'http://a'\nargs = []", "\"a\" takes"),
            ("[a_b]\ncommand = 'x'", "\"a_b\" is not a name"),
            ("[a]\nurl = 'ftp://a'", "not an http or https URL"),
            (
                "[a]\nurl = 'http://a'\nheaders = { 'a b' = SECRET }",
                "\"a b\"",
            ),
            (
                "[a]\nurl = 'http://a'\nheaders = { X = \"s3cret\\n\" }",
                "\"X\"",
            ),
            (
                "[a]\ncommand = 'x'\nenv = SECRET",
                "line 3: `env` and `headers` are",
            ),
            (
                "[a]\ncommand = 'x'\nenv = { A = [SECRET] }",
                "line 3: a value is",
            ),
            (
                "[a]\ncommand = 'x'\nenv = { A = { en = SECRET } }",
                "a value is",
            ),
            (
                "[a]\ncommand = 'x'\nenv = { A = { env = 'B', or = SECRET } }",
                "a value is",
            ),
            ("[a]\ncommand = 'x'\nenv = { A = s3cret }", "line 3"),
            ("[a]\ncommand = 'x'\nenv = { A = 's3cret }", "line 3"),
            (
                "[a]\ncommand = 'x'\nenv = { A = SECRET, A = SECRET }",
                "line 3",
            ),
            ("[a]\ncommand = 'x'\nargs = SECRET", "expected a sequence"),
            (
                "token = SECRET",
                "line 1: invalid type: string, expected a table",
            ),
        ] {
            let error = read(Some(&text.replace("SECRET", &secret)), 0o600).unwrap_err();
            let mut shown = format!("{error} {error:?}");
            if let Some(cause) = error.source() {
                shown = format!("{shown} {cause}");
            }
            assert!(
                shown.contains("mcp.toml") && shown.contains(said),
                "{shown}"
            );
            assert!(!shown.contains(MARKER), "{shown}");
            let dot = text.contains("[grep.app]");
            assert_eq!(shown.contains("has no dot"), dot, "{shown}");
        }
    }

    #[test]
    fn a_file_that_cannot_be_read_is_an_error() {
        let directory = TempDir::new().unwrap();
        let error = super::read(directory.path()).unwrap_err();
        assert!(matches!(error, McpError::Read { .. }));
    }
}
