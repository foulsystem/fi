// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The children of a session, and what it is told of them.

use std::{path::Path, slice};

use fi_core::{Effort, Ended, Entry, Journal as _, Origin, Part, ProviderId, Report, Stop, Usage};
use proptest::prelude::*;

use super::{Scratch, raw, records::made, text};
use crate::{Places, Session, StoreError};

/// Adds a response to `session`.
fn answer(session: &mut Session, said: &str, stop: Stop) {
    let entry = Entry::Assistant {
        origin: Origin {
            provider: ProviderId::new("p"),
            model: "m".to_owned(),
        },
        parts: vec![Part::Text(said.to_owned())],
        native: raw("{}"),
        usage: Usage::default(),
    };
    session.append(&entry).unwrap();
    session.tries(&[made(Ok(stop))], true).unwrap();
}

/// A child that the last entry of `parent` starts, asked `task`.
fn child(scratch: &Scratch, parent: &Session, task: &str) -> Session {
    let call = parent.head().unwrap().unwrap();
    let mut child = scratch
        .store()
        .create_child(call, Path::new("/tmp"), "system", &[], &Places::default())
        .unwrap();
    child.append(&text(task)).unwrap();
    child
}

/// A session whose last entry is a response that goes on.
fn parent(scratch: &Scratch) -> Session {
    let mut parent = scratch.session();
    parent.append(&text("go")).unwrap();
    answer(&mut parent, "I delegate.", Stop::Tools);
    parent
}

fn told(scratch: &Scratch, session: &mut Session) -> Vec<Report> {
    let owed = scratch.store().owed(session.id()).unwrap();
    for report in &owed {
        session.append(&Entry::Report(report.clone())).unwrap();
    }
    owed
}

#[test]
fn a_child_is_reported_each_time_it_ends_and_not_while_it_works() {
    let scratch = Scratch::new("child-ends");
    let mut parent = parent(&scratch);
    let mut asked = child(&scratch, &parent, "Look\nclosely");
    answer(&mut asked, "Found.", Stop::Done);
    assert_eq!(told(&scratch, &mut parent), [], "it is in use");

    let (id, entry) = (asked.id(), asked.head().unwrap().unwrap());
    let known = scratch.store().report(parent.id(), id).unwrap();
    drop(asked);
    let report = Report {
        session: id,
        entry,
        task: "Look".to_owned(),
        ended: Ended::Done,
        text: "Found.".to_owned(),
    };
    assert_eq!(known.as_ref(), Some(&report), "the caller knows it ended");
    assert_eq!(told(&scratch, &mut parent), slice::from_ref(&report));
    assert_eq!(told(&scratch, &mut parent), []);
    assert_eq!(scratch.store().report(parent.id(), id).unwrap(), None);

    let mut resumed = scratch.resume(id).unwrap();
    resumed.append(&text("more")).unwrap();
    let entry = resumed.head().unwrap().unwrap();
    drop(resumed);
    let report = Report {
        entry,
        ended: Ended::Interrupted,
        text: String::new(),
        ..report
    };
    assert_eq!(told(&scratch, &mut parent), [report]);
}

#[test]
fn each_branch_hears_of_the_calls_before_it_and_of_no_other() {
    let scratch = Scratch::new("child-branches");
    let mut parent = parent(&scratch);
    let call = parent.head().unwrap();
    let mut first = child(&scratch, &parent, "first");
    answer(&mut first, "ok", Stop::Done);
    let id = first.id();
    drop(first);
    assert_eq!(told(&scratch, &mut parent).len(), 1);
    answer(&mut parent, "I delegate again.", Stop::Tools);
    drop(child(&scratch, &parent, "second"));

    // The report is on the other branch, and so is the second call.
    let second = scratch.store().children(parent.id()).unwrap()[1].id;
    let apart = |child| scratch.store().is_apart(parent.id(), child).unwrap();
    assert_eq!([id, second].map(apart), [false, false]);
    parent.branch(call).unwrap();
    let apart = |child| scratch.store().is_apart(parent.id(), child).unwrap();
    assert_eq!([id, second].map(apart), [false, true]);
    let owed = told(&scratch, &mut parent);
    let sessions: Vec<i64> = owed.iter().map(|report| report.session).collect();
    assert_eq!(sessions, [id]);
    assert_eq!(told(&scratch, &mut parent), []);
}

