// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Version 1: a line for the session, then one per entry, or `{"head": 12}`, which moves the head.

use std::collections::BTreeMap;

use serde_json::{json, value::RawValue};

use crate::{NewSession, Stored};

/// The version the first line of a file gives.
pub(super) const VERSION: i64 = 1;

/// An entry as its line holds it.
#[derive(Debug)]
pub(crate) struct Entry<'a> {
    pub(crate) parent: Option<i64>,
    /// Seconds since 1970.
    pub(crate) created_at: u64,
    pub(crate) kind: &'a str,
    pub(crate) body: &'a RawValue,
}

/// A line after the first.
#[derive(Debug)]
pub(super) enum Line<'a> {
    Entry(i64, Entry<'a>),
    Head(i64),
}

/// The first line.
pub(crate) fn header(session: &NewSession<'_>, created_at: u64) -> String {
    let NewSession {
        id,
        uuid,
        cwd,
        system,
        tools,
    } = *session;
    let (cwd, system) = (json!(cwd), json!(system));
    one_line(&format!(
        r#"{{"version":{VERSION},"id":{id},"uuid":"{uuid}","cwd":{cwd},"created_at":{created_at},"system":{system},"tools":{tools}}}"#
    ))
}

/// The line of an entry.
pub(crate) fn entry(id: i64, entry: &Entry<'_>) -> String {
    let Entry {
        parent,
        created_at,
        kind,
        body,
    } = *entry;
    let parent = json!(parent);
    one_line(&format!(
        r#"{{"id":{id},"parent":{parent},"created_at":{created_at},"{kind}":{body}}}"#
    ))
}

/// The line that moves the head.
pub(crate) fn head(id: i64) -> String {
    one_line(&format!(r#"{{"head":{id}}}"#))
}

/// What the first line says the session is stored with.
pub(super) fn session(header: &[u8]) -> Option<Stored> {
    let fields: BTreeMap<&str, &RawValue> = serde_json::from_slice(header).ok()?;
    let text = |name: &str| serde_json::from_str::<String>(fields.get(name)?.get()).ok();
    Some(Stored {
        uuid: text("uuid")?,
        cwd: text("cwd")?,
        system: text("system")?,
        tools: fields.get("tools")?.get().to_owned(),
    })
}

/// A line break in JSON is only ever between two tokens: inside a string it is escaped.
fn one_line(json: &str) -> String {
    let mut line = json.replace(['\n', '\r'], " ");
    line.push('\n');
    line
}

/// What a line after the first says, if it is one of this version.
pub(super) fn line(json: &[u8]) -> Option<Line<'_>> {
    let mut fields: BTreeMap<&str, &RawValue> = serde_json::from_slice(json).ok()?;
    if let Some(head) = fields.remove("head") {
        return serde_json::from_str(head.get()).ok().map(Line::Head);
    }
    let id: i64 = serde_json::from_str(fields.remove("id")?.get()).ok()?;
    let parent: Option<i64> = serde_json::from_str(fields.remove("parent")?.get()).ok()?;
    let created_at: u64 = serde_json::from_str(fields.remove("created_at")?.get()).ok()?;
    let (kind, body) = fields.pop_first()?;
    let entry = Entry {
        parent,
        created_at,
        kind,
        body,
    };
    fields.is_empty().then_some(Line::Entry(id, entry))
}
