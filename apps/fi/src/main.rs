//! `fi "<prompt>"`: one prompt, answered in a new session. `fi login` and `fi logout`.

mod config;
mod login;
mod screen;

use std::{
    env, error::Error, ffi::OsString, future, io, iter, path::PathBuf, process, process::ExitCode,
    sync::Arc,
};

use clap::{CommandFactory as _, Parser, Subcommand, error::ErrorKind};
use fi::log::{self, Level, Log, LogError};
use fi_anthropic::{Anthropic, AnthropicError, Login, LoginError, Method};
use fi_core::{Event, Limits, LoopError, Outcome};
use fi_extension::{Extensions, rtk};
use fi_runtime::{Extended, NewSession, NuError, StartError, Toolbox, Untrusted};
use fi_store::{Store, StoreError};
use mimalloc::MiMalloc;
use tokio::sync::{mpsc, watch};

use crate::{
    config::{Config, ConfigError, Trusted},
    screen::Screen,
};

/// Faster than the system's on large tables and JSON, and much faster than musl's on threads.
#[global_allocator]
static ALLOCATOR: MiMalloc = MiMalloc;

/// The context size that stops the loop: none, since nothing compacts yet.
const CONTEXT: u64 = u64::MAX;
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
}

/// Why `fi` failed.
#[derive(Debug, thiserror::Error)]
enum FiError {
    #[error("cannot find the home directory: set HOME or {0}")]
    Home(&'static str),
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error("FI_LOG is not a log level")]
    Level(#[source] serde::de::value::Error),
    #[error(transparent)]
    Log(#[from] LogError),
    #[error("cannot read the working directory")]
    Cwd(#[source] io::Error),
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
    #[error(transparent)]
    Loop(#[from] LoopError<AnthropicError, StoreError>),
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
    match (args.command, args.prompt) {
        (Some(Command::Login { code }), _) => {
            let method = if code { Method::Code } else { Method::Browser };
            login::sign_in(&Login::at(&data_dir()?), method).await?;
        }
        (Some(Command::Logout), _) => login::sign_out(&Login::at(&data_dir()?))?,
        (None, Some(prompt)) => return ask(prompt).await.map(report),
        (None, None) => Args::command()
            .error(ErrorKind::MissingRequiredArgument, "a prompt is required")
            .exit(),
    }
    Ok(ExitCode::SUCCESS)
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

/// Answers a prompt in a new session.
async fn ask(prompt: String) -> Result<Outcome, FiError> {
    // First, so that a broken file leaves no session and sends no request.
    let user = xdg_dir("XDG_CONFIG_HOME", ".config")?;
    let settings = user.join("config.toml");
    let config: Config = config::read(&settings)?;
    let rtk: config::Extension = config::read(&user.join("extensions/rtk.toml"))?;
    let level = log_level(env::var_os("FI_LOG"), config.log.level)?;
    let data = data_dir()?;
    // Before the store, so that a missing credential leaves no empty session.
    let (provider, credential) = provider(Login::at(&data), config.model)?;
    let provider = provider.with_cache(config.anthropic.cache);
    // A prompt is worth answering without its log.
    let log: Option<Log> = start_log(level)
        .inspect_err(|error| explain("warning", error))
        .ok();
    let store = Store::open(&data)?;
    let cwd: PathBuf = env::current_dir().map_err(FiError::Cwd)?;
    let specs = fi_runtime::specs()
        .map_err(io::Error::from)
        .map_err(FiError::Specs)?;
    let trust: Vec<PathBuf> = config.trust.into_iter().map(|Trusted(path)| path).collect();
    let env = tool_env(env::vars_os());
    let mut extensions = Extensions::default();
    if rtk.enabled {
        extensions.0.push(rtk::extension(&cwd, env.clone()));
    }
    let extensions = Arc::new(extensions);
    let new = NewSession {
        format: config.store.format,
        cwd: &cwd,
        user: &user,
        trust: &trust,
        specs: &specs,
        effort: config.effort,
    };
    let (mut session, untrusted) = fi_runtime::start(store, new, &extensions).await?;
    eprintln!("session {}, {credential}", session.id());
    if let Some(Untrusted { file, root }) = untrusted {
        eprintln!(
            "not used: {}; to use it, add \"{}\" to trust in {}",
            file.display(),
            root.display(),
            settings.display(),
        );
    }
    let toolbox = Toolbox::new(session.directory(), &cwd, env, Arc::clone(&extensions))?;
    let tools = Extended {
        tools: &toolbox,
        extensions: &extensions,
    };

    let (cancel, cancelled) = watch::channel(false);
    tokio::spawn(interrupt(cancel));
    let (events, mut shown) = mpsc::unbounded_channel::<Event>();
    let mut limits = Limits {
        turns: config.max_turns.get(),
        context: CONTEXT,
    };
    let mut screen = Screen::default();
    let answer = async {
        let outcome = fi_runtime::prompt(
            &provider,
            &tools,
            &mut session,
            prompt,
            &mut limits,
            &events,
            &cancelled,
        )
        .await;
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
    if let Some(log) = log {
        log.write_metrics();
    }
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

/// The first Ctrl-C cancels, the second exits at once.
async fn interrupt(cancel: watch::Sender<bool>) {
    if tokio::signal::ctrl_c().await.is_ok() {
        cancel.send_replace(true);
        if tokio::signal::ctrl_c().await.is_ok() {
            process::exit(i32::from(CANCELLED));
        }
    }
    // Dropping the sender would cancel.
    future::pending::<()>().await;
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
        Outcome::Done => return ExitCode::SUCCESS,
        Outcome::Cancelled => (CANCELLED, "cancelled"),
        Outcome::Length => (STOPPED, "stopped: the response reached the output limit"),
        Outcome::Refusal => (STOPPED, "stopped: the model declined"),
        Outcome::ContextFull => (STOPPED, "stopped: the context is full"),
        Outcome::MaxTurns => (STOPPED, "stopped: no turns are left"),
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
