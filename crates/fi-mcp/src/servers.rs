// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The servers of a process, and the calls to them.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    error::Error,
    fmt,
    fs::{DirBuilder, File},
    io, iter,
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use fi_core::{Cancel, Content, Effect, ToolOutput, ToolSpec};
use fi_extension::{Extension, Tool, ToolCall, hook};
use http::{HeaderName, HeaderValue, Uri};
use rmcp::{
    Peer, RoleClient, ServiceError,
    model::{
        CallToolRequestParams, ClientCapabilities, ClientConfig, Implementation, JsonObject,
        ProtocolVersion,
    },
    service::{ClientInitializeError, ClientLifecycleMode, ClientServiceExt as _, RunningService},
    transport::{
        StreamableHttpClientTransport, TokioChildProcess,
        streamable_http_client::{StreamableHttpClientTransportConfig, StreamableHttpError},
    },
};
use tokio::{process::Command, sync::Mutex, task, task::JoinSet, time};
use tracing::{
    Instrument as _, field, info_span, instrument::WithSubscriber as _, subscriber::NoSubscriber,
};

use crate::{Name, Server, Value, definition, server::Kind};

/// How long a server has to connect and to list its tools. `rmcp` waits 10 s for a server of before
/// 2026-07-28 that ignores its first request, and only then speaks the older protocol.
pub(crate) const CONNECT: Duration = Duration::from_secs(15);
/// How long a call has, as a command of `nu`.
const CALL: Duration = Duration::from_mins(10);

/// The most characters of an error that are shown.
const MOST_SAID: usize = 300;

/// Looks up a variable of fi.
type Lookup = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// What the servers get of fi.
pub struct Host {
    /// The variables of commands, which are all that a local server gets beside its own.
    pub env: Vec<(String, String)>,
    /// Looks up a variable of fi, for a [`Value::Variable`].
    pub variable: Lookup,
    /// Where local servers start.
    pub directory: PathBuf,
    /// Where the standard error of each local server goes, as `<server>.log`. Created with the first.
    pub logs: PathBuf,
}

impl fmt::Debug for Host {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Host")
            .field("directory", &self.directory)
            .field("logs", &self.logs)
            .finish_non_exhaustive()
    }
}

