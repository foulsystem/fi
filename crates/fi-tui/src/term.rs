// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The terminal: how it is taken and given back, and the loop that waits and draws.

use std::{
    env,
    ffi::OsString,
    future,
    io::{self, Stdout},
    mem, panic,
    pin::Pin,
    sync::{Mutex, Once, OnceLock, PoisonError},
    thread,
    time::{Duration, Instant, SystemTime},
};

use crossterm::{
    cursor,
    event::{
        DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        EventStream, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
        PushKeyboardEnhancementFlags,
    },
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use futures_core::Stream as _;
use ratatui::{Terminal, backend::CrosstermBackend};
use rustix::{
    process::{Signal, kill_current_process_group},
    termios::{self, OptionalActions, Termios},
};
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::mpsc::{UnboundedReceiver, UnboundedSender},
};

use crate::{
    Command, Update,
    app::{App, Effect},
    clipboard,
    editor::Editing,
    footer, print,
    view::SPIN,
};

/// The least time between two drawings.
const FRAME: Duration = Duration::from_millis(33);

/// How long a signal that stops fi may take to do so.
const STOPPING: Duration = Duration::from_millis(100);

/// How the terminal was before the UI took it.
static ORIGINAL: OnceLock<Termios> = OnceLock::new();

/// The terminal is the one of the UI.
static TAKEN: Mutex<bool> = Mutex::new(false);

/// Why the UI could not go on.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The loop could not be started.
    #[error("cannot start the UI")]
    Runtime(#[source] io::Error),
    /// Stdin is not a terminal.
    #[error("cannot read the state of the terminal")]
    State(#[source] rustix::io::Errno),
    /// The terminal could not be taken.
    #[error("cannot set up the terminal")]
    Setup(#[source] io::Error),
    /// The terminal could not be written.
    #[error("cannot draw")]
    Draw(#[source] io::Error),
    /// The terminal could not be read.
    #[error("cannot read the keys")]
    Keys(#[source] io::Error),
    /// The terminal is gone.
    #[error("the keys of the terminal ended")]
    Closed,
}

fn taken() -> std::sync::MutexGuard<'static, bool> {
    TAKEN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Takes the terminal: raw mode, the alternate screen, the mouse and bracketed paste.
fn take() -> Result<(), Error> {
    static HOOK: Once = Once::new();
    // Read once: an editor may leave it otherwise.
    if let Some(original) = ORIGINAL.get() {
        termios::tcsetattr(io::stdin(), OptionalActions::Now, original).map_err(Error::State)?;
    } else {
        let original = termios::tcgetattr(io::stdin()).map_err(Error::State)?;
        ORIGINAL.get_or_init(|| original);
    }
    HOOK.call_once(|| {
        let ui = thread::current().id();
        let before = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            let current = thread::current();
            // A panic of the main thread ends the process.
            if current.id() == ui || current.name() == Some("main") {
                restore();
            } else if *taken() {
                // Its owner catches it, as for a command of nushell. To print it would garble
                // the screen, and to give the terminal back would blank the UI that goes on.
                return;
            }
            before(info);
        }));
    });
    let mut out = io::stdout().lock();
    *taken() = true;
    terminal::enable_raw_mode().map_err(Error::Setup)?;
    // Without the flags, a terminal cannot tell `Ctrl+Shift+F` from `Ctrl+F`. One that does not
    // know them ignores them.
    execute!(
        out,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste,
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES),
    )
    .map_err(Error::Setup)
}

/// Gives the terminal back as it was: screen, mouse, paste and keys. It does nothing if the UI
/// does not have it, so it may be called at any time, as before the process is ended.
#[expect(
    clippy::let_underscore_must_use,
    clippy::let_underscore_untyped,
    reason = "a terminal that is gone cannot be given back"
)]
pub fn restore() {
    let mut out = io::stdout().lock();
    if !mem::take(&mut *taken()) {
        return;
    }
    let _ = execute!(
        out,
        PopKeyboardEnhancementFlags,
        DisableBracketedPaste,
        DisableMouseCapture,
        LeaveAlternateScreen,
        cursor::Show,
    );
    let _ = terminal::disable_raw_mode();
    if let Some(original) = ORIGINAL.get() {
        let _ = termios::tcsetattr(io::stdin(), OptionalActions::Now, original);
    }
}

/// Gives the terminal back when dropped.
struct Taken;

impl Drop for Taken {
    fn drop(&mut self) {
        restore();
    }
}

/// Runs the UI until the user quits or `updates` closes. It blocks, and needs the process to have
/// a terminal as stdin and stdout; nothing else may write to it meanwhile. At the end the
/// conversation is printed to the normal screen.
///
/// # Errors
///
/// The terminal cannot be set up, read or written.
pub fn run(
    updates: UnboundedReceiver<Update>,
    commands: UnboundedSender<Command>,
) -> Result<(), Error> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(Error::Runtime)?;
    let mut app = App::default();
    let ended = runtime.block_on(async {
        let _taken = Taken;
        take()?;
        serve(&mut app, updates, commands).await
    });
    #[expect(
        clippy::let_underscore_must_use,
        clippy::let_underscore_untyped,
        reason = "the terminal may be gone, and then there is no one to print for"
    )]
    let _ = print::conversation(&mut app);
    ended
}

/// The next key, paste or mouse event. It waits for ever without a source of them.
async fn read(keys: &mut Option<EventStream>) -> Option<io::Result<crossterm::event::Event>> {
    match *keys {
        Some(ref mut keys) => {
            future::poll_fn(|context| Pin::new(&mut *keys).poll_next(context)).await
        }
        None => future::pending().await,
    }
}

