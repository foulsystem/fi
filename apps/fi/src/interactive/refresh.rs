// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Keeps a short cache while a long command runs or the user thinks: the last request is sent
//! again, just before its cache is lost.

use std::{
    future,
    time::{Duration, SystemTime},
};

use fi_anthropic::{Anthropic, CacheLifetime};
use fi_core::{Request, Stop, Tries, Try};
use fi_runtime::Answered;
use fi_store::Snapshot;
use tokio::{
    sync::oneshot,
    task::{JoinError, JoinSet},
    time::sleep,
};

/// The most refreshes after a response. With 5 minutes of cache they last about 33 minutes: a
/// longer pause costs less when the context is written again.
const MOST: u32 = 6;

/// The refreshes of the cache.
pub(super) struct Refreshes {
    lifetime: CacheLifetime,
    /// How many are left until the next response.
    left: u32,
    /// The one under way.
    running: JoinSet<Refreshed>,
    /// Dropping it stops the one under way.
    stop: Option<oneshot::Sender<()>>,
}

/// A refresh that ended.
pub(super) struct Refreshed {
    /// The entry that answers the request sent again.
    pub(super) by: i64,
    /// When the cache it refreshes was used before it.
    pub(super) before: SystemTime,
    /// The request, unless it could not be made.
    pub(super) tries: Vec<Try>,
}

impl Refreshed {
    /// When it kept the cache for another lifetime. None when it failed or the model declined.
    pub(super) fn at(&self) -> Option<SystemTime> {
        let last = self.tries.last()?;
        matches!(last.ended, Ok(stop) if stop != Stop::Refusal).then_some(last.started_at)
    }
}

impl Refreshes {
    /// None are left before the first response: a look at a session costs nothing.
    pub(super) fn new(lifetime: CacheLifetime) -> Self {
        Self {
            lifetime,
            left: 0,
            running: JoinSet::new(),
            stop: None,
        }
    }

    /// Counts from a new response on.
    pub(super) fn answered(&mut self) {
        self.left = MOST;
    }

    /// Refreshes no more until the next response.
    pub(super) fn end(&mut self) {
        self.left = 0;
    }

    /// How long until a cache last used at `used` has to be refreshed. None when it is not to be,
    /// or is lost already, as after the computer slept.
    pub(super) fn wait(&self, used: SystemTime, now: SystemTime) -> Option<Duration> {
        let after = self.lifetime.refresh_after()?;
        let age = now.duration_since(used).ok()?;
        let due = self.left > 0 && self.running.is_empty() && age < self.lifetime.duration();
        due.then(|| after.saturating_sub(age))
    }

    /// Sends `answered` of the session of `snapshot` again. Its cache was last used at `before`.
    pub(super) fn start(
        &mut self,
        provider: Anthropic,
        snapshot: Snapshot,
        answered: Answered,
        before: SystemTime,
    ) {
        self.left = self.left.saturating_sub(1);
        let (stop, stopped) = oneshot::channel::<()>();
        self.stop = Some(stop);
        self.running.spawn(async move {
            let tries = Tries::default();
            let request = Request {
                preamble: snapshot.preamble(),
                entries: &answered.entries,
                tries: &tries,
            };
            tokio::select! {
                biased;
                _ = stopped => {}
                // The try says how it ended, and the provider logs a failure.
                _ = provider.refresh(request) => {}
            }
            Refreshed {
                by: answered.by,
                before,
                tries: tries.into_vec(),
            }
        });
    }

    /// The refresh under way, once it has ended.
    pub(super) async fn next(&mut self) -> Option<Result<Refreshed, JoinError>> {
        self.running.join_next().await
    }

    /// Stops the refresh under way and returns it.
    pub(super) async fn stop(&mut self) -> Option<Result<Refreshed, JoinError>> {
        self.stop = None;
        self.next().await
    }
}

/// Ends after `wait`, or never without one.
pub(super) async fn due(wait: Option<Duration>) {
    match wait {
        Some(wait) => sleep(wait).await,
        None => future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use fi_anthropic::CacheLifetime;
    use fi_core::{Failure, ProviderId, Stop, Tries};

    use super::{MOST, Refreshed, Refreshes};

    #[test]
    fn a_refresh_that_failed_or_was_declined_kept_no_cache() {
        let kept = |ends: &[Result<Stop, Failure>]| {
            let tries = Tries::default();
            for ended in ends {
                let mut running = tries.start(ProviderId::new("p"), false, "m", None);
                running.record.ended = ended.clone();
            }
            let refreshed = Refreshed {
                by: 1,
                before: SystemTime::UNIX_EPOCH,
                tries: tries.into_vec(),
            };
            refreshed.at().is_some()
        };
        assert!(kept(&[Ok(Stop::Length)]));
        // Another model went on.
        assert!(kept(&[Ok(Stop::Refusal), Ok(Stop::Length)]));
        assert!(!kept(&[Ok(Stop::Refusal)]));
        assert!(!kept(&[Err(Failure::Timeout)]));
        assert!(!kept(&[]));
    }

    #[test]
    fn a_cache_is_refreshed_just_before_it_is_lost_and_only_after_a_response() {
        let used = SystemTime::UNIX_EPOCH + Duration::from_hours(1);
        let mut short = Refreshes::new(CacheLifetime::FiveMinutes);
        let wait = |refreshes: &Refreshes, age: u64| {
            refreshes
                .wait(used, used + Duration::from_secs(age))
                .map(|wait| wait.as_secs())
        };
        assert_eq!(wait(&short, 0), None);
        short.answered();
        for (age, expected) in [
            (0, Some(285)),
            (280, Some(5)),
            (285, Some(0)),
            (299, Some(0)),
            (300, None),
        ] {
            assert_eq!(wait(&short, age), expected, "{age}");
        }
        // The clock was set back.
        assert_eq!(short.wait(used, used - Duration::from_secs(1)), None);
        short.left -= MOST;
        assert_eq!(wait(&short, 0), None);

        let mut long = Refreshes::new(CacheLifetime::OneHour);
        long.answered();
        assert_eq!(wait(&long, 3599), None);
    }
}