#[test]
fn a_child_is_done_once_it_answered_the_reports_of_its_own() {
    let scratch = Scratch::new("child-waits");
    let parent = parent(&scratch);
    let mut middle = child(&scratch, &parent, "middle");
    answer(&mut middle, "I delegate too.", Stop::Tools);
    let mut lowest = child(&scratch, &middle, "lowest");
    answer(&mut middle, "I wait.", Stop::Done);
    let id = middle.id();
    drop(middle);
    let ended = || {
        let owed = scratch.store().owed(parent.id()).unwrap();
        assert_eq!(owed.len(), 1, "only its own child: {owed:?}");
        assert_eq!(owed[0].session, id);
        owed[0].ended.clone()
    };

    assert_eq!(ended(), Ended::Interrupted, "its child works");
    answer(&mut lowest, "Done.", Stop::Done);
    drop(lowest);
    assert_eq!(ended(), Ended::Interrupted, "it was not told");
    let mut middle = scratch.resume(id).unwrap();
    assert_eq!(told(&scratch, &mut middle).len(), 1);
    drop(middle);
    assert_eq!(ended(), Ended::Interrupted, "it did not answer");
    answer(&mut scratch.resume(id).unwrap(), "All done.", Stop::Done);
    assert_eq!(ended(), Ended::Done);
}

#[test]
fn a_caller_is_known_by_its_last_entry_and_its_directory() {
    let scratch = Scratch::new("child-caller");
    let parent = parent(&scratch);
    let caller = scratch.store().caller(parent.id()).unwrap();
    assert_eq!(Some(caller.entry), parent.head().unwrap());
    assert_eq!(caller.cwd, parent.cwd());
    let none = scratch.store().caller(99);
    assert!(matches!(none, Err(StoreError::NoSession(99))), "{none:?}");
}

#[test]
fn a_child_is_listed_by_its_parent_only() {
    let scratch = Scratch::new("child-listed");
    let parent = parent(&scratch);
    let asked = child(&scratch, &parent, "Look\nclosely");
    let children = parent.children().unwrap();
    let listed: Vec<(i64, &str)> = children
        .iter()
        .map(|child| (child.id, child.task.as_str()))
        .collect();
    assert_eq!(listed, [(asked.id(), "Look")]);
    let stored = scratch.store().children(parent.id()).unwrap();
    assert_eq!(stored[0].id, asked.id());
    assert_eq!(scratch.latest("/tmp"), Some(parent.id()));
    let listed = scratch.store().sessions().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, parent.id());
}

#[test]
fn the_sessions_below_one_are_listed_as_a_tree_with_how_each_ended() {
    let scratch = Scratch::new("child-tree");
    let mut top = parent(&scratch);
    let call = top.head().unwrap();
    let mut first = child(&scratch, &top, "first");
    answer(&mut first, "I delegate too.", Stop::Tools);
    let second = child(&scratch, &top, "second");
    let mut lowest = child(&scratch, &first, "lowest");
    answer(&mut lowest, "ok", Stop::Done);
    let ids = [first.id(), lowest.id(), second.id()];
    let tree = || {
        let listed = scratch.store().descendants(top.id()).unwrap();
        let shown = listed.into_iter();
        shown
            .map(|one| (one.id, one.depth, one.task, one.ended))
            .collect::<Vec<_>>()
    };
    let expected = |ended: [Option<Ended>; 3]| {
        let [first, lowest, second] = ended;
        vec![
            (ids[0], 1, "first".to_owned(), first),
            (ids[1], 2, "lowest".to_owned(), lowest),
            (ids[2], 1, "second".to_owned(), second),
        ]
    };
    assert_eq!(tree(), expected([None, None, None]), "all are in use");
    drop((first, second, lowest));
    let interrupted = Some(Ended::Interrupted);
    assert_eq!(
        tree(),
        expected([interrupted.clone(), Some(Ended::Done), interrupted.clone()])
    );

    // What a report says holds until the child goes on, and an effort is no work.
    let failed = Ended::Failed("no credit".to_owned());
    let store = scratch.store();
    let known = store.report(top.id(), ids[2]).unwrap().unwrap();
    let report = Report {
        ended: failed.clone(),
        ..known
    };
    top.append(&Entry::Report(report)).unwrap();
    let mut second = scratch.resume(ids[2]).unwrap();
    second.append(&Entry::Effort(Effort::Low)).unwrap();
    drop(second);
    // Children of another branch are listed too.
    top.branch(call).unwrap();
    let tree = || store.descendants(top.id()).unwrap().pop().unwrap();
    assert_eq!(tree().ended, Some(failed));
    let before = tree();
    assert!(before.started_at <= before.stored_at, "{before:?}");
    assert_eq!(before.cost, store.cost(ids[2]).unwrap());
    let mut second = scratch.resume(ids[2]).unwrap();
    second.append(&text("more")).unwrap();
    drop(second);
    assert_eq!(tree().ended, interrupted);
    assert_eq!(store.descendants(ids[2]).unwrap(), []);
}

#[test]
fn the_log_of_a_session_goes_on_from_an_entry() {
    let scratch = Scratch::new("child-log");
    let mut top = parent(&scratch);
    let store = scratch.store();
    let log = |after| -> Vec<i64> {
        let log = store.log(top.id(), after).unwrap();
        log.iter().map(|record| record.id).collect()
    };
    let all = log(None);
    assert_eq!(all.len(), 2);
    assert_eq!(log(Some(all[0])), [all[1]]);
    assert_eq!(log(Some(all[1])), [0_i64; 0]);
    top.append(&text("more")).unwrap();
    let last = top.head().unwrap().unwrap();
    let after = store.log(top.id(), Some(all[1])).unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].id, last);
}

