// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The lines of `fi entries`: one for the session, one per entry, then `{"head": 12}`.

use serde_json::{json, value::RawValue};

use crate::NewSession;

/// The version the first line gives.
const VERSION: i64 = 1;

/// An entry as its line holds it.
#[derive(Debug)]
pub(crate) struct Entry<'a> {
    pub(crate) parent: Option<i64>,
    /// Milliseconds since 1970.
    pub(crate) created_at: u64,
    pub(crate) kind: &'a str,
    pub(crate) body: &'a RawValue,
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

/// The line that says where the head is.
pub(crate) fn head(id: i64) -> String {
    one_line(&format!(r#"{{"head":{id}}}"#))
}

/// A line break in JSON is only ever between two tokens: inside a string it is escaped.
fn one_line(json: &str) -> String {
    let mut line = json.replace(['\n', '\r'], " ");
    line.push('\n');
    line
}
