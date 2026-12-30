// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The commands of the user in the shell of the model, and the messages that wait for those typed
//! before them.

use std::{
    collections::VecDeque,
    future::{self, Future},
    mem,
    pin::Pin,
    sync::Arc,
};

use fi_runtime::{Message, Toolbox, UserCommand, When};
use fi_tui::Update;
use tokio::sync::watch;

/// What the UI asked for that is not done, in its order.
enum Asked {
    Run { command: String, told: bool },
    Say(When, String),
}

/// The command that runs.
struct Running {
    /// `None` when it is stopped before it runs.
    ran: Pin<Box<dyn Future<Output = Option<UserCommand>>>>,
    cancel: watch::Sender<bool>,
    /// Whether the model is told about it.
    told: bool,
}

/// Runs one command at a time. It goes on only while [`Shell::ended`] is awaited.
#[derive(Default)]
pub(super) struct Shell {
    asked: VecDeque<Asked>,
    running: Option<Running>,
    /// The commands that the next message takes with it.
    told: Vec<UserCommand>,
}

impl Shell {
    pub(super) fn run(&mut self, command: String, told: bool) {
        self.asked.push_back(Asked::Run { command, told });
    }

    pub(super) fn say(&mut self, when: When, text: String) {
        self.asked.push_back(Asked::Say(when, text));
    }

    /// Unless a command runs: starts the command that is next, or returns the message that is,
    /// with the commands run before it.
    pub(super) fn next(&mut self, toolbox: &Arc<Toolbox>) -> Option<(When, Message)> {
        if self.running.is_some() {
            return None;
        }
        match self.asked.pop_front()? {
            Asked::Say(when, text) => {
                let commands = mem::take(&mut self.told);
                Some((when, Message { text, commands }))
            }
            Asked::Run { command, told } => {
                let toolbox = Arc::clone(toolbox);
                let (cancel, cancelled) = watch::channel(false);
                self.running = Some(Running {
                    ran: Box::pin(async move { toolbox.user_command(&command, &cancelled).await }),
                    cancel,
                    told,
                });
                None
            }
        }
    }

    /// What the UI shows once the command that runs ends. Pends for ever when none does.
    pub(super) async fn ended(&mut self) -> Update {
        let Some(ref mut running) = self.running else {
            return future::pending().await;
        };
        let ran = running.ran.as_mut().await;
        let told = running.told;
        self.running = None;
        let Some(ran) = ran else {
            return Update::ShellRan {
                output: "stopped before it ran".to_owned(),
                failed: true,
            };
        };
        let update = Update::ShellRan {
            output: ran.output.clone(),
            failed: ran.failed,
        };
        if told {
            self.told.push(ran);
        }
        update
    }

    /// Stops the command that runs. Those that wait still run.
    pub(super) fn stop(&self) {
        if let Some(ref running) = self.running {
            running.cancel.send_replace(true);
        }
    }

    /// Stops the command that runs and forgets those that wait: fi ends.
    pub(super) fn cancel(&mut self) {
        self.asked.clear();
        self.stop();
    }

    /// [`Shell::cancel`], then waits for the end of the command and forgets what the model was to
    /// be told: fi leaves the session.
    pub(super) async fn close(&mut self) {
        self.cancel();
        if self.running.is_some() {
            drop(self.ended().await);
        }
        self.told.clear();
    }

    /// The messages that wait for a command.
    pub(super) fn held(&self) -> impl Iterator<Item = (When, &str)> {
        self.asked.iter().filter_map(|asked| match *asked {
            Asked::Say(when, ref text) => Some((when, text.as_str())),
            Asked::Run { .. } => None,
        })
    }

    /// Takes back the messages that wait for a command.
    pub(super) fn unhold(&mut self) -> Vec<String> {
        let mut texts: Vec<String> = Vec::new();
        for asked in mem::take(&mut self.asked) {
            match asked {
                Asked::Say(_, text) => texts.push(text),
                run @ Asked::Run { .. } => self.asked.push_back(run),
            }
        }
        texts
    }

    /// Takes the commands of a message that was not stored, for the next one.
    pub(super) fn give_back(&mut self, mut commands: Vec<UserCommand>) {
        commands.append(&mut self.told);
        self.told = commands;
    }
}

#[cfg(test)]
mod tests {
    use super::{Shell, UserCommand};

    #[test]
    fn commands_given_back_go_before_those_that_ran_since() {
        let command = |line: &str| UserCommand {
            command: line.to_owned(),
            output: String::new(),
            failed: false,
        };
        let mut shell = Shell::default();
        shell.told.push(command("later"));

        shell.give_back(vec![command("earlier")]);

        assert_eq!(shell.told, [command("earlier"), command("later")]);
    }
}
