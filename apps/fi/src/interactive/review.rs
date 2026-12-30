// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What `/review` shows, of what the toolbox found.

use fi_runtime::{Changed, Kind, Review, ReviewError, Sign};
use fi_tui::{ReviewFile, ReviewKind, ReviewLine, ReviewSign, Update};
use tokio::task::JoinError;

use crate::described;

/// What the toolbox was asked for.
pub(super) type Found = Result<Review, ReviewError>;

/// The review of `answer`, or why nothing is shown.
pub(super) fn update(answer: Result<Found, JoinError>) -> Update {
    let notice = match answer {
        Ok(Ok(Review::Changes(files))) if !files.is_empty() => {
            return Update::Review(files.into_iter().map(file).collect());
        }
        Ok(Ok(Review::Changes(_))) => "nothing changed since the last prompt started",
        Ok(Ok(Review::NoRepository)) => "nothing to review: not in a git repository",
        Ok(Ok(Review::NoBase)) => "nothing to review: no snapshot was taken as a prompt started",
        Ok(Err(error)) => return Update::Error(described(&error)),
        Err(error) => return Update::Error(described(&error)),
    };
    Update::Notice(notice.to_owned())
}

fn file(changed: Changed) -> ReviewFile {
    let kind = match changed.kind {
        Kind::Added => ReviewKind::Added,
        Kind::Deleted => ReviewKind::Deleted,
        Kind::Modified => ReviewKind::Modified,
        Kind::Renamed => ReviewKind::Renamed,
        Kind::Binary => ReviewKind::Binary,
    };
    let hunks = changed.hunks.map(|hunks| {
        let hunks = hunks.into_iter();
        hunks
            .map(|hunk| hunk.lines.into_iter().map(line).collect())
            .collect()
    });
    ReviewFile {
        path: changed.path,
        from: changed.from,
        kind,
        hunks,
    }
}

fn line(line: fi_runtime::Line) -> ReviewLine {
    let sign = match line.sign {
        Sign::Added => ReviewSign::Added,
        Sign::Removed => ReviewSign::Removed,
        Sign::Same => ReviewSign::Same,
    };
    ReviewLine {
        sign,
        number: line.number,
        text: line.text,
    }
}
