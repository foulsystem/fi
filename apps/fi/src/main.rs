// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `fi "<prompt>"`: one prompt, answered in a new session, or with `-c` or `-s` in a stored one.
//! `fi entries`, `fi rm`, `fi login` and `fi logout`.

mod config;
mod login;
mod screen;
mod trust;

use std::{
    env,
    error::Error,
    ffi::OsString,
    future,
    io::{self, IsTerminal as _},
    iter,
    path::{Path, PathBuf},
    process,
    process::ExitCode,
    sync::Arc,
    task::Poll,
};

use clap::{CommandFactory as _, Parser, Subcommand, error::ErrorKind};
use fi::log::{self, Level, Log, LogError};
use fi_anthropic::{Anthropic, AnthropicError, Login, LoginError, Method};
use fi_core::{Event, Journal as _, LoopError, Outcome};
use fi_extension::{Extensions, rtk};
use fi_runtime::{
    Extended, LeftOut, Limits, NewSession, NuError, Queue, ResumeError, StartError, Toolbox, Trust,
    User,
};
use fi_store::{Session, Store, StoreError};
use mimalloc::MiMalloc;
use tokio::{
    signal::unix::{Signal, SignalKind, signal},
    sync::{mpsc, watch},
};

use crate::{
    config::{Config, ConfigError},
    screen::Screen,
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
    /// What to ask.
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
    Entries { id: i64 },
    /// Delete a session.
    Rm { id: i64 },
}

