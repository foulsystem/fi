// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `fi "<prompt>"`: one prompt, answered in a new session, or with `-c` or `-s` in a stored one.
//! `fi` without a prompt: a UI, in a terminal. `fi entries`, `fi search`, `fi import`, `fi rm`,
//! `fi project`, `fi models`, `fi login` and `fi logout`.

mod config;
mod import;
mod interactive;
mod login;
mod mcp;
mod models;
mod screen;
mod subagents;
mod trust;

use std::{
    env,
    error::Error,
    ffi::OsString,
    future,
    io::{self, IsTerminal as _, Write as _},
    iter,
    path::{Path, PathBuf},
    process,
    process::ExitCode,
    sync::Arc,
    task::Poll,
};

use clap::{
    CommandFactory as _, Parser, Subcommand, builder::NonEmptyStringValueParser, error::ErrorKind,
};
use fi::log::{self, Level, Log, LogError};
use fi_anthropic::{Anthropic, AnthropicError, CacheLifetime, Login, LoginError, Method};
use fi_core::{
    Catalog as _, Effort, Entry, Event, Journal as _, LoopError, Outcome, Provider as _, ToolSpec,
};
use fi_extension::{Extension, Extensions, rtk};
use fi_runtime::{
    Extended, LeftOut, Limits, Loaded, NewSession, NuError, Queue, ResumeError, StartError,
    SystemError, ToolList, Toolbox, Trust, User, Workspace,
};
use fi_store::{Hit, Project, Record, Search, Session, Store, StoreError, TagKind};
use mimalloc::MiMalloc;
use tokio::{
    signal::unix::{Signal, SignalKind, signal},
    sync::{mpsc, watch},
};

use crate::{
    config::{Config, ConfigError, CredentialChoice},
    import::{ImportArgs, ImportError},
    interactive::Interactive,
    mcp::{Listed, McpError, Servers},
    screen::Screen,
    subagents::Subagents,
    trust::TrustFileError,
};

/// Faster than the system's on large tables and JSON, and much faster than musl's on threads.
#[global_allocator]
static ALLOCATOR: MiMalloc = MiMalloc;

/// The exit code of a prompt stopped by a limit or a refusal.
const STOPPED: u8 = 3;
/// The exit code of a cancelled prompt.
const CANCELLED: u8 = 130;
/// The variables of fi that commands do not get.
const SECRETS: [&str; 2] = ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"];

/// A minimal coding agent.
#[derive(Debug, Parser)]
#[command(args_conflicts_with_subcommands = true, disable_help_subcommand = true)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,
    /// Continue the latest session of this directory.
    #[arg(short = 'c', long = "continue")]
    latest: bool,
    /// Continue this session.
    #[arg(short, long, value_name = "ID", conflicts_with = "latest")]
    session: Option<i64>,
    /// Branch the session from this entry first.
    // `requires` alone lets `-c --from` pass, since `-s` conflicts with `-c`.
    #[arg(
        long,
        value_name = "ENTRY",
        requires = "session",
        conflicts_with = "latest"
    )]
    from: Option<i64>,
    /// What to ask. Without it, in a terminal, fi asks in its UI.
    prompt: Option<String>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Sign in with a Claude subscription.
    Login {
        /// Paste a code from a page of Claude, for a machine without a browser.
        #[arg(long)]
        code: bool,
    },
    /// Forget the sign-in.
    Logout,
    /// Print a session, one JSON object per line.
    Entries {
        id: i64,
        /// ID is the number of an entry: print the session that holds it.
        #[arg(long)]
        entry: bool,
    },
    /// Search all sessions by what was written in them, the best first.
    Search(SearchArgs),
    /// Import sessions of pi.
    Import(ImportArgs),
    /// Delete a session.
    Rm { id: i64 },
    /// List the projects, or change them.
    Project {
        #[command(subcommand)]
        change: Option<ProjectChange>,
    },
    /// List the models and their prices.
    Models,
    #[command(flatten)]
    Mcp(mcp::Command),
}

/// What `fi search` searches for.
#[derive(Debug, clap::Args)]
struct SearchArgs {
    /// The words, all of them in one message of a session. Words between double quotes are a
    /// phrase.
    words: String,
    /// The number of the only project to search.
    #[arg(long)]
    project: Option<i64>,
    /// The first day to search, as 2026-01-31.
    #[arg(long, value_name = "DATE")]
    since: Option<String>,
    /// The most sessions to give.
    #[arg(long, default_value_t = 20)]
    limit: u32,
    /// Print one JSON object per line.
    #[arg(long)]
    json: bool,
}

/// What `fi project` changes.
#[derive(Debug, Subcommand)]
enum ProjectChange {
    /// Move all of a project into another.
    Merge { from: i64, into: i64 },
    /// Add a tag to a project.
    Tag(TagArgs),
    /// Remove a tag from a project.
    Untag(TagArgs),
}

#[derive(Debug, clap::Args)]
struct TagArgs {
    project: i64,
    /// language, domain or technology.
    kind: TagKind,
    #[arg(value_parser = NonEmptyStringValueParser::new())]
    value: String,
}

/// The session a prompt goes to. A stored one can go on without a prompt, and a new one is
/// without it only in the UI.
enum Target {
    New(Option<String>),
    Latest(Option<String>),
    Numbered {
        id: i64,
        from: Option<i64>,
        prompt: Option<String>,
    },
}