/// Why a server is not connected.
#[derive(Debug, thiserror::Error)]
enum ConnectError {
    #[error("no list of tools after {} s", .0.as_secs())]
    Timeout(Duration),
    #[error("the variable {0} is not set, is empty or is not UTF-8")]
    Variable(String),
    #[error("the value of the header {0} has a character that HTTP does not take")]
    HeaderValue(HeaderName),
    #[error("cannot create {}", path.display())]
    Log {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("cannot start {command}")]
    Start {
        command: String,
        #[source]
        source: io::Error,
    },
    #[error("cannot connect")]
    Initialize(#[source] Box<ClientInitializeError>),
    #[error("cannot list its tools")]
    List(#[source] ServiceError),
}

/// The servers of a process, which all its sessions share.
#[derive(Debug, Clone)]
pub struct Servers(Arc<BTreeMap<Name, Arc<One>>>);

/// The tools of the servers.
#[derive(Debug, Clone, Default)]
pub struct Listed {
    /// The definitions, by server.
    pub specs: Vec<ToolSpec>,
    /// Each server and each tool left out, and why, one line each.
    pub left: Vec<String>,
}

impl Servers {
    /// Starts nothing.
    #[must_use]
    pub fn new(servers: BTreeMap<Name, Server>, host: Host) -> Self {
        Self::limited(servers, host, CONNECT)
    }

    /// [`Servers::new`], with `limit` for [`CONNECT`].
    pub(crate) fn limited(servers: BTreeMap<Name, Server>, host: Host, limit: Duration) -> Self {
        let host = Arc::new(host);
        let one = |(name, server): (Name, Server)| {
            let one = One {
                name: name.clone(),
                server: server.0,
                host: Arc::clone(&host),
                limit,
                state: Mutex::default(),
            };
            (name, Arc::new(one))
        };
        Self(Arc::new(servers.into_iter().map(one).collect()))
    }

    /// Connects to each server that has not listed its tools yet, all at once.
    pub async fn list(&self) -> Listed {
        let mut tasks: JoinSet<(Name, Listed)> = JoinSet::new();
        for one in self.0.values().cloned() {
            let listed = async move { (one.name.clone(), one.list().await) };
            tasks.spawn(listed.in_current_span());
        }
        let mut all = Listed::default();
        for listed in tasks
            .join_all()
            .await
            .into_iter()
            .collect::<BTreeMap<_, _>>()
            .into_values()
        {
            all.specs.extend(listed.specs);
            all.left.extend(listed.left);
        }
        all
    }

    /// The tools of `specs`, listed now or stored by a session. Those of a server that is not there
    /// any more are left out. A server starts at the first call of one of its tools.
    #[must_use]
    pub fn extension(&self, specs: impl IntoIterator<Item = ToolSpec>) -> Extension {
        let mut names: BTreeSet<&str> = BTreeSet::new();
        let mut tools: Vec<Tool> = Vec::new();
        for spec in specs {
            let Some((one, tool)) = definition::split(&spec.name)
                .and_then(|(server, tool)| Some((self.0.get(server)?, tool)))
            else {
                continue;
            };
            names.insert(one.name.as_str());
            let (one, tool) = (Arc::clone(one), tool.to_owned());
            tools.push(Tool::new(spec, move |call| {
                let (one, tool) = (Arc::clone(&one), tool.clone());
                async move { one.call(tool, call).await }
            }));
        }
        let names = names.into_iter().collect::<Vec<_>>().join(", ");
        let system = (!names.is_empty())
            .then(|| {
                hook(move |prompt: String| {
                    let line = format!("MCP servers: {names}. Search for their tools.");
                    async move { format!("{prompt}\n\n{line}") }
                })
            })
            .flatten();
        Extension {
            name: "mcp",
            system,
            tools,
            ..Extension::default()
        }
    }

    /// Disconnects from every server, and waits for the local ones to end.
    pub async fn close(&self) {
        let mut tasks: JoinSet<()> = JoinSet::new();
        for one in self.0.values().cloned() {
            tasks.spawn(async move { one.state.lock().await.close().await });
        }
        tasks.join_all().await;
        // A server that was still connecting is killed by a task that its future left behind.
        task::yield_now().await;
    }
}

type Client = RunningService<RoleClient, ClientConfig>;

struct One {
    name: Name,
    server: Kind,
    host: Arc<Host>,
    limit: Duration,
    /// Held to connect and to close, never during a call.
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    client: Option<Client>,
    /// What the client listed. Without it, the client is not one to call.
    listed: Option<Listed>,
}

impl fmt::Debug for One {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("One")
            .field("server", &self.server)
            .field("host", &self.host)
            .finish_non_exhaustive()
    }
}

impl State {
    /// The connection, when it can still be used.
    fn peer(&self) -> Option<Peer<RoleClient>> {
        let client = self.client.as_ref().filter(|_| self.listed.is_some())?;
        (!client.is_transport_closed()).then(|| client.peer().clone())
    }

    async fn close(&mut self) {
        self.listed = None;
        if let Some(ref mut client) = self.client {
            // Only a panic of its task is an error, and it is closed all the same.
            drop(client.close().await);
        }
        self.client = None;
    }
}

impl One {
    async fn list(&self) -> Listed {
        let mut state = self.state.lock().await;
        if state.listed.is_none()
            && let Err(error) = self.connect(&mut state).await
        {
            return Listed {
                specs: Vec::new(),
                left: vec![format!(
                    "MCP server {}: {}",
                    self.name,
                    self.explain(&error)
                )],
            };
        }
        state.listed.clone().unwrap_or_default()
    }

    async fn call(&self, tool: String, call: ToolCall) -> ToolOutput {
        let arguments: JsonObject = match serde_json::from_str(call.call.input.get()) {
            Ok(arguments) => arguments,
            Err(error) => return failed(error.to_string(), Effect::Refused),
        };
        let peer = tokio::select! {
            biased;
            () = cancelled(&call.cancel) => return failed(CANCELLED.to_owned(), Effect::Refused),
            peer = self.peer() => peer,
        };
        let peer = match peer {
            Ok(peer) => peer,
            Err(error) => return failed(self.explain(&error), Effect::Refused),
        };
        // Dropped before its end, it tells the server to stop.
        let called = peer.call_tool(CallToolRequestParams::new(tool).with_arguments(arguments));
        let why = tokio::select! {
            biased;
            () = cancelled(&call.cancel) => CANCELLED.to_owned(),
            result = time::timeout(CALL, called) => match result {
                Ok(Ok(result)) => return definition::output(result),
                // The call may have had an effect, so it is not sent again.
                Ok(Err(error)) => self.explain(&error),
                Err(_) => format!("timed out after {} s", CALL.as_secs()),
            },
        };
        failed(why, Effect::Ran)
    }

