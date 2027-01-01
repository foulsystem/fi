// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The tools of a session, and how a call of one runs.

use std::{
    error::Error,
    fs::File,
    future,
    io::{self, Write as _},
    iter, mem,
    ops::Range,
    os::unix::fs::OpenOptionsExt as _,
    path::{Path, PathBuf},
    sync::{
        self, Arc, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use fi_core::{Call, Cancel, Content, Effect, Entry, Lines, Part, ToolOutput, ToolSpec, Tools};
use fi_extension::{Extensions, Tool, ToolCall};
use fi_nu::{Ended, Nu, NuError};
use fi_store::{Checkout, Session};
use fi_tools::{Changed, Contents, EditError, LineCount, Looks, ReadError, Shown, WriteError};
use serde_json::{Value, json, value::to_raw_value};
use tokio::{sync::Mutex, time};

use crate::{
    git::{Review, ReviewError, Workspace},
    input::{self, EDIT, Input, InputError, NU, READ, TIMEOUT, WRITE},
    messages::{TOLD, UserCommand},
    output::{WHOLE, limited},
};

/// The size of the output above which a command is stopped, so that it cannot fill the disk.
const MOST_OUTPUT: u64 = 1024 * 1024 * 1024;
/// How often the size of the output is looked at.
const LOOK: Duration = Duration::from_millis(250);
/// What the description of `nu` adds to the guide of Nushell: `recall` is a command of fi.
const RECALL: &str = "`recall 'regex'` searches earlier entries of this session, ignoring \
                      case, and returns a table. `recall 1253` shows one in full. \
                      `recall --all 'words'` searches all sessions, and `recall --all 1253` shows an entry of any of them.";
/// The line that ends the output of a cancelled command.
pub(crate) const CANCELLED: &str = "cancelled by user";
/// How the line that says the shell is new starts.
const NEW_SHELL: &str = "new shell in ";

/// Why a call gave no result of its own. The model reads it.
#[derive(Debug, thiserror::Error)]
enum ToolError {
    #[error(transparent)]
    Input(#[from] InputError),
    #[error("cannot create the output file {}", path.display())]
    Create {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error(transparent)]
    Run(NuError),
    #[error("cannot read the output {}", path.display())]
    Output {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error(transparent)]
    Read(#[from] ReadError),
    #[error(transparent)]
    Edit(#[from] EditError),
    #[error(transparent)]
    Write(#[from] WriteError),
}

/// The tools of the sessions that some extensions serve.
#[derive(Debug)]
pub struct ToolList {
    /// The tools, as a new session stores them.
    pub specs: Vec<ToolSpec>,
    /// What the user has to know: each tool that is not the one its name says, one line each.
    pub clashes: Vec<String>,
}

/// The tools of fi, then those of `extensions`. One named like a tool of fi takes its place, and
/// of two extensions with the same name the first has it. The case of a name does not count, as
/// with a login the names are matched without it.
///
/// # Errors
///
/// When a schema cannot be written as JSON.
pub fn tools(extensions: &Extensions) -> Result<ToolList, serde_json::Error> {
    let mut specs: Vec<ToolSpec> = own()?;
    let mut clashes: Vec<String> = Vec::new();
    // The extension of each tool, or `None` for one of fi.
    let mut owners: Vec<Option<&str>> = vec![None; specs.len()];
    for (extension, tool) in extensions.tools() {
        let name = &tool.spec.name;
        let mut listed = specs.iter_mut().zip(&mut owners);
        match listed.find(|one| one.0.name.eq_ignore_ascii_case(name)) {
            Some((_, &mut Some(first))) => clashes.push(format!(
                "tool not used: `{name}` of {extension}: {first} has one"
            )),
            Some((spec, owner)) => {
                *spec = tool.spec.clone();
                *owner = Some(extension);
                clashes.push(format!("{extension} replaces the tool `{name}`"));
            }
            None => {
                specs.push(tool.spec.clone());
                owners.push(Some(extension));
            }
        }
    }
    Ok(ToolList { specs, clashes })
}

/// The tools of fi.
fn own() -> Result<Vec<ToolSpec>, serde_json::Error> {
    let timeout = format!(
        "Stop the command after this many seconds. Default: {}.",
        TIMEOUT.as_secs()
    );
    let text = json!({"type": "string"});
    let number = json!({"type": "integer", "minimum": 1_u64});
    let edit = json!({
        "type": "object",
        "properties": {"old": text, "new": text},
        "required": ["old", "new"],
        "additionalProperties": false,
    });
    Ok(vec![
        spec(
            NU,
            &format!("{}\n{RECALL}\n", fi_nu::GUIDE),
            &json!({
                "command": text,
                "timeout_secs": {"type": "integer", "minimum": 1_u64, "description": timeout},
            }),
            &["command"],
        )?,
        spec(
            READ,
            "Reads a file: whole lines of text, up to 16 KiB a call, or an image or a PDF. \
             `offset` is the first line, `limit` the number of lines. `already shown` in the \
             first text lists lines left out because you saw them, at the numbers after `as` if \
             they moved, and the same call again returns everything. fi itself, not the user, \
             adds `<path> changed` to a result or a message, for a file that is no longer as you \
             saw it. A relative path starts at the working directory given in the system prompt.",
            &json!({"path": text, "offset": number, "limit": number}),
            &["path"],
        )?,
        spec(
            EDIT,
            "Replaces pieces of a file. Each `old` is the exact text, there once in the file as \
             it is before the call; edits do not overlap. If one is wrong, nothing changes. A \
             relative path starts at the working directory given in the system prompt.",
            &json!({"path": text, "edits": {"type": "array", "items": edit, "minItems": 1_u64}}),
            &["path", "edits"],
        )?,
        spec(
            WRITE,
            "Creates or replaces a file, and creates its directories. A relative path starts at \
             the working directory given in the system prompt.",
            &json!({"path": text, "content": text}),
            &["path", "content"],
        )?,
    ])
}

/// The script that defines `recall` for session `session`.
fn recall(fi: &Path, session: i64) -> String {
    // A path that is not UTF-8 makes `recall` say that there is no such program.
    let fi = fi.to_string_lossy();
    // A raw string ends at a quote followed by as many `#` as it starts with.
    let mut hashes = "#".to_owned();
    while fi.contains(&format!("'{hashes}")) {
        hashes.push('#');
    }
    // The path last, so that nothing in it is replaced.
    include_str!("recall.nu")
        .replace("@session@", &session.to_string())
        .replace("@fi@", &format!("r{hashes}'{fi}'{hashes}"))
}

/// A tool that takes an object of `properties`, of which `required` must be given.
fn spec(
    name: &str,
    description: &str,
    properties: &Value,
    required: &[&str],
) -> Result<ToolSpec, serde_json::Error> {
    let input = json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    });
    Ok(ToolSpec {
        name: name.to_owned(),
        description: description.to_owned(),
        input: to_raw_value(&input)?,
        deferred: false,
    })
}

/// What the model has seen of files, and what they looked like then.
#[derive(Debug, Default)]
struct Files {
    shown: Shown,
    looks: Looks,
}

/// The tools of a session.
#[derive(Debug)]
pub struct Toolbox {
    specs: Vec<ToolSpec>,
    /// Held during each call of a tool of fi, whichever it is: one at a time, each starts from what
    /// the last one left.
    shell: Mutex<Nu>,
    files: sync::Mutex<Files>,
    /// Whether `read` leaves out the lines the model has seen.
    skip_shown: bool,
    extensions: Arc<Extensions>,
    /// The number of the session, which the tools of extensions get.
    session: i64,
    /// Where the full output of each call is saved.
    directory: PathBuf,
    /// Its directory is where a relative path starts.
    workspace: Workspace,
    /// The repository of the snapshots of the files, which one call at a time writes.
    snapshot: Arc<Mutex<PathBuf>>,
    /// What the entries of the session say is checked out.
    checkout: Checkout,
    /// Whether the next command that runs has to say that the shell is new.
    new_shell: AtomicBool,
}

impl Toolbox {
    /// Starts a Nushell in the directory of `workspace`, with its variables and no other, and
    /// `recall`, which reads `session` through the binary at `fi`. The full output of each call is
    /// saved in the directory of the session. The external commands go through `extensions`, whose
    /// tools come before those of fi. In a `resumed` session, the first command that runs says that
    /// what earlier ones left in the shell is gone. `read` leaves out the lines the model has seen
    /// when `skip_shown`.
    ///
    /// # Errors
    ///
    /// When Nushell does not start.
    pub fn new(
        session: &Session,
        fi: &Path,
        workspace: Workspace,
        extensions: Arc<Extensions>,
        resumed: bool,
        skip_shown: bool,
    ) -> Result<Self, NuError> {
        let recall = recall(fi, session.id());
        let shell = Nu::new(workspace.directory(), workspace.env(), &recall)?;
        Ok(Self {
            specs: tools(&extensions).map_err(io::Error::from)?.specs,
            shell: Mutex::new(shell),
            files: sync::Mutex::default(),
            skip_shown,
            extensions,
            session: session.id(),
            directory: session.directory().to_owned(),
            snapshot: Arc::new(Mutex::new(session.directory().join("snapshot"))),
            workspace,
            checkout: session.checkout(),
            new_shell: AtomicBool::new(resumed),
        })
    }

    /// Runs `tool`, that of an extension. Its texts are cut as an output of `nu` is, and an image
    /// that the API would refuse becomes a text that says so.
    async fn provided(
        &self,
        tool: &Tool,
        call: &Call,
        cancel: &Cancel,
    ) -> Result<ToolOutput, ToolError> {
        input::fields(call.input.get())?;
        let mut output = (tool.run)(ToolCall {
            call: call.clone(),
            cancel: cancel.clone(),
            session: self.session,
        })
        .await;
        for content in &mut output.content {
            match *content {
                Content::Text(ref mut text) => *text = self.cut(mem::take(text)),
                Content::Media {
                    ref mut mime,
                    ref data,
                } => match fi_tools::media(data) {
                    // The one it was sent with may be wrong.
                    Ok(found) => found.clone_into(mime),
                    Err(error) => {
                        *content = Content::Text(format!("image left out: {}", explain(&error)));
                    }
                },
            }
        }
        Ok(output)
    }

    /// `text` as an output of `nu` is sent: a long one is saved, and only its ends are kept.
    pub(crate) fn cut(&self, text: String) -> String {
        if u64::try_from(text.len()).is_ok_and(|length| length <= WHOLE) {
            return text;
        }
        let cut = || -> Result<String, ToolError> {
            let (path, mut file) = create_output(&self.directory)?;
            file.write_all(text.as_bytes())
                .and_then(|()| limited(&path))
                .map_err(|source| ToolError::Output { path, source })
        };
        // Better long than lost.
        cut().unwrap_or(text)
    }

    /// Asks git what is checked out, which the entries stored from now on say.
    pub(crate) async fn look(&self) {
        self.checkout.set(self.workspace.commit().await);
    }

    /// Takes the base of the next review.
    pub(crate) async fn keep(&self) {
        let own = self.snapshot.lock().await;
        self.workspace.keep(&own).await;
    }

    /// What changed in the files since the last prompt started. It does not borrow the tools, so
    /// that fi can go on meanwhile.
    ///
    /// # Errors
    ///
    /// When git fails, is too slow, or the snapshot cannot be written.
    pub fn review(&self) -> impl Future<Output = Result<Review, ReviewError>> + Send + 'static {
        let workspace = self.workspace.clone();
        let snapshot = Arc::clone(&self.snapshot);
        async move { workspace.review(&snapshot.lock().await).await }
    }

    fn files(&self) -> MutexGuard<'_, Files> {
        // A panic left a state that is at worst out of date, which costs a longer `read`.
        self.files.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes what the model has seen of files from the entries of a session, oldest first.
    pub fn restore(&self, entries: &[Entry]) {
        *self.files() = Files::default();
        let mut parts: &[Part] = &[];
        for entry in entries {
            match *entry {
                Entry::User(ref content) => self.noted(content),
                Entry::Assistant {
                    parts: ref answered,
                    ..
                } => parts = answered,
                Entry::Results(ref results) => {
                    for result in results {
                        let call = parts.iter().find_map(|part| match *part {
                            Part::Call(ref call) if call.id == result.call => Some(call),
                            Part::Call(_) | Part::Text(_) => None,
                        });
                        if let Some(call) = call {
                            self.learn(call, &result.content, result.failed);
                        }
                    }
                }
                // The text is no longer in the context.
                Entry::Compaction(_) => *self.files() = Files::default(),
                Entry::Effort(_) | Entry::Report(_) => {}
            }
        }
    }

    /// The notes of the files that are no longer as the model saw them.
    pub(crate) fn notes(&self) -> Vec<Content> {
        let files = &mut *self.files();
        let cwd = self.workspace.directory();
        fi_tools::notes(&files.shown, &mut files.looks, cwd, self.skip_shown)
            .into_iter()
            .map(Content::Text)
            .collect()
    }

    /// Takes the notes of a stored message or result: every text after the first, and after those of
    /// the commands of the user that follow it.
    pub(crate) fn noted(&self, content: &[Content]) {
        let texts: Vec<&str> = content
            .iter()
            .skip(1)
            .filter_map(|content| match *content {
                Content::Text(ref text) => Some(text.as_str()),
                Content::Media { .. } => None,
            })
            // Only here: the text of a file in a note may start the same way.
            .skip_while(|text| text.starts_with(TOLD))
            .collect();
        self.files().shown.noted(self.workspace.directory(), &texts);
    }

    /// Takes what is stored for a call, live or from the entries.
    fn learn(&self, call: &Call, content: &[Content], failed: bool) {
        // What it did to files shows when they are looked at.
        if self.extensions.tool(&call.name).is_some() {
            return;
        }
        // A call that was refused for its input did nothing.
        let Ok(input) = Input::parse(&call.name, call.input.get()) else {
            return;
        };
        match input {
            Input::Nu { .. } => self.noted(content),
            // A refused `write` has notes.
            Input::Write { .. } if failed => self.noted(content),
            Input::Read { .. } | Input::Edit { .. } if failed => {}
            Input::Read {
                path,
                offset,
                limit,
            } => {
                let path = self.workspace.directory().join(path);
                let mut files = self.files();
                match *content {
                    [Content::Text(ref status), Content::Text(ref text)] => {
                        files.shown.saw(&path, offset, limit, status, text);
                    }
                    // An image or a PDF is no part of the state: what was known of the file
                    // is not what it holds now, and keeping it would refuse a `write` for ever.
                    _ => files.shown.forget(&path),
                }
            }
            Input::Edit { path, edits } => {
                let path = self.workspace.directory().join(path);
                self.files().shown.edited(&path, &edits);
            }
            Input::Write { path, content } => {
                let path = self.workspace.directory().join(path);
                self.files().shown.wrote(&path, &content);
            }
        }
    }

    async fn call(&self, call: &Call, cancel: &Cancel) -> Result<ToolOutput, ToolError> {
        let mut shell = self.shell.lock().await;
        match Input::parse(&call.name, call.input.get())? {
            Input::Nu { command, timeout } => self.nu(&mut shell, &command, timeout, cancel).await,
            Input::Read {
                path,
                offset,
                limit,
            } => {
                let files = self.files();
                let shown = self.skip_shown.then_some(&files.shown);
                let path = self.workspace.directory().join(path);
                let content = match fi_tools::read(&path, offset, limit, shown)? {
                    Contents::Text { status, text } => {
                        vec![Content::Text(status), Content::Text(text)]
                    }
                    Contents::Media { mime, data } => vec![Content::Media {
                        mime: mime.to_owned(),
                        data,
                    }],
                };
                Ok(ToolOutput {
                    content,
                    failed: false,
                    effect: Effect::Ran,
                })
            }
            Input::Edit { path, edits } => {
                let done = fi_tools::edit(&self.workspace.directory().join(path), &edits)?;
                Ok(edited(done))
            }
            Input::Write { path, content } => {
                let cwd = self.workspace.directory();
                let path = cwd.join(path);
                let unseen = fi_tools::unseen(&self.files().shown, cwd, &path, self.skip_shown);
                if let Some(note) = unseen {
                    return Ok(unwritten(note));
                }
                Ok(edited(fi_tools::write(&path, &content)?))
            }
        }
    }

    async fn nu(
        &self,
        nu: &mut Nu,
        command: &str,
        timeout: Duration,
        cancel: &Cancel,
    ) -> Result<ToolOutput, ToolError> {
        let externals = nu.externals(command);
        let source = tokio::select! {
            biased;
            () = cancelled(cancel) => return Ok(refused(CANCELLED.to_owned())),
            source = self.changed(command, &externals) => source,
        };
        let (mut text, failed) = self.execute(nu, &source, Some(timeout), cancel).await?;
        if self.new_shell.swap(false, Ordering::Relaxed) {
            let cwd = self.workspace.directory().display();
            text =
                format!("{NEW_SHELL}{cwd}: earlier variables, definitions and cd are gone\n{text}");
        }
        let mut output = reply(text, failed);
        output.content.extend(self.notes());
        Ok(output)
    }

    /// Runs `source` in the shell. Its output is saved in the directory of the session, and returned
    /// cut, followed by why it was stopped, with whether it failed.
    async fn execute(
        &self,
        nu: &mut Nu,
        source: &str,
        timeout: Option<Duration>,
        cancel: &Cancel,
    ) -> Result<(String, bool), ToolError> {
        let (path, log) = create_output(&self.directory)?;
        let watched: File = log
            .try_clone()
            .map_err(|source| ToolError::Run(source.into()))?;
        let mut why: Option<String> = None;
        let stop = async { why = Some(must_stop(cancel, timeout, &watched).await) };
        let ended = nu.run(source, log, stop).await.map_err(ToolError::Run)?;
        let mut text = limited(&path).map_err(|source| ToolError::Output { path, source })?;
        if let Some(why) = why {
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&why);
        }
        Ok((text, ended != Ended::Done))
    }

    /// Runs a command of the user in the shell of the model, once the call that runs is done. It has
    /// no time limit, goes through no extension, and no file is looked at after it. `None` when it is
    /// cancelled before it runs.
    ///
    /// Once it runs, stop it with `cancel`: dropping the future would leave its processes running.
    pub async fn user_command(&self, command: &str, cancel: &Cancel) -> Option<UserCommand> {
        let mut shell = tokio::select! {
            biased;
            () = cancelled(cancel) => return None,
            shell = self.shell.lock() => shell,
        };
        let (output, failed) = self
            .execute(&mut shell, command, None, cancel)
            .await
            .unwrap_or_else(|error| (explain(&error), true));
        Some(UserCommand {
            command: command.to_owned(),
            output,
            failed,
        })
    }

    /// `source` with what the extensions make of its external commands, at `externals`.
    async fn changed(&self, source: &str, externals: &[Range<usize>]) -> String {
        let mut changed = source.to_owned();
        // From the last, so that a change moves none of those still to do.
        for range in externals.iter().rev() {
            if let Some(command) = source.get(range.clone()) {
                let new = self.extensions.command(command.to_owned()).await;
                if new != command {
                    put(&mut changed, range, &new);
                }
            }
        }
        changed
    }
}

/// Puts `command` in place of the external command at `range`. It gets a `^` if that had none, so
/// that it cannot name a command of Nushell.
pub(crate) fn put(source: &mut String, range: &Range<usize>, command: &str) {
    if let Some(before) = source.get(..range.start) {
        let caret = if before.ends_with('^') { "" } else { "^" };
        source.replace_range(range.clone(), &format!("{caret}{command}"));
    }
}

impl Tools for Toolbox {
    fn specs(&self) -> &[ToolSpec] {
        &self.specs
    }

    async fn run(&self, call: &Call, cancel: &Cancel) -> ToolOutput {
        let provided = self.extensions.tool(&call.name);
        let output = match provided {
            Some(tool) => self.provided(tool, call, cancel).await,
            None => self.call(call, cancel).await,
        };
        // The `read` of fi changes nothing.
        if provided.is_some() || call.name != READ {
            self.look().await;
        }
        output.unwrap_or_else(|error| reply(explain(&error), true))
    }

    fn seen(&self, call: &Call, output: &ToolOutput) {
        self.learn(call, &output.content, output.failed);
    }
}

/// The result of a `write` over a file that changed since the model saw it: `note`, after why
/// nothing was written.
fn unwritten(note: Vec<String>) -> ToolOutput {
    // A note with a text is two texts.
    let next = if note.len() > 1 {
        "The change is below: the same call now replaces the file."
    } else {
        "Read all of it before you write it."
    };
    let why = format!("not written: the file changed since it was last seen. {next}");
    let mut output = reply(why, true);
    output.content.extend(note.into_iter().map(Content::Text));
    output
}

/// What the command of `nu` printed, of the text sent for it: without the line on a new shell.
pub(crate) fn printed(sent: &str) -> &str {
    let rest = sent.starts_with(NEW_SHELL).then(|| sent.split_once('\n'));
    rest.flatten().map_or(sent, |(_, rest)| rest)
}

/// What a tool that ran says.
pub(crate) fn reply(text: String, failed: bool) -> ToolOutput {
    ToolOutput {
        content: vec![Content::Text(text)],
        failed,
        effect: Effect::Ran,
    }
}

/// Why a call did not run.
pub(crate) fn refused(why: String) -> ToolOutput {
    ToolOutput {
        effect: Effect::Refused,
        ..reply(why, true)
    }
}

/// The result of an `edit` or a `write`.
fn edited(done: Changed) -> ToolOutput {
    let mut output = reply(done.said, false);
    if let Some(LineCount { added, removed }) = done.lines {
        output.effect = Effect::Changed(Lines { added, removed });
    }
    output
}

/// An error and its causes, in one line.
fn explain(error: &dyn Error) -> String {
    let chain: Vec<String> = iter::successors(Some(error), |cause| (*cause).source())
        .map(ToString::to_string)
        .collect();
    chain.join(": ")
}

/// Creates the first free `<n>.txt` of `directory`, for appending.
fn create_output(directory: &Path) -> Result<(PathBuf, File), ToolError> {
    let mut number: u64 = 0;
    loop {
        number = number.saturating_add(1);
        let path = directory.join(format!("{number}.txt"));
        let new = File::options()
            .append(true)
            .create_new(true)
            .mode(0o600)
            .open(&path);
        match new {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(source) => return Err(ToolError::Create { path, source }),
        }
    }
}

/// Completes when the user cancels.
pub(crate) async fn cancelled(cancel: &Cancel) {
    // A dropped sender cancels too, so its error is the same answer.
    drop(cancel.clone().wait_for(|stop| *stop).await);
}

/// Completes when a command must stop, with the line that says why.
async fn must_stop(cancel: &Cancel, timeout: Option<Duration>, log: &File) -> String {
    let timed_out = async {
        match timeout {
            Some(timeout) => {
                time::sleep(timeout).await;
                format!("timed out after {} s", timeout.as_secs())
            }
            None => future::pending().await,
        }
    };
    tokio::select! {
        biased;
        () = cancelled(cancel) => CANCELLED.to_owned(),
        why = timed_out => why,
        () = overflows(log) => "stopped: more than 1 GiB of output".to_owned(),
    }
}

/// Completes when `log` passes [`MOST_OUTPUT`].
async fn overflows(log: &File) {
    let mut look = time::interval(LOOK);
    while !log.metadata().is_ok_and(|log| log.len() > MOST_OUTPUT) {
        look.tick().await;
    }
}

#[cfg(test)]
mod tests;