/// The session a prompt goes to. A stored one can go on without a prompt.
enum Target {
    New(String),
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

/// Why `fi` failed.
#[derive(Debug, thiserror::Error)]
enum FiError {
    #[error("cannot find the home directory: set HOME or {0}")]
    Home(&'static str),
    #[error(transparent)]
    Config(#[from] ConfigError),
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
    #[error("no credential: run fi login, or set ANTHROPIC_API_KEY")]
    NoCredential,
    #[error(transparent)]
    Login(#[from] LoginError),
    #[error(transparent)]
    Provider(#[from] AnthropicError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Start(#[from] StartError),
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
    eprintln!("{severity}: {error}");
    for cause in iter::successors(error.source(), |cause| (*cause).source()) {
        eprintln!("caused by: {cause}");
    }
}

/// Does what the arguments ask for.
async fn run(args: Args) -> Result<ExitCode, FiError> {
    match args.command {
        Some(Command::Login { code }) => {
            let method = if code { Method::Code } else { Method::Browser };
            login::sign_in(&Login::at(&data_dir()?), method).await?;
        }
        Some(Command::Logout) => login::sign_out(&Login::at(&data_dir()?))?,
        Some(Command::Entries { id }) => entries(id)?,
        Some(Command::Rm { id }) => {
            Store::open(&data_dir()?)?.remove(id)?;
            eprintln!("deleted session {id}");
        }
        None => {
            let target = match (args.session, args.latest, args.prompt) {
                (Some(id), _, prompt) => Target::Numbered {
                    id,
                    from: args.from,
                    prompt,
                },
                (None, true, prompt) => Target::Latest(prompt),
                (None, false, Some(prompt)) => Target::New(prompt),
                (None, false, None) => Args::command()
                    .error(ErrorKind::MissingRequiredArgument, "a prompt is required")
                    .exit(),
            };
            return ask(target).await.map(report);
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Prints session `id`. A reader that stops early, such as `head`, is not a failure.
fn entries(id: i64) -> Result<(), FiError> {
    let store = Store::open(&data_dir()?)?;
    match store.export(id, &mut io::stdout().lock()) {
        Err(StoreError::Write(ref source)) if source.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        exported => Ok(exported?),
    }
}

/// The provider of the stored login, else of the key in the environment, and what the session
/// line calls it.
fn provider(login: Login, model: String) -> Result<(Anthropic, &'static str), FiError> {
    if login.is_stored()? {
        let provider = Anthropic::from_login(login, model)?;
        return Ok((provider, "Claude subscription"));
    }
    match Anthropic::from_env(model) {
        Ok(provider) => Ok((provider, "API key")),
        Err(AnthropicError::MissingKey) => Err(FiError::NoCredential),
        Err(error) => Err(error.into()),
    }
}

/// Answers a prompt, or goes on without one, in the session of `target`.
async fn ask(target: Target) -> Result<Outcome, FiError> {
    // First, so that a broken file leaves no session and sends no request.
    let user = xdg_dir("XDG_CONFIG_HOME", ".config")?;
    let config: Config = config::read(&user.join("config.toml"))?;
    let rtk: config::Extension = config::read(&user.join("extensions/rtk.toml"))?;
    let level = log_level(env::var_os("FI_LOG"), config.log.level)?;
    // A stored session has its system prompt already.
    let mut trust: Trust = match target {
        Target::New(_) => trust::load(&user.join(trust::FILE), config::home().as_deref())?,
        Target::Latest(_) | Target::Numbered { .. } => Trust::default(),
    };
    let data = data_dir()?;
    // Before the store, so that a missing credential leaves no empty session.
    let (provider, credential) = provider(Login::at(&data), config.model)?;
    let provider = provider.with_cache(config.anthropic.cache);
    // A prompt is worth answering without its log.
    let log: Option<Log> = start_log(level)
        .inspect_err(|error| explain("warning", error))
        .ok();
    let store = Store::open(&data)?;
    let here: PathBuf = env::current_dir().map_err(FiError::Cwd)?;
    let (opened, from, prompt) = match target {
        Target::New(prompt) => (Opened::New(store), None, Some(prompt)),
        Target::Latest(prompt) => {
            let latest: Option<i64> = store.latest(&here)?;
            let id = latest.ok_or_else(|| FiError::NoSessionHere(here.clone()))?;
            (Opened::Stored(store.resume(id)?), None, prompt)
        }
        Target::Numbered { id, from, prompt } => (Opened::Stored(store.resume(id)?), from, prompt),
    };
    let cwd: PathBuf = match opened {
        Opened::New(_) => here.clone(),
        Opened::Stored(ref session) if session.cwd().is_dir() => session.cwd().to_owned(),
        Opened::Stored(ref session) => return Err(FiError::Gone(session.cwd().to_owned())),
    };
    let env = tool_env(env::vars_os());
    let mut extensions = Extensions::default();
    if rtk.enabled {
        extensions.0.push(rtk::extension(&cwd, env.clone()));
    }
    let extensions = Arc::new(extensions);
    let resumed = matches!(opened, Opened::Stored(_));
    let (mut session, left) = match opened {
        Opened::New(store) => {
            let specs = fi_runtime::specs()
                .map_err(io::Error::from)
                .map_err(FiError::Specs)?;
            // Before the session, so that Ctrl-C at the question leaves none.
            let skills = skill_places(&user);
            decide(&cwd, &user, &skills, &mut trust)?;
            let new = NewSession {
                format: config.store.format,
                cwd: &cwd,
                user: &user,
                skills: &skills,
                trust: &trust,
                specs: &specs,
                effort: config.effort,
            };
            fi_runtime::start(store, new, &extensions).await?
        }
        Opened::Stored(session) => (session, Vec::new()),
    };
    let elsewhere: String = if cwd == here {
        String::new()
    } else {
        format!(" in {}", cwd.display())
    };
    eprintln!("session {}, {credential}{elsewhere}", session.id());
    for left_out in left {
        tell(left_out);
    }
    let shared = Arc::clone(&extensions);
    let skip_shown = config.read.skip_shown;
    let fi = env::current_exe().map_err(FiError::Exe)?;
    let toolbox = Toolbox::new(&session, &fi, &cwd, env, shared, resumed, skip_shown)?;
    // Last of what can fail before the loop, since it is the first to write in the session.
    if resumed {
        let effort = prompt.is_some().then_some(config.effort);
        fi_runtime::resume(&mut session, from, effort)?;
        // After the branch: the model sees what is before it, and no more.
        toolbox.restore(&session.context()?);
    }
    let tools = Extended {
        tools: &toolbox,
        extensions: &extensions,
    };
    let limits = Limits {
        turns: config.max_turns.get(),
        limit: config.compaction.limit.0,
        idle_limit: config.compaction.idle_limit.0,
        cache_lifetime: config.anthropic.cache.duration(),
    };
    let outcome = run_loop(&provider, &tools, &mut session, prompt, limits).await;
    if let Some(log) = log {
        log.write_metrics();
    }
    outcome
}

/// The user's places of skills, the one that wins first. `user` is fi's directory.
fn skill_places(user: &Path) -> Vec<PathBuf> {
    let shared = config::home().map(|home| home.join(".agents/skills"));
    iter::once(user.join("skills")).chain(shared).collect()
}

/// Asks whether to trust the project of `cwd`, when there is no decision about it and it would
/// give something. Without a terminal, says what it does not give.
fn decide(cwd: &Path, user: &Path, skills: &[PathBuf], trust: &mut Trust) -> Result<(), FiError> {
    let Some(undecided) = fi_runtime::undecided(cwd, skills, trust) else {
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

/// Says what a new session left out of its prompt.
fn tell(left: LeftOut) {
    match left {
        LeftOut::Link { file, real } => eprintln!(
            "not used: {}: it links to {}, which is not trusted",
            file.display(),
            real.display(),
        ),
        LeftOut::Skill { path, reason } => {
            eprintln!("skill not used: {}: {reason}", path.display());
        }
    }
}

/// Runs the loop, showing what it does. A signal of [`stops`] cancels it.
async fn run_loop(
    provider: &Anthropic,
    tools: &Extended<'_, Toolbox>,
    session: &mut Session,
    prompt: Option<String>,
    limits: Limits,
) -> Result<Outcome, FiError> {
    let (cancel, cancelled) = watch::channel(false);
    tokio::spawn(interrupt(stops().map_err(FiError::Signals)?, cancel));
    let (events, mut shown) = mpsc::unbounded_channel::<Event>();
    let mut screen = Screen::default();
    let answer = async {
        let user = User {
            events: &events,
            cancel: &cancelled,
            queue: &Queue::default(),
        };
        let outcome = fi_runtime::prompt(provider, tools, session, prompt, limits, user).await;
        // Ends the display.
        drop(events);
        outcome
    };
    let display = async {
        while let Some(event) = shown.recv().await {
            screen.show(event)?;
        }
        Ok(())
    };
    let (outcome, displayed): (_, io::Result<()>) = tokio::join!(answer, display);
    let ended = screen.end();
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

/// The signals that ask fi to stop: Ctrl-C, `kill`, and the end of its terminal. Commands have
/// their own process groups, so they would outlive a fi that just ends.
fn stops() -> io::Result<Vec<Signal>> {
    let mut kinds = vec![SignalKind::interrupt(), SignalKind::terminate()];
    // `nohup` ignores this one and points stderr elsewhere: listening would undo it.
    if io::stderr().is_terminal() {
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
    let (code, why): (u8, &str) = match outcome {
        // `prompt` sends what waits rather than return `Waiting`.
        Outcome::Done | Outcome::Waiting => return ExitCode::SUCCESS,
        Outcome::Cancelled => (CANCELLED, "cancelled"),
        Outcome::Length => (STOPPED, "stopped: the response reached the output limit"),
        Outcome::Refusal => (STOPPED, "stopped: the model declined"),
        Outcome::ContextFull => (STOPPED, "stopped: the context is full"),
        Outcome::MaxTurns => (
            STOPPED,
            "stopped: no turns are left; -c or -s without a prompt continues",
        ),
    };
    eprintln!("{why}");
    ExitCode::from(code)
}

#[cfg(test)]
mod tests {
    use std::{error::Error as _, ffi::OsString, os::unix::ffi::OsStringExt as _};

    use fi::log::Level;

    use super::{log_level, tool_env};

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