    async fn peer(&self) -> Result<Peer<RoleClient>, ConnectError> {
        let mut state = self.state.lock().await;
        match state.peer() {
            Some(peer) => Ok(peer),
            None => self.connect(&mut state).await,
        }
    }

    /// Connects, again if it was connected, and lists the tools: `rmcp` takes from the list which
    /// arguments a remote server wants in headers.
    async fn connect(&self, state: &mut State) -> Result<Peer<RoleClient>, ConnectError> {
        let span = info_span!(
            "mcp_connect",
            server = self.name.as_str(),
            failed = field::Empty,
            tools = field::Empty
        );
        // The tasks of `rmcp` would hold the current span, and those around it, open until the server ends.
        let open = self.open(state).with_subscriber(NoSubscriber::default());
        let connected = time::timeout(self.limit, open)
            .instrument(span.clone())
            .await
            .unwrap_or(Err(ConnectError::Timeout(self.limit)));
        span.record("failed", connected.is_err());
        if let Some(ref listed) = state.listed {
            span.record("tools", listed.specs.len());
        }
        connected
    }

    async fn open(&self, state: &mut State) -> Result<Peer<RoleClient>, ConnectError> {
        state.close().await;
        let version = ClientLifecycleMode::Auto {
            preferred_versions: vec![ProtocolVersion::LATEST],
            legacy_version: None,
        };
        // Without a capability, a server can ask nothing of the user or the model.
        let fi = ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new("fi", env!("CARGO_PKG_VERSION")),
        );
        let client = match self.server {
            Kind::Local {
                ref command,
                ref args,
                ref env,
            } => {
                let server = self.start(command, args, env)?;
                fi.serve_with_lifecycle(server, version).await
            }
            Kind::Remote {
                ref url,
                ref headers,
            } => {
                let server = StreamableHttpClientTransport::from_config(self.reach(url, headers)?);
                fi.serve_with_lifecycle(server, version).await
            }
        }
        .map_err(|error| ConnectError::Initialize(Box::new(error)))?;
        // Kept before it lists, so that `close` ends it even when this future is dropped.
        let peer = state.client.insert(client).peer().clone();
        let mut listed = Listed::default();
        for tool in peer.list_all_tools().await.map_err(ConnectError::List)? {
            let name = tool.name.clone();
            match definition::spec(&self.name, tool) {
                Ok(spec) => listed.specs.push(spec),
                Err(why) => listed.left.push(printable(&format!(
                    "MCP server {}: the tool {name:?} is left out: {why}",
                    self.name
                ))),
            }
        }
        state.listed = Some(listed);
        Ok(peer)
    }

    fn start(
        &self,
        command: &str,
        args: &[String],
        env: &[(String, Value)],
    ) -> Result<TokioChildProcess, ConnectError> {
        let mut process = Command::new(command);
        process
            .args(args)
            .env_clear()
            .envs(
                self.host
                    .env
                    .iter()
                    .map(|variable| (&variable.0, &variable.1)),
            )
            .current_dir(&self.host.directory)
            // When fi ends without closing it.
            .kill_on_drop(true);
        for variable in env {
            process.env(&variable.0, self.value(&variable.1)?);
        }
        let (server, _) = TokioChildProcess::builder(process)
            .stderr(self.log()?)
            .spawn()
            .map_err(|source| ConnectError::Start {
                command: command.to_owned(),
                source,
            })?;
        Ok(server)
    }

