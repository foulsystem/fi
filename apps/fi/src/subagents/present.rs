// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Opens the sessions that `fi-subagents` runs, as fi opens those of the user.

use std::{error::Error, io, path::Path, sync::Arc};

use fi_anthropic::Anthropic;
use fi_core::Catalog as _;
use fi_runtime::{Limits, Trust};
use fi_store::Store;
use fi_subagents::{Local, Made, New, Open, Refused};
pub(crate) use fi_subagents::{Runner, Subagents};

use crate::{
    FiError, Kept, Place, Stored, cache, capped, carry_on,
    config::{self, Config},
    described, directory, kept, kept_in, left_out, limits,
    mcp::{self, Listed},
    open_store, skill_places, trust,
};

pub(crate) fn new(enabled: bool) -> (Option<Subagents>, Option<Runner>) {
    enabled.then(Subagents::new).unzip()
}

/// What children are made from.
struct Seed {
    /// Where the root works.
    place: Place,
    provider: Anthropic,
    /// For what neither the call nor a session says.
    configured: Kept,
    limits: Limits,
}

/// Runs the children in a task of their own, until the runtime ends.
pub(crate) fn run(
    runner: Runner,
    place: &Place,
    provider: Anthropic,
    configured: Kept,
    config: &Config,
) -> Result<(), FiError> {
    let store = open_store(&place.data)?;
    // As without the UI: nothing runs after the answer of a child.
    let cache = cache(config, false);
    let seed = Arc::new(Seed {
        place: Place {
            // An answer for this time holds for the children too.
            trust: place.trust.clone(),
            ..place.moved(place.cwd.clone(), Vec::new())?
        },
        provider: provider.with_cache(cache),
        configured,
        limits: limits(config, cache),
    });
    let make = move |asked| {
        let seed = Arc::clone(&seed);
        async move {
            let opened = match asked {
                Open::New(new) => seed.start(new).await,
                Open::Stored(id) => seed.resume(id).await,
            };
            opened.map_err(|error| match error.downcast::<Refused>() {
                Ok(refused) => *refused,
                Err(error) => Refused(described(&*error)),
            })
        }
    };
    tokio::spawn(runner.run(store, Local::new(make)));
    Ok(())
}

/// Why a child was not opened. Its text goes to the model, whatever it is.
type Failed = Box<dyn Error + Send + Sync>;

impl Seed {
    async fn start(&self, new: New) -> Result<Made<Anthropic>, Failed> {
        let store = open_store(&self.place.data)?;
        let parent = store.snapshot(new.parent)?;
        let mut kept: Kept = kept_in(&parent.history, self.configured.clone());
        if let Some(model) = new.model {
            known(&store, &model)?;
            kept.model = model;
        }
        if let Some(effort) = new.effort {
            kept.effort = effort;
        }
        let limits = capped(self.limits, &store, &kept.model)?;
        let Listed { specs, left } = mcp::tools(self.place.mcp.as_ref(), None).await;
        let place = self.place.moved(new.cwd, specs)?;
        let (trust, untrusted) = self.trusted(&place)?;
        let workspace = place.workspace();
        let (session, loaded) = place
            .start(store, &workspace, &trust, kept.effort, Some(new.call))
            .await?;
        let notes = untrusted
            .into_iter()
            .chain(loaded.left.iter().map(left_out))
            .chain(left)
            .collect();
        Ok(Made {
            toolbox: place.toolbox(&session, workspace, false)?,
            extensions: place.extensions,
            provider: self.provider(kept.model),
            session,
            limits,
            notes,
        })
    }

    async fn resume(&self, id: i64) -> Result<Made<Anthropic>, Failed> {
        let store = open_store(&self.place.data)?;
        let mut session = open_store(&self.place.data)?.resume(id)?;
        let cwd = directory(&session)?;
        let Listed { specs, .. } = mcp::tools(self.place.mcp.as_ref(), mcp::stored(&session)).await;
        let place = self.place.moved(cwd, specs)?;
        let mut otherwise = self.configured.clone();
        // It has no response when its first request failed.
        if let Some(model) = session.asked_model()? {
            otherwise.model = model;
        }
        let kept: Kept = kept(&session, None, otherwise)?;
        let limits = capped(self.limits, &store, &kept.model)?;
        let toolbox = place.toolbox(&session, place.workspace(), true)?;
        let stored = Stored {
            adoption: None,
            from: None,
            effort: None,
            asked_next: true,
        };
        carry_on(&place, &mut session, &toolbox, stored).await?;
        Ok(Made {
            session,
            toolbox,
            extensions: place.extensions,
            provider: self.provider(kept.model),
            limits,
            notes: Vec::new(),
        })
    }

    /// Never in fast mode: it costs more, and nobody waits for each word of a child.
    fn provider(&self, model: String) -> Anthropic {
        let mut provider = self.provider.clone();
        provider.set_model(model);
        provider.set_fast(false);
        provider
    }

    /// What the user trusts, and what is not used in `place` since they have not decided about it: a
    /// child asks nothing.
    fn trusted(&self, place: &Place) -> Result<(Trust, Option<String>), Failed> {
        let path = place.user.join(trust::FILE);
        let home = config::home();
        let mut trust: Trust = match self.place.trust {
            Some(ref trust) => trust.clone(),
            None => trust::load(&path, home.as_deref())?,
        };
        let skills = skill_places(&place.user);
        let Some(undecided) = fi_runtime::undecided(&place.cwd, &skills, &trust) else {
            return Ok((trust, None));
        };
        let mut said: Vec<u8> = Vec::new();
        let nobody = None::<io::Empty>;
        let home: Option<&Path> = home.as_deref();
        trust::settle(&mut trust, &undecided, &path, home, nobody, &mut said)?;
        let said = String::from_utf8_lossy(&said).trim_end().to_owned();
        Ok((trust, Some(said)))
    }
}

/// Refuses a `model` that is not in the catalog, when there is one: its names are all that the model
/// of the parent can choose from.
fn known(store: &Store, model: &str) -> Result<(), Failed> {
    let models = store.models(Anthropic::NAME)?;
    if models.is_empty() || models.iter().any(|listed| listed.id == model) {
        return Ok(());
    }
    let names: Vec<&str> = models.iter().map(|listed| listed.id.as_str()).collect();
    let why = format!("no model {model}: there are {}", names.join(", "));
    Err(Refused(why).into())
}
