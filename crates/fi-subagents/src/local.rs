// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Children that are sessions of fi, in its own process.

use std::{error::Error, fmt, iter, sync::Arc};

use fi_core::{Ended, Outcome, Provider};
use fi_extension::Extensions;
use fi_runtime::{Extended, Limits, Message, Toolbox, User};
use fi_store::Session;

use crate::contract::{Agent, BoxFuture, Child, Open, Opened, Refused};

/// Runs children as sessions of fi. It reads no configuration: `make` opens the session, with all
/// that a prompt needs.
pub struct Local<M> {
    make: M,
}

impl<M> Local<M> {
    /// Children that `make` opens.
    pub const fn new(make: M) -> Self {
        Self { make }
    }
}

impl<M> fmt::Debug for Local<M> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Local").finish_non_exhaustive()
    }
}

/// An open session, and what its prompts run with.
#[derive(Debug)]
pub struct Made<P> {
    /// The session.
    pub session: Session,
    /// Its tools.
    pub toolbox: Toolbox,
    /// Those the tools were made with.
    pub extensions: Arc<Extensions>,
    /// Its model.
    pub provider: P,
    /// The limits of each prompt.
    pub limits: Limits,
    /// As [`Opened::notes`].
    pub notes: Vec<String>,
}

impl<M, F, P> Agent for Local<M>
where
    M: Fn(Open) -> F + Send + Sync,
    F: Future<Output = Result<Made<P>, Refused>> + Send + 'static,
    P: Provider + Send + Sync + 'static,
{
    fn open(&self, open: Open) -> BoxFuture<'_, Result<Opened, Refused>> {
        let made = (self.make)(open);
        Box::pin(async {
            let mut made = made.await?;
            let notes = std::mem::take(&mut made.notes);
            Ok(Opened {
                child: Box::new(made),
                notes,
            })
        })
    }
}

impl<P: Provider + Send + Sync> Child for Made<P> {
    fn session(&self) -> i64 {
        self.session.id()
    }

    fn work<'a>(&'a mut self, message: Message, user: User<'a>) -> BoxFuture<'a, Ended> {
        Box::pin(async move {
            let tools = Extended {
                tools: &self.toolbox,
                extensions: &self.extensions,
            };
            let (session, limits) = (&mut self.session, self.limits);
            let message = Some(message);
            match fi_runtime::prompt(&self.provider, &tools, session, message, limits, user).await {
                Ok(outcome) => ended(outcome),
                Err(error) => Ended::Failed(chain(&error)),
            }
        })
    }
}

fn ended(outcome: Outcome) -> Ended {
    let why = match outcome {
        Outcome::Done => return Ended::Done,
        Outcome::Cancelled => return Ended::Stopped,
        Outcome::Length => "its last answer reached the output limit",
        Outcome::Refusal => "its model declined to answer",
        Outcome::MaxTurns => "it used all its turns",
        // `prompt` goes on after these.
        Outcome::ContextFull | Outcome::Waiting => "it stopped in the middle of its work",
    };
    Ended::Failed(why.to_owned())
}

/// An error and its causes, in one line.
fn chain(error: &dyn Error) -> String {
    iter::successors(Some(error), |cause| (*cause).source())
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(": ")
}