    /// The file of its standard error, emptied. A server of another fi may still write to it, so it
    /// is opened to append.
    fn log(&self) -> Result<File, ConnectError> {
        let path = self.log_path();
        let create = || {
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&self.host.logs)?;
            let file = File::options()
                .append(true)
                .create(true)
                .mode(0o600)
                .open(&path)?;
            file.set_len(0)?;
            Ok(file)
        };
        create().map_err(|source| ConnectError::Log {
            path: path.clone(),
            source,
        })
    }

    fn log_path(&self) -> PathBuf {
        self.host.logs.join(format!("{}.log", self.name))
    }

    fn reach(
        &self,
        url: &Uri,
        headers: &[(HeaderName, Value)],
    ) -> Result<StreamableHttpClientTransportConfig, ConnectError> {
        let mut sent: HashMap<HeaderName, HeaderValue> = HashMap::new();
        for header in headers {
            let name = &header.0;
            let text = self.value(&header.1)?;
            let mut text = HeaderValue::from_str(&text)
                .map_err(|_error| ConnectError::HeaderValue(name.clone()))?;
            text.set_sensitive(true);
            sent.insert(name.clone(), text);
        }
        Ok(StreamableHttpClientTransportConfig::with_uri(url.to_string()).custom_headers(sent))
    }

    fn value(&self, value: &Value) -> Result<String, ConnectError> {
        match *value {
            Value::Literal(ref text) => Ok(text.clone()),
            Value::Variable(ref name) => (self.host.variable)(name)
                .filter(|text| !text.is_empty())
                .ok_or_else(|| ConnectError::Variable(name.clone())),
        }
    }

    /// An error and its causes, in one line, and where the server may say more.
    fn explain(&self, error: &(dyn Error + 'static)) -> String {
        let mut said = printable(&causes(error).join(": "));
        // A server can answer with a whole page.
        if let Some((end, _)) = said.char_indices().nth(MOST_SAID) {
            said.truncate(end);
            said.push('…');
        }
        let log = self.log_path();
        if matches!(self.server, Kind::Local { .. })
            && log.metadata().is_ok_and(|log| log.len() > 0)
        {
            return format!("{said}. It may say more in {}", log.display());
        }
        said
    }
}

/// What `error` and its causes say. The texts of `rmcp` about its transport name Rust types, and
/// quote the URL, which can hold a secret, so what the transport says replaces them.
fn causes(error: &(dyn Error + 'static)) -> Vec<String> {
    let mut said = Vec::new();
    let mut next = Some(error);
    while let Some(error) = next {
        let initialize = error
            .downcast_ref::<Box<ClientInitializeError>>()
            .map(|error| &**error)
            .or_else(|| error.downcast_ref());
        if let Some(error) = initialize
            && let ClientInitializeError::LegacyFallbackFailed { ref fallback, .. } = *error
        {
            next = Some(&**fallback);
            continue;
        }
        if let Some(error) = initialize
            && let ClientInitializeError::TransportError { ref error, .. } = *error
        {
            said.extend(transport(&*error.error));
            break;
        }
        if let Some(error) = error.downcast_ref()
            && let ServiceError::TransportSend(ref error) = *error
        {
            said.extend(transport(&*error.error));
            break;
        }
        said.push(error.to_string());
        next = error.source();
    }
    said
}

fn transport(error: &(dyn Error + 'static)) -> Vec<String> {
    let http = error.downcast_ref::<StreamableHttpError<reqwest::Error>>();
    if let Some(http) = http
        && let StreamableHttpError::Client(ref error) = *http
    {
        let text = error.to_string();
        let text = match error.url() {
            Some(url) => text.replace(&format!(" for url ({url})"), ""),
            None => text,
        };
        let causes = iter::successors(error.source(), |cause| (*cause).source());
        return iter::once(text)
            .chain(causes.map(ToString::to_string))
            .collect();
    }
    if http.is_some_and(|http| matches!(*http, StreamableHttpError::AuthRequired(_))) {
        return vec![LOGIN.to_owned()];
    }
    vec![error.to_string()]
}

/// What a server that answers 401 wants.
const LOGIN: &str = "it wants a login, which fi cannot do yet, or a token in `headers`";

/// The output of a cancelled call.
const CANCELLED: &str = "cancelled by user";

fn failed(why: String, effect: Effect) -> ToolOutput {
    ToolOutput {
        content: vec![Content::Text(why)],
        failed: true,
        effect,
    }
}

/// `text` on one line, without what could drive a terminal: it may come from a server.
fn printable(text: &str) -> String {
    text.replace(char::is_control, " ")
}

/// Completes when the user cancels.
async fn cancelled(cancel: &Cancel) {
    // A dropped sender cancels too, so its error is the same answer.
    drop(cancel.clone().wait_for(|stop| *stop).await);
}