/// The session of a [`Target`], not started yet when it is new.
enum Opened {
    New(Store),
    Stored(Session),
}

/// What a session of another agent gets as fi first continues it.
struct Adoption {
    system: String,
    specs: Vec<ToolSpec>,
}

/// The session of an [`Opened`], started when it was new.
struct Ready {
    session: Session,
    /// What its system prompt was made of, unless it had one already.
    loaded: Option<Loaded>,
    /// What it still has to get, when another agent made it.
    adoption: Option<Adoption>,
}

/// Why `fi` failed.
#[derive(Debug, thiserror::Error)]
enum FiError {
    #[error("cannot find the home directory: set HOME or {0}")]
    Home(&'static str),
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Mcp(#[from] McpError),
    #[error(transparent)]
    Trust(#[from] TrustFileError),
    #[error("cannot ask whether to trust the project")]
    Ask(#[source] io::Error),
    #[error("FI_LOG is not a log level")]
    Level(#[source] serde::de::value::Error),
    #[error(transparent)]
    Log(#[from] LogError),
    #[error("cannot read the working directory")]
    Cwd(#[source] io::Error),
    #[error("cannot find the program of fi")]
    Exe(#[source] io::Error),
    #[error(
        "no credential: run fi login, set ANTHROPIC_API_KEY or ANTHROPIC_AUTH_TOKEN, or run ant auth login"
    )]
    NoCredential,
    #[error(transparent)]
    Login(#[from] LoginError),
    #[error(transparent)]
    Provider(#[from] AnthropicError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Start(#[from] StartError),
    #[error(transparent)]
    Prompt(#[from] SystemError),
    #[error(transparent)]
    Import(#[from] ImportError),
    #[error("no session in {}", .0.display())]
    NoSessionHere(PathBuf),
    #[error("{} is not a directory any more", .0.display())]
    Gone(PathBuf),
    #[error(transparent)]
    Resume(#[from] ResumeError),
    #[error(transparent)]
    Loop(#[from] LoopError<AnthropicError, StoreError>),
    #[error("cannot listen for signals")]
    Signals(#[source] io::Error),
    #[error("cannot describe the tools")]
    Specs(#[source] io::Error),
    #[error(transparent)]
    Nu(#[from] NuError),
    #[error("cannot write the answer")]
    Write(#[source] io::Error),
    #[error(transparent)]
    Tui(#[from] fi_tui::Error),
    #[error("the UI crashed")]
    Crashed(#[source] tokio::task::JoinError),
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run(Args::parse()).await {
        Ok(code) => code,
        Err(error) => {
            explain("error", &error);
            ExitCode::FAILURE
        }
    }
}

/// Says what went wrong, and what caused it.
fn explain(severity: &str, error: &dyn Error) {
    // The terminal may be gone, after the UI.
    drop(writeln!(io::stderr(), "{severity}: {}", described(error)));
}

/// An error and, on a line each, what caused it.
fn described(error: &dyn Error) -> String {
    let causes = iter::successors(error.source(), |cause| (*cause).source());
    iter::once(error.to_string())
        .chain(causes.map(|cause| format!("caused by: {cause}")))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Does what the arguments ask for.
async fn run(args: Args) -> Result<ExitCode, FiError> {
    match args.command {
        Some(Command::Login { code }) => {
            let method = if code { Method::Code } else { Method::Browser };
            login::sign_in(&Login::at(&data_dir()?), method).await?;
        }
        Some(Command::Logout) => login::sign_out(&Login::at(&data_dir()?))?,
        Some(Command::Entries { id, entry }) => entries(id, entry)?,
        Some(Command::Search(args)) => search(&args)?,
        Some(Command::Import(args)) => {
            let store = open_store(&data_dir()?)?;
            let tally = import::import(&store, &args, tool_env(env::vars_os())).await?;
            print_answer(&tally.report())?;
            if tally.failed() {
                return Ok(ExitCode::FAILURE);
            }
        }
        Some(Command::Rm { id }) => {
            for removed in open_store(&data_dir()?)?.remove(id)? {
                eprintln!("deleted session {removed}");
            }
        }
        Some(Command::Project { change }) => project(change)?,
        Some(Command::Models) => {
            let data = data_dir()?;
            let model = fi_anthropic::DEFAULT_MODEL.to_owned();
            // Before the store, so that a missing credential makes none.
            let user = xdg_dir("XDG_CONFIG_HOME", ".config")?;
            let config: Config = config::read(&user.join("config.toml"))?;
            let (provider, _) = provider(Login::at(&data), config.anthropic.credential, model)?;
            models::list(&open_store(&data)?, &provider).await?;
        }
        Some(Command::Mcp(command)) => mcp::run(command).await?,
        None => {
            let target = match (args.session, args.latest, args.prompt) {
                (Some(id), _, prompt) => Target::Numbered {
                    id,
                    from: args.from,
                    prompt,
                },
                (None, true, prompt) => Target::Latest(prompt),
                (None, false, prompt) if prompt.is_some() || terminals() => Target::New(prompt),
                (None, false, _) => Args::command()
                    .error(ErrorKind::MissingRequiredArgument, "a prompt is required")
                    .exit(),
            };
            return ask(target).await;
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// The store in `data`, with the prices that this fi knows.
fn open_store(data: &Path) -> Result<Store, FiError> {
    let store = Store::open(data)?.built_from(option_env!("FI_COMMIT"));
    store.set_prices(Anthropic::NAME, Anthropic::PRICES)?;
    Ok(store)
}

/// Prints session `id`, or with `of_entry` the one that holds the entry `id`. A reader that
/// stops early, such as `head`, is not a failure.
fn entries(id: i64, of_entry: bool) -> Result<(), FiError> {
    let store = open_store(&data_dir()?)?;
    let id: i64 = if of_entry { store.session_of(id)? } else { id };
    match store.export(id, &mut io::stdout().lock()) {
        Err(StoreError::Write(ref source)) if source.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        exported => Ok(exported?),
    }
}

/// Prints the sessions that hold the words of `args`.
fn search(args: &SearchArgs) -> Result<(), FiError> {
    let hits = open_store(&data_dir()?)?.search(&Search {
        words: &args.words,
        project: args.project,
        since: args.since.as_deref(),
        limit: args.limit,
    })?;
    let text: String = if args.json {
        hits.iter()
            .map(|hit| serde_json::to_string(hit).map(|line| format!("{line}\n")))
            .collect::<Result<_, _>>()
            .map_err(|source| FiError::Write(source.into()))?
    } else {
        hits.iter().map(found).collect()
    };
    print_answer(&text)
}

/// The lines of one session that a search found.
fn found(hit: &Hit) -> String {
    format!(
        "{}  {}  {}  {}\n  {}\n",
        hit.session,
        hit.date,
        hit.project,
        hit.title.as_deref().unwrap_or_default(),
        hit.excerpt
    )
}

/// Lists the projects, or changes them.
fn project(change: Option<ProjectChange>) -> Result<(), FiError> {
    let store = open_store(&data_dir()?)?;
    match change {
        None => return print_answer(&store.projects()?.iter().map(listed).collect::<String>()),
        Some(ProjectChange::Merge { from, into }) => {
            store.merge_projects(from, into)?;
            eprintln!("merged project {from} into {into}");
        }
        Some(ProjectChange::Tag(tag)) => store.tag(tag.project, tag.kind, &tag.value)?,
        Some(ProjectChange::Untag(tag)) => store.untag(tag.project, tag.kind, &tag.value)?,
    }
    Ok(())
}

/// Writes `text` to the standard output. A reader that stops early is not a failure.
fn print_answer(text: &str) -> Result<(), FiError> {
    let mut out = io::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        written => written.map_err(FiError::Write),
    }
}

/// The lines of one project.
fn listed(project: &Project) -> String {
    let head = format!(
        "{}  {}  sessions: {}  last used: {}\n",
        project.id, project.name, project.sessions, project.last_used
    );
    let paths = project.paths.iter().map(|path| format!("  path {path}\n"));
    let remotes = project
        .remotes
        .iter()
        .map(|remote| format!("  remote {remote}\n"));
    let tags = project
        .tags
        .iter()
        .map(|&(kind, ref value)| format!("  {kind} {value}\n"));
    iter::once(head)
        .chain(paths)
        .chain(remotes)
        .chain(tags)
        .collect()
}

/// The provider of the stored login, else of the key in the environment, and what the session
/// line calls it. With `CredentialChoice::Key`, the login is left alone.
fn provider(
    login: Login,
    choice: CredentialChoice,
    model: String,
) -> Result<(Anthropic, &'static str), FiError> {
    if choice == CredentialChoice::Login && login.is_stored()? {
        let provider = Anthropic::from_login(login, model)?;
        return Ok((provider, "Claude subscription"));
    }
    match Anthropic::from_env(model) {
        Ok(provider) => Ok((provider, "API key")),
        Err(AnthropicError::MissingKey) => Err(FiError::NoCredential),
        Err(error) => Err(error.into()),
    }
}

/// Whether there is a terminal for the UI: keys to read and a screen to draw.
fn terminals() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

/// Where sessions run, and what they run with.
struct Place {
    data: PathBuf,
    /// The directory of the user's own files.
    user: PathBuf,
    cwd: PathBuf,
    /// The program of fi, which commands run to read entries.
    fi: PathBuf,
    /// The variables of commands.
    env: Vec<(String, String)>,
    /// Whether commands go through rtk.
    rtk: bool,
    /// What gives sessions the tool `delegate`, when they have it.
    subagents: Option<Subagents>,
    /// Those of `mcp.toml`, which every session of this process shares.
    mcp: Option<Servers>,
    /// Those of `cwd`.
    extensions: Arc<Extensions>,
    skip_shown: bool,
    /// What the user trusts, when the start needed to know.
    trust: Option<Trust>,
}

impl Place {
    /// Where git and commands work, one for each session: git that is slow is not asked again in it.
    fn workspace(&self) -> Workspace {
        Workspace::new(&self.cwd, self.env.clone())
    }

    /// The same in `cwd`, where the trust is not read yet, for a session with the MCP tools `specs`.
    fn moved(&self, cwd: PathBuf, specs: Vec<ToolSpec>) -> Result<Self, FiError> {
        let subagents = self.subagents.clone();
        let mcp = self.mcp.as_ref().map(|servers| servers.extension(specs));
        Ok(Self {
            data: self.data.clone(),
            user: self.user.clone(),
            fi: self.fi.clone(),
            env: self.env.clone(),
            rtk: self.rtk,
            extensions: extensions(&cwd, &self.env, self.rtk, subagents.as_ref(), mcp)?,
            subagents,
            mcp: self.mcp.clone(),
            skip_shown: self.skip_shown,
            trust: None,
            cwd,
        })
    }

    /// The session of `opened`, started in `workspace` when it is new.
    async fn ready(
        &mut self,
        opened: Opened,
        workspace: &Workspace,
        effort: Effort,
    ) -> Result<Ready, FiError> {
        Ok(match opened {
            Opened::New(store) => {
                let mut trust: Trust = self.trust.take().unwrap_or_default();
                // Before the session, so that Ctrl-C at the question leaves none.
                decide(&self.cwd, &self.user, &mut trust)?;
                let (session, loaded) = self.start(store, workspace, &trust, effort, None).await?;
                self.trust = Some(trust);
                Ready {
                    session,
                    loaded: Some(loaded),
                    adoption: None,
                }
            }
            Opened::Stored(session) if session.is_foreign() => {
                let path = self.user.join(trust::FILE);
                let mut trust: Trust = trust::load(&path, config::home().as_deref())?;
                // As for a new session, the user is asked about the project first.
                decide(&self.cwd, &self.user, &mut trust)?;
                let (adoption, loaded) = self.adoption(&trust).await?;
                self.trust = Some(trust);
                Ready {
                    session,
                    loaded: Some(loaded),
                    adoption: Some(adoption),
                }
            }
            Opened::Stored(session) => Ready {
                session,
                loaded: None,
                adoption: None,
            },
        })
    }

    /// A new session, and what its prompt was made of. The entry `call` started it, when it is a
    /// child.
    async fn start(
        &self,
        store: Store,
        workspace: &Workspace,
        trust: &Trust,
        effort: Effort,
        call: Option<i64>,
    ) -> Result<(Session, Loaded), FiError> {
        let specs = tools(&self.extensions)?.specs;
        let new = NewSession {
            workspace,
            user: &self.user,
            skills: &skill_places(&self.user),
            trust,
            specs: &specs,
            effort,
            call,
        };
        Ok(fi_runtime::start(store, new, &self.extensions).await?)
    }

    /// What a session of another agent gets as it is first continued, and what its prompt
    /// was made of.
    async fn adoption(&self, trust: &Trust) -> Result<(Adoption, Loaded), FiError> {
        let skills = skill_places(&self.user);
        let (system, loaded) =
            fi_runtime::system_prompt(&self.cwd, &self.user, &skills, trust, &self.extensions)
                .await?;
        let specs = tools(&self.extensions)?.specs;
        Ok((Adoption { system, specs }, loaded))
    }

    /// Whether `session` was not told of all that its children did, as when fi ended before them.
    fn owes(&self, session: &Session) -> Result<bool, FiError> {
        Ok(self.subagents.is_some() && !open_store(&self.data)?.owed(session.id())?.is_empty())
    }

    fn toolbox(
        &self,
        session: &Session,
        workspace: Workspace,
        resumed: bool,
    ) -> Result<Toolbox, FiError> {
        Ok(Toolbox::new(
            session,
            &self.fi,
            workspace,
            Arc::clone(&self.extensions),
            resumed,
            self.skip_shown,
        )?)
    }
}

/// Answers a prompt, or goes on without one, in the session of `target`. Without a prompt and
/// with a terminal, the UI asks.
async fn ask(target: Target) -> Result<ExitCode, FiError> {
    let user = xdg_dir("XDG_CONFIG_HOME", ".config")?;
    let here: PathBuf = env::current_dir().map_err(FiError::Cwd)?;
    let env = tool_env(env::vars_os());
    let mcp = mcp::new(&user, &here, &env)?;
    let ended = serve(target, user, here, env, mcp.clone()).await;
    // Also when it failed: they may have started.
    if let Some(mcp) = mcp {
        mcp.close().await;
    }
    ended
}

/// Does what [`ask`] says from the directory `here`, with the variables `env` for commands.
async fn serve(
    target: Target,
    user: PathBuf,
    here: PathBuf,
    env: Vec<(String, String)>,
    mcp: Option<Servers>,
) -> Result<ExitCode, FiError> {
    // First, so that a broken file leaves no session and sends no request.
    let config: Config = config::read(&user.join("config.toml"))?;
    let rtk = enabled(&user, "rtk", true)?;
    let delegate = enabled(&user, "subagents", false)?;
    let level = log_level(env::var_os("FI_LOG"), config.log.level)?;
    // A stored session has its system prompt already.
    let trust: Option<Trust> = match target {
        Target::New(_) => {
            let path = user.join(trust::FILE);
            Some(trust::load(&path, config::home().as_deref())?)
        }
        Target::Latest(_) | Target::Numbered { .. } => None,
    };
    let data = data_dir()?;
    // Before the store, so that a missing credential leaves no empty session.
    let (mut provider, credential) = provider(
        Login::at(&data),
        config.anthropic.credential,
        config.model.clone(),
    )?;
    // A prompt is worth answering without its log.
    let log: Option<Log> = start_log(level)
        .inspect_err(|error| explain("warning", error))
        .ok();
    let store = open_store(&data)?;
    let (opened, from, prompt) = open(store, target, &here)?;
    let (cwd, kept_tools) = match opened {
        Opened::New(_) => (here.clone(), None),
        Opened::Stored(ref session) => (directory(session)?, mcp::stored(session)),
    };
    let ui = prompt.is_none() && terminals();
    let (subagents, runner) = subagents::new(delegate);
    let Listed { specs, left } = mcp::tools(mcp.as_ref(), kept_tools).await;
    let given = mcp.as_ref().map(|servers| servers.extension(specs));
    let extensions = extensions(&cwd, &env, rtk, subagents.as_ref(), given)?;
    let resumed = matches!(opened, Opened::Stored(_));
    let mut place = Place {
        data,
        user,
        cwd,
        fi: env::current_exe().map_err(FiError::Exe)?,
        env,
        rtk,
        subagents,
        mcp,
        extensions,
        skip_shown: config.read.skip_shown,
        trust,
    };
    let workspace = place.workspace();
    let Ready {
        mut session,
        loaded,
        adoption,
    } = place.ready(opened, &workspace, config.effort).await?;
    let configured = Kept {
        model: config.model.clone(),
        effort: config.effort,
    };
    let kept: Kept = kept(&session, from, configured.clone())?;
    let apart = apart(&kept, &configured, &place.cwd, &here);
    provider.set_model(kept.model);
    eprintln!("session {}, {credential}{apart}", session.id());
    loaded.iter().for_each(warn_left_out);
    for line in left.iter().chain(&tools(&place.extensions)?.clashes) {
        eprintln!("{line}");
    }
    let toolbox = place.toolbox(&session, workspace, resumed)?;
    let cache = cache(&config, ui);
    provider = provider.with_cache(cache);
    // Whether a resumed session has something to go on with. Last of what can fail before the
    // loop, since it is the first to write in the session.
    let stored = Stored {
        adoption,
        from,
        effort: prompt.is_some().then_some(kept.effort),
        asked_next: ui,
    };
    let go_on = resumed && carry_on(&place, &mut session, &toolbox, stored).await?;
    if let Some(runner) = runner {
        subagents::run(runner, &place, provider.clone(), configured, &config)?;
    }
    let limits = limits(&config, cache);
    let ended = if ui {
        let start = Interactive {
            place,
            provider,
            model: config.model,
            session,
            toolbox,
            limits,
            effort: kept.effort,
            loaded,
            left,
            go_on,
        };
        // On the heap: with the loop in it, it is large.
        Box::pin(interactive::run(start)).await
    } else {
        run_loop(&provider, &toolbox, &mut session, prompt, limits, &place)
            .await
            .map(report)
    };
    log.iter().for_each(Log::write_metrics);
    ended
}

/// What the session line says after the credential: the model and the effort, when the session keeps
/// another one than the `configured` one, and its directory, when it is not `here`.
fn apart(kept: &Kept, configured: &Kept, cwd: &Path, here: &Path) -> String {
    let mut apart = String::new();
    if kept.model != configured.model {
        apart = format!(", {}", kept.model);
    }
    if kept.effort != configured.effort {
        apart = format!("{apart}, {} effort", kept.effort.name());
    }
    if cwd != here {
        apart = format!("{apart} in {}", cwd.display());
    }
    apart
}

/// The directory of a stored session, which has to be there still.
fn directory(session: &Session) -> Result<PathBuf, FiError> {
    let cwd = session.cwd();
    if cwd.is_dir() {
        Ok(cwd.to_owned())
    } else {
        Err(FiError::Gone(cwd.to_owned()))
    }
}

/// Whether the extension `name` is on, as its file in `user` says, or else as it is by `default`.
fn enabled(user: &Path, name: &str, default: bool) -> Result<bool, FiError> {
    let path = user.join(format!("extensions/{name}.toml"));
    let read: config::Extension = config::read(&path)?;
    Ok(read.enabled.unwrap_or(default))
}

/// The extensions of a session that works in `cwd`.
fn extensions(
    cwd: &Path,
    env: &[(String, String)],
    rtk: bool,
    subagents: Option<&Subagents>,
    mcp: Option<Extension>,
) -> Result<Arc<Extensions>, FiError> {
    let mut extensions = Extensions::default();
    if rtk {
        extensions.0.extend(rtk::extension(cwd, env.to_vec()));
    }
    if let Some(subagents) = subagents {
        let delegate = subagents.extension().map_err(io::Error::from);
        extensions.0.push(delegate.map_err(FiError::Specs)?);
    }
    // Last, and only when a server gave tools.
    extensions.0.extend(mcp.filter(|mcp| !mcp.tools.is_empty()));
    Ok(Arc::new(extensions))
}

/// The tools of a session that `extensions` serve.
fn tools(extensions: &Extensions) -> Result<ToolList, FiError> {
    fi_runtime::tools(extensions)
        .map_err(io::Error::from)
        .map_err(FiError::Specs)
}

/// How long a conversation is kept in the cache, as `config` says or else for the way fi is used:
/// without the `ui`, nothing runs after the answer that could refresh a short one.
fn cache(config: &Config, ui: bool) -> CacheLifetime {
    config.anthropic.cache.unwrap_or(if ui {
        CacheLifetime::FiveMinutes
    } else {
        CacheLifetime::OneHour
    })
}

/// The limits of a prompt, as `config` says them, with a conversation kept in the cache for `cache`.
fn limits(config: &Config, cache: CacheLifetime) -> Limits {
    Limits {
        turns: config.max_turns.get(),
        limit: config.compaction.limit.0,
        idle_limit: config.compaction.idle_limit.0,
        cache_lifetime: cache.duration(),
    }
}

/// `limits` for `model`: a compaction comes before 90% of its context window, when that is known.
fn capped(limits: Limits, store: &Store, model: &str) -> Result<Limits, StoreError> {
    let models = store.models(Anthropic::NAME)?;
    let listed = models.iter().find(|listed| listed.id == model);
    let Some(window) = listed.and_then(|listed| listed.context_window) else {
        return Ok(limits);
    };
    let most: u64 = window / 10 * 9;
    Ok(Limits {
        limit: limits.limit.min(most),
        idle_limit: limits.idle_limit.min(most),
        ..limits
    })
}

/// The session of `target`, as far as it is stored, with what else `target` asks of it. `here` is
/// the working directory.
fn open(
    store: Store,
    target: Target,
    here: &Path,
) -> Result<(Opened, Option<i64>, Option<String>), FiError> {
    Ok(match target {
        Target::New(prompt) => (Opened::New(store), None, prompt),
        Target::Latest(prompt) => {
            let latest: Option<i64> = store.latest(here)?;
            let id = latest.ok_or_else(|| FiError::NoSessionHere(here.to_owned()))?;
            (Opened::Stored(store.resume(id)?), None, prompt)
        }
        Target::Numbered { id, from, prompt } => (Opened::Stored(store.resume(id)?), from, prompt),
    })
}

/// What a session is continued with, whatever is configured since.
#[derive(Debug, Clone)]
struct Kept {
    model: String,
    effort: Effort,
}

/// What `session` keeps as far as the entry `to`: the model of its last response of Claude, and its
/// last effort. `otherwise` is for what it does not have, as a new session and an imported one.
fn kept(session: &Session, to: Option<i64>, otherwise: Kept) -> Result<Kept, StoreError> {
    Ok(kept_in(&session.history(to)?, otherwise))
}

/// As [`kept`], of a session with this `history`.
fn kept_in(history: &[Record], otherwise: Kept) -> Kept {
    let entries = history.iter().map(|record| &record.entry);
    let effort = entries.clone().rev().find_map(|entry| {
        if let Entry::Effort(effort) = *entry {
            Some(effort)
        } else {
            None
        }
    });
    Kept {
        model: fi_anthropic::last_model(entries).map_or(otherwise.model, str::to_owned),
        effort: effort.unwrap_or(otherwise.effort),
    }
}

/// What a stored session is made ready with.
struct Stored {
    /// What it gets first, when another agent made it.
    adoption: Option<Adoption>,
    /// The entry to branch from.
    from: Option<i64>,
    /// The effort of the prompt that goes with it.
    effort: Option<Effort>,
    /// Whether what comes next is asked later: in the UI, or by the parent of a child.
    asked_next: bool,
}

/// Makes a stored session ready to go on, and returns whether it has something to go on with.
/// Only one that is asked later can do without.
async fn carry_on(
    place: &Place,
    session: &mut Session,
    toolbox: &Toolbox,
    stored: Stored,
) -> Result<bool, FiError> {
    let from = stored.from;
    let go_on = match fi_runtime::resume(session, from, stored.effort) {
        Err(ResumeError::Nothing)
            if stored.asked_next || (from.is_none() && place.owes(session)?) =>
        {
            if from.is_some() {
                session.branch(from)?;
            }
            false
        }
        resumed => {
            resumed?;
            true
        }
    };
    // Once nothing refuses the session any more, so that a refusal leaves it as it was.
    if let Some(Adoption { system, specs }) = stored.adoption {
        fi_runtime::adopt(session, &system, &specs, &place.workspace()).await?;
    }
    // After the branch: the model sees what is before it, and no more.
    toolbox.restore(&session.context()?);
    Ok(go_on)
}

/// The user's places of skills, the one that wins first. `user` is fi's directory.
fn skill_places(user: &Path) -> Vec<PathBuf> {
    let shared = config::home().map(|home| home.join(".agents/skills"));
    iter::once(user.join("skills")).chain(shared).collect()
}

/// Asks whether to trust the project of `cwd`, when there is no decision about it and it would
/// give something. Without a terminal, says what it does not give.
fn decide(cwd: &Path, user: &Path, trust: &mut Trust) -> Result<(), FiError> {
    let Some(undecided) = fi_runtime::undecided(cwd, &skill_places(user), trust) else {
        return Ok(());
    };
    let terminal = io::stdin().is_terminal() && io::stderr().is_terminal();
    let failed = trust::settle(
        trust,
        &undecided,
        &user.join(trust::FILE),
        config::home().as_deref(),
        terminal.then(|| io::stdin().lock()),
        io::stderr().lock(),
    )
    .map_err(FiError::Ask)?;
    if let Some(error) = failed {
        explain("warning", &error);
    }
    Ok(())
}

/// Says on stderr what a new session left out of its prompt.
fn warn_left_out(loaded: &Loaded) {
    for left in &loaded.left {
        eprintln!("{}", left_out(left));
    }
}

/// What to say of what a new session left out of its prompt.
fn left_out(left: &LeftOut) -> String {
    match *left {
        LeftOut::Link { ref file, ref real } => format!(
            "not used: {}: it links to {}, which is not trusted",
            file.display(),
            real.display(),
        ),
        LeftOut::Skill {
            ref path,
            ref reason,
        } => {
            format!("skill not used: {}: {reason}", path.display())
        }
    }
}

/// Runs the loop, showing what it does. A signal of [`stops`] cancels it. No child works any more
/// when it returns.
async fn run_loop(
    provider: &Anthropic,
    toolbox: &Toolbox,
    session: &mut Session,
    prompt: Option<String>,
    limits: Limits,
    place: &Place,
) -> Result<Outcome, FiError> {
    // A connection that the session does not have, to read what it costs.
    let costs = Store::open(&place.data)?;
    let limits = capped(limits, &costs, provider.model())?;
    let id: i64 = session.id();
    let before = costs.cost(id)?;
    let queue = Arc::new(Queue::default());
    if let Some(ref subagents) = place.subagents {
        subagents.root(id, Arc::clone(&queue)).await?;
    }
    let (cancel, cancelled) = watch::channel(false);
    // `nohup` ignores the end of the terminal and points stderr elsewhere: listening would undo
    // it.
    let signals = stops(io::stderr().is_terminal()).map_err(FiError::Signals)?;
    tokio::spawn(interrupt(signals, cancel));
    let (events, mut shown) = mpsc::unbounded_channel::<Event>();
    let mut screen = Screen::default();
    let tools = Extended {
        tools: toolbox,
        extensions: &place.extensions,
    };
    let answer = async {
        let user = User {
            events: &events,
            cancel: &cancelled,
            queue: &queue,
        };
        let message = prompt.map(Into::into);
        let outcome = fi_runtime::prompt(provider, &tools, session, message, limits, user).await;
        // Ends the display.
        drop(events);
        // None works after the end of a prompt that is done.
        if let Some(ref subagents) = place.subagents {
            subagents.stop(id).await;
        }
        outcome
    };
    let display = async {
        while let Some(event) = shown.recv().await {
            screen.show(event)?;
        }
        Ok(())
    };
    let (outcome, displayed): (_, io::Result<()>) = tokio::join!(answer, display);
    // The answer is worth more than its cost.
    let after = costs
        .cost(id)
        .inspect_err(|error| explain("warning", error))
        .unwrap_or(before);
    let ended = screen.end(after.since(before), provider.subscription());
    displayed.and(ended).map_err(FiError::Write)?;
    Ok(outcome?)
}

/// The level `FI_LOG` names, else the `configured` one.
fn log_level(variable: Option<OsString>, configured: Level) -> Result<Level, FiError> {
    match variable {
        Some(name) => Level::named(&name.to_string_lossy()).map_err(FiError::Level),
        None => Ok(configured),
    }
}

/// Starts the log in `$XDG_STATE_HOME/fi/log`, else `~/.local/state/fi/log`.
fn start_log(level: Level) -> Result<Log, FiError> {
    let directory = xdg_dir("XDG_STATE_HOME", ".local/state")?.join("log");
    Ok(log::start(&directory, level)?)
}

/// The variables commands get: those of `vars` that are UTF-8 and not in [`SECRETS`].
fn tool_env(vars: impl IntoIterator<Item = (OsString, OsString)>) -> Vec<(String, String)> {
    vars.into_iter()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .filter(|variable| !SECRETS.contains(&variable.0.as_str()))
        .collect()
}

/// The signals that ask fi to stop: Ctrl-C, `kill`, and with `hangup` the end of its terminal.
/// Commands have their own process groups, so they would outlive a fi that just ends.
fn stops(hangup: bool) -> io::Result<Vec<Signal>> {
    let mut kinds = vec![SignalKind::interrupt(), SignalKind::terminate()];
    if hangup {
        kinds.push(SignalKind::hangup());
    }
    kinds.into_iter().map(signal).collect()
}

/// The first of `signals` cancels, the second exits at once.
async fn interrupt(mut signals: Vec<Signal>, cancel: watch::Sender<bool>) {
    let mut asked = async || {
        future::poll_fn(|context| {
            if signals
                .iter_mut()
                .any(|signal| signal.poll_recv(context).is_ready())
            {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    };
    asked().await;
    cancel.send_replace(true);
    asked().await;
    // It does nothing without the UI.
    fi_tui::restore();
    process::exit(i32::from(CANCELLED));
}

/// `$XDG_DATA_HOME/fi`, else `~/.local/share/fi`.
fn data_dir() -> Result<PathBuf, FiError> {
    xdg_dir("XDG_DATA_HOME", ".local/share")
}

/// `$<variable>/fi`, else `~/<fallback>/fi`.
fn xdg_dir(variable: &'static str, fallback: &str) -> Result<PathBuf, FiError> {
    let xdg: Option<PathBuf> = env::var_os(variable)
        .map(PathBuf::from)
        // The XDG specification ignores an empty or relative path.
        .filter(|path| path.is_absolute());
    let base: PathBuf = match xdg {
        Some(base) => base,
        None => config::home()
            .ok_or(FiError::Home(variable))?
            .join(fallback),
    };
    Ok(base.join("fi"))
}

/// Says why the loop stopped, when the model was not done.
fn report(outcome: Outcome) -> ExitCode {
    let Some((code, why)) = why(outcome) else {
        return ExitCode::SUCCESS;
    };
    eprintln!("{why}");
    ExitCode::from(code)
}

/// The exit code of a prompt that stopped before the model was done, and why it did.
fn why(outcome: Outcome) -> Option<(u8, &'static str)> {
    Some(match outcome {
        // `prompt` sends what waits rather than return `Waiting`.
        Outcome::Done | Outcome::Waiting => return None,
        Outcome::Cancelled => (CANCELLED, "cancelled"),
        Outcome::Length => (STOPPED, "stopped: the response reached the output limit"),
        Outcome::Refusal => (
            STOPPED,
            "stopped: the model declined, and may decline later prompts too: go back before this one with /tree or --from, or change the model with /model",
        ),
        Outcome::ContextFull => (STOPPED, "stopped: the context is full"),
        Outcome::MaxTurns => (
            STOPPED,
            "stopped: no turns are left; -c or -s without a prompt continues",
        ),
    })
}

#[cfg(test)]
mod tests {
    use std::{error::Error as _, ffi::OsString, os::unix::ffi::OsStringExt as _, time::Duration};

    use fi::log::Level;
    use fi_anthropic::Login;
    use fi_core::{Catalog as _, Model};
    use fi_runtime::Limits;
    use fi_store::Store;
    use serde_json::value::RawValue;
    use tempfile::TempDir;

    use super::{Anthropic, CredentialChoice, FiError, capped, log_level, provider, tool_env};

    #[test]
    fn the_choice_of_credential_decides_whether_a_stored_login_is_used() {
        let directory = TempDir::new().unwrap();
        let stored = r#"{"anthropic": {"type": "oauth", "refresh": "r", "access": "a", "expires": 4102444800000}}"#;
        std::fs::write(directory.path().join("auth.json"), stored).unwrap();
        let (_, used) = provider(
            Login::at(directory.path()),
            CredentialChoice::Login,
            "m".to_owned(),
        )
        .unwrap();
        assert_eq!(used, "Claude subscription");
        // The login is left alone: the key of the environment, if there is one, or an error.
        match provider(
            Login::at(directory.path()),
            CredentialChoice::Key,
            "m".to_owned(),
        ) {
            Ok((_, used)) => assert_eq!(used, "API key"),
            Err(error) => assert!(matches!(error, FiError::NoCredential)),
        }
    }

    #[test]
    fn both_limits_come_before_the_end_of_the_window_of_the_model() {
        let data = TempDir::new().unwrap();
        let store = Store::open(data.path()).unwrap();
        let model = |id: &str, window: u64| Model {
            id: id.to_owned(),
            name: id.to_owned(),
            context_window: Some(window),
            max_output: None,
            released_at: None,
            retires_at: None,
            details: RawValue::from_string("{}".to_owned()).unwrap(),
        };
        let models = [model("small", 10_000), model("large", 1_000_000)];
        store.set_models(Anthropic::NAME, &models).unwrap();
        let limits = Limits {
            turns: 1,
            limit: 50_000,
            idle_limit: 30_000,
            cache_lifetime: Duration::ZERO,
        };
        for (id, expected) in [
            ("small", (9_000, 9_000)),
            ("large", (50_000, 30_000)),
            ("unlisted", (50_000, 30_000)),
        ] {
            let capped = capped(limits, &store, id).unwrap();
            assert_eq!((capped.limit, capped.idle_limit), expected, "{id}");
        }
    }

    #[test]
    fn fi_log_wins_over_the_configured_level() {
        assert_eq!(log_level(None, Level::Warn).unwrap(), Level::Warn);
        for (name, level) in [
            ("off", Level::Off),
            ("error", Level::Error),
            ("warn", Level::Warn),
            ("info", Level::Info),
            ("debug", Level::Debug),
            ("trace", Level::Trace),
        ] {
            assert_eq!(log_level(Some(name.into()), Level::Warn).unwrap(), level);
        }
    }

    #[test]
    fn a_wrong_fi_log_lists_the_levels() {
        for wrong in ["loud", "INFO", ""] {
            let error = log_level(Some(wrong.into()), Level::Warn).unwrap_err();
            let cause = error.source().unwrap().to_string();
            for level in ["off", "error", "warn", "info", "debug", "trace"] {
                assert!(cause.contains(level), "{cause}");
            }
        }
    }

    #[test]
    fn commands_get_no_api_credential() {
        let not_utf8 = || OsString::from_vec(vec![0xff]);
        let vars = [
            ("ANTHROPIC_API_KEY".into(), "key".into()),
            ("ANTHROPIC_AUTH_TOKEN".into(), "token".into()),
            ("PATH".into(), "/bin".into()),
            (not_utf8(), "value".into()),
            ("NAME".into(), not_utf8()),
        ];
        assert_eq!(tool_env(vars), [("PATH".to_owned(), "/bin".to_owned())]);
    }
}