#[test]
fn a_session_is_deleted_with_all_below_it_or_not_at_all() {
    let scratch = Scratch::new("child-deleted");
    let parent = parent(&scratch);
    let middle = child(&scratch, &parent, "middle");
    let lowest = child(&scratch, &middle, "lowest");
    let other = scratch.session().id();
    let ids = [lowest.id(), middle.id(), parent.id()];
    drop((parent, middle));

    let refused = scratch.store().remove(ids[2]);
    assert!(
        matches!(refused, Err(StoreError::InUse(id)) if id == ids[0]),
        "{refused:?}"
    );
    for id in ids {
        assert!(scratch.lock(id).exists(), "{id}");
        assert!(!scratch.exported(id).is_empty(), "{id}");
    }

    drop(lowest);
    // As if a deletion was interrupted.
    std::fs::remove_dir_all(scratch.path.join(format!("sessions/{}", ids[1]))).unwrap();
    assert_eq!(scratch.store().remove(ids[2]).unwrap(), ids);
    for id in ids {
        assert!(!scratch.path.join(format!("sessions/{id}")).exists());
        let gone = scratch.resume(id).map(drop);
        assert!(matches!(gone, Err(StoreError::NoSession(_))), "{gone:?}");
    }
    drop(scratch.resume(other).unwrap());
}

/// What happens to one of the sessions, given by its place among them.
#[derive(Debug, Clone)]
enum Step {
    /// It starts a child.
    Delegate(prop::sample::Index),
    /// It answers.
    Answer(prop::sample::Index, bool),
    /// It is told what it is owed.
    Tell(prop::sample::Index),
    /// It goes back to one of its entries.
    Branch(prop::sample::Index, prop::sample::Index),
}

fn step() -> impl Strategy<Value = Step> {
    let index = any::<prop::sample::Index>;
    prop_oneof![
        index().prop_map(Step::Delegate),
        (index(), any::<bool>()).prop_map(|(of, done)| Step::Answer(of, done)),
        index().prop_map(Step::Tell),
        (index(), index()).prop_map(|(of, to)| Step::Branch(of, to)),
    ]
}

/// A session, and the entry with the call that started it.
struct Known {
    id: i64,
    call: Option<i64>,
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    /// Each step opens its session again, as after a crash.
    #[test]
    fn each_branch_hears_once_of_each_end_of_its_children(
        steps in prop::collection::vec(step(), 1..16),
    ) {
        let scratch = Scratch::new("child-properties");
        let mut all = vec![Known { id: parent(&scratch).id(), call: None }];
        for step in steps {
            match step {
                Step::Delegate(of) => {
                    let mut session = scratch.resume(of.get(&all).id).unwrap();
                    answer(&mut session, "I delegate.", Stop::Tools);
                    let mut started = child(&scratch, &session, "task");
                    answer(&mut started, "ok", Stop::Done);
                    all.push(Known { id: started.id(), call: session.head().unwrap() });
                }
                Step::Answer(of, done) => {
                    let mut session = scratch.resume(of.get(&all).id).unwrap();
                    answer(&mut session, "ok", if done { Stop::Done } else { Stop::Tools });
                }
                Step::Tell(of) => {
                    let mut session = scratch.resume(of.get(&all).id).unwrap();
                    told(&scratch, &mut session);
                }
                Step::Branch(of, to) => {
                    let mut session = scratch.resume(of.get(&all).id).unwrap();
                    let entries = session.entries().unwrap();
                    session.branch(Some(to.get(&entries).id)).unwrap();
                }
            }
        }

        // The lowest first: a report is an entry too, which the parent then hears of.
        for known in all.iter().rev() {
            let mut session = scratch.resume(known.id).unwrap();
            told(&scratch, &mut session);
            prop_assert_eq!(told(&scratch, &mut session), []);
            let history = session.history(None).unwrap();
            for child in &all {
                let heard: Vec<i64> = history
                    .iter()
                    .filter_map(|record| match record.entry {
                        Entry::Report(ref report) if report.session == child.id => {
                            Some(report.entry)
                        }
                        Entry::User(_)
 | Entry::Assistant { .. }
 | Entry::Results(_)
 | Entry::Effort(_)
 | Entry::Compaction(_)
 | Entry::Report(_) => None,
                    })
                    .collect();
                prop_assert!(heard.is_sorted_by(|a, b| a < b), "one twice: {heard:?}");
                if child.call.is_some_and(|call| history.iter().any(|one| one.id == call)) {
                    let head = scratch.resume(child.id).unwrap().head().unwrap();
                    prop_assert!(heard.last().copied() >= head, "one lost: {heard:?}, {head:?}");
                } else {
                    prop_assert!(heard.is_empty(), "another branch: {heard:?}");
                }
            }
        }
    }
}