/// The text of the editor, once it ends. It waits for ever without one.
async fn edited(editing: &mut Option<Editing>) -> Result<String, String> {
    match *editing {
        Some(ref mut editing) => editing.wait().await,
        None => future::pending().await,
    }
}

async fn sleep(until: Option<Instant>) {
    match until {
        Some(until) => tokio::time::sleep_until(until.into()).await,
        None => future::pending().await,
    }
}

/// Draws the window, and returns the time of day it shows.
fn draw(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    app: &mut App,
) -> Result<SystemTime, Error> {
    let wall = SystemTime::now();
    // Held so that the terminal is not given back in the middle of a drawing.
    let _out = io::stdout().lock();
    if *taken() {
        let now = Instant::now();
        terminal
            .draw(|frame| {
                let area = frame.area();
                app.draw(area, frame.buffer_mut(), now, wall);
            })
            .map_err(Error::Draw)?;
    }
    Ok(wall)
}

/// Takes the terminal back from an editor, to draw all of it again.
fn retake(terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> Result<EventStream, Error> {
    take()?;
    // Not `Terminal::clear`: it asks the terminal where the cursor is, and what a dropped
    // `EventStream` leaves behind makes crossterm give up on the answer at once.
    let size = terminal.size().map_err(Error::Draw)?;
    terminal.resize(size.into()).map_err(Error::Draw)?;
    Ok(EventStream::new())
}

/// Shows what went wrong in the conversation.
fn fail(app: &mut App, message: String) {
    app.update(Update::Error(message), Instant::now(), SystemTime::now());
}

/// Gives the terminal back and stops fi until the shell continues it, then takes the terminal again.
/// Nothing else may read the keys meanwhile.
async fn suspend(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    app: &mut App,
) -> Result<EventStream, Error> {
    restore();
    if let Err(error) = stop().await {
        fail(app, format!("cannot suspend: {error}"));
    }
    retake(terminal)
}

/// Stops the process group of fi until the shell that started it continues it. The commands fi runs
/// have their own groups and go on. Without such a shell, the system ignores the signal and this
/// returns soon.
async fn stop() -> io::Result<()> {
    let mut continued = signal(SignalKind::from_raw(Signal::CONT.as_raw()))?;
    kill_current_process_group(Signal::TSTP)?;
    // The signal may stop fi only a moment after it is sent. The terminal is not taken before that.
    drop(tokio::time::timeout(STOPPING, continued.recv()).await);
    Ok(())
}

async fn serve(
    app: &mut App,
    mut updates: UnboundedReceiver<Update>,
    commands: UnboundedSender<Command>,
) -> Result<(), Error> {
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout())).map_err(Error::Setup)?;
    let editor: Option<OsString> = ["VISUAL", "EDITOR"]
        .into_iter()
        .filter_map(env::var_os)
        .find(|editor| !editor.is_empty());
    let mut keys = Some(EventStream::new());
    let mut editing: Option<Editing> = None;
    let mut drawn = Instant::now();
    let mut wall = SystemTime::now();
    let mut changed = true;
    loop {
        // Nothing to do costs nothing: without a change and without work there is no timer but
        // the one for the minute of the cache, until it expires.
        let due = if editing.is_some() {
            None
        } else if changed {
            Some(drawn + FRAME)
        } else if app.busy() {
            Some(drawn + SPIN)
        } else {
            app.footer
                .cache
                .and_then(|until| footer::cache_change(until, wall))
                .map(|wait| drawn + wait)
        };
        let effects = tokio::select! {
            biased;
            () = sleep(due) => {
                wall = draw(&mut terminal, app)?;
                drawn = Instant::now();
                changed = false;
                continue;
            }
            read = read(&mut keys) => match read {
                Some(Ok(input)) => app.input(input, Instant::now()),
                Some(Err(error)) if error.kind() == io::ErrorKind::Interrupted => Vec::new(),
                Some(Err(error)) => return Err(Error::Keys(error)),
                None => return Err(Error::Closed),
            },
            update = updates.recv() => {
                let Some(update) = update else {
                    break;
                };
                app.update(update, Instant::now(), SystemTime::now());
                // Only what is there now, so that a stream of pieces does not stop the drawing.
                for _ in 0..updates.len() {
                    if let Ok(update) = updates.try_recv() {
                        app.update(update, Instant::now(), SystemTime::now());
                    }
                }
                Vec::new()
            }
            text = edited(&mut editing) => {
                editing = None;
                keys = Some(retake(&mut terminal)?);
                app.edited(text);
                Vec::new()
            }
        };
        changed = true;
        for effect in effects {
            match effect {
                Effect::Command(command) => {
                    let quit = matches!(command, Command::Quit);
                    if commands.send(command).is_err() || quit {
                        return Ok(());
                    }
                }
                Effect::Copy(text) => {
                    if let Err(error) = clipboard::copy(&text) {
                        fail(app, format!("cannot copy: {error}"));
                    }
                }
                Effect::Suspend => {
                    drop(keys.take());
                    keys = Some(suspend(&mut terminal, app).await?);
                }
                Effect::Edit(text) => {
                    let Some(ref editor) = editor else {
                        app.edited(Err("set VISUAL or EDITOR to use an editor".to_owned()));
                        continue;
                    };
                    // The editor has the terminal to itself.
                    keys = None;
                    restore();
                    match Editing::start(editor, &text) {
                        Ok(started) => editing = Some(started),
                        Err(error) => {
                            keys = Some(retake(&mut terminal)?);
                            app.edited(Err(error));
                        }
                    }
                }
            }
        }
    }
    if let Some(editing) = editing {
        editing.stop().await;
    }
    Ok(())
}
