// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What holds for every agent runs with each. What only the tree does runs with the barest.

use std::fs;

use fi_core::Outcome;
use fi_runtime::Queue;
use serde_json::json;

use world::{Kind, Say, World, send, start};

use super::{Subagents, UNFINISHED};

mod world;

#[tokio::test]
async fn a_message_reaches_a_child_that_works_and_its_report_wakes_the_parent() {
    for kind in Kind::ALL {
        let mut world = World::new("message", kind).await;
        let prompt = world.prompt("go");
        world.next(1).await.delegate(start("look"));
        let child = world.next(2).await;
        assert_eq!(child.lines(), ["user: look"], "{kind:?}");
        assert_eq!(world.stored(2), ["user: look"], "{kind:?}");

        let root = world.next(1).await;
        let work = world.work("");
        let started = format!("result: session 2 started in {}", work.display());
        assert_eq!(root.last(), started.trim_end_matches('/'), "{kind:?}");
        root.delegate(send(2, "closer"));
        let root = world.next(1).await;
        let sent = "result: sent to session 2, which still works";
        assert_eq!(root.last(), sent, "{kind:?}");
        root.say(Say::Done("I wait."));

        child.say(Say::Done("Far."));
        let child = world.next(2).await;
        let known = ["user: look", "assistant", "user: closer"];
        assert_eq!(child.lines(), known, "{kind:?}");
        child.say(Say::Done("Near."));

        let root = world.next(1).await;
        assert_eq!(root.last(), "report of 2: Done Near.", "{kind:?}");
        root.say(Say::Done("Good."));
        assert_eq!(world.ended(prompt).await, Outcome::Done, "{kind:?}");
        world.remove();
    }
}

#[tokio::test]
async fn a_child_that_ended_goes_on_with_all_it_knew() {
    for kind in Kind::ALL {
        for (said, report) in [
            (Say::Fails, "report of 2: Failed("),
            (Say::Done("Which one?"), "report of 2: Done Which one?"),
        ] {
            let mut world = World::new("goes-on", kind).await;
            let prompt = world.prompt("go");
            world.next(1).await.delegate(start("look"));
            world.next(1).await.say(Say::Done("I wait."));
            world.next(2).await.say(said);

            let root = world.next(1).await;
            let last = root.last();
            assert!(last.starts_with(report), "{kind:?}: {last}");
            let why = last.contains("the script says so");
            assert_eq!(why, last.contains("Failed"), "{kind:?}: {last}");
            root.delegate(send(2, "the first"));
            let root = world.next(1).await;
            assert_eq!(root.last(), "result: session 2 goes on", "{kind:?}");
            root.say(Say::Done("I wait."));

            let child = world.next(2).await;
            let lines = child.lines();
            assert_eq!(lines.first().unwrap(), "user: look", "{kind:?}");
            assert_eq!(lines.last().unwrap(), "user: the first", "{kind:?}");
            child.say(Say::Done("Found."));
            let root = world.next(1).await;
            assert_eq!(root.last(), "report of 2: Done Found.", "{kind:?}");
            root.say(Say::Done("Good."));
            assert_eq!(world.ended(prompt).await, Outcome::Done, "{kind:?}");
            world.remove();
        }
    }
}

#[tokio::test]
async fn a_stop_ends_a_child_and_those_below_it_and_no_other() {
    for kind in Kind::ALL {
        let mut world = World::new("stop", kind).await;
        let prompt = world.prompt("go");
        world.next(1).await.delegate(start("a"));
        world.next(2).await.delegate(start("below a"));
        let below = world.next(3).await;
        world.next(1).await.delegate(start("b"));
        let other = world.next(4).await;
        world.next(2).await.say(Say::Done("I wait."));
        world.stores(2, 4).await;

        world.stop(2).await;
        drop(below);
        assert!(world.is_free(2) && world.is_free(3), "{kind:?}");
        assert!(!world.is_free(4), "{kind:?}");
        let root = world.next(1).await;
        root.say(Say::Done("I wait."));
        let root = world.next(1).await;
        assert_eq!(root.last(), "report of 2: Stopped I wait.", "{kind:?}");
        root.say(Say::Done("I wait."));
        other.say(Say::Done("Done."));
        world.next(1).await.say(Say::Done("Good."));
        assert_eq!(world.ended(prompt).await, Outcome::Done, "{kind:?}");
        world.remove();
    }
}

#[tokio::test]
async fn a_child_that_waits_for_its_own_ends_after_their_reports() {
    for kind in Kind::ALL {
        let mut world = World::new("waits", kind).await;
        let prompt = world.prompt("go");
        world.next(1).await.delegate(start("a"));
        world.next(1).await.say(Say::Done("I wait."));
        world.next(2).await.delegate(start("below a"));
        world.next(2).await.say(Say::Done("I wait too."));
        world.next(3).await.say(Say::Done("Lowest."));

        let child = world.next(2).await;
        assert_eq!(child.last(), "report of 3: Done Lowest.", "{kind:?}");
        world.owed(0).await;
        child.say(Say::Done("Middle."));
        let root = world.next(1).await;
        assert_eq!(root.last(), "report of 2: Done Middle.", "{kind:?}");
        root.say(Say::Done("Good."));
        assert_eq!(world.ended(prompt).await, Outcome::Done, "{kind:?}");
        world.remove();
    }
}

#[tokio::test]
async fn one_more_child_than_the_cap_is_refused_at_any_level() {
    for chain in [false, true] {
        let name = if chain { "cap-chain" } else { "cap-flat" };
        let mut world = World::with_turns(name, Kind::Bare, 99).await;
        let prompt = world.prompt("go");
        let mut parent = 1;
        for count in 0..UNFINISHED {
            world.next(parent).await.delegate(start("work"));
            let child = i64::try_from(count).unwrap() + 2;
            if chain {
                world.next(parent).await.say(Say::Done("I wait."));
                parent = child;
            }
        }
        world.next(parent).await.delegate(start("one more"));
        let refused = world.next(parent).await.last();
        assert!(
            refused.starts_with("failed: 16 sessions already work"),
            "{refused}"
        );
        world.cancel();
        assert_eq!(world.ended(prompt).await, Outcome::Cancelled);
        world.stop(1).await;
        let last = i64::try_from(UNFINISHED).unwrap() + 1;
        assert!((2..=last).all(|child| world.is_free(child)));
    }
}

#[tokio::test]
async fn reports_that_wait_together_take_one_request() {
    let mut world = World::new("together", Kind::Bare).await;
    let prompt = world.prompt("go");
    world.next(1).await.delegate(start("a"));
    world.next(1).await.delegate(start("b"));
    let root = world.next(1).await;
    world.next(2).await.say(Say::Done("A."));
    world.next(3).await.say(Say::Done("B."));
    world.owed(2).await;
    root.say(Say::Done("I wait."));

    let root = world.next(1).await;
    let mut lines = root.lines().split_off(6);
    lines.sort();
    assert_eq!(lines, ["report of 2: Done A.", "report of 3: Done B."]);
    root.say(Say::Done("Good."));
    assert_eq!(world.ended(prompt).await, Outcome::Done);
    world.remove();
}

#[tokio::test]
async fn after_a_cancel_a_report_waits_for_the_next_message() {
    let mut world = World::new("cancel", Kind::Bare).await;
    let prompt = world.prompt("go");
    world.next(1).await.delegate(start("a"));
    world.next(1).await.say(Say::Done("I wait."));
    let child = world.next(2).await;
    world.stores(1, 4).await;
    world.cancel();
    assert_eq!(world.ended(prompt).await, Outcome::Cancelled);
    child.say(Say::Done("A."));
    world.owed(1).await;

    let prompt = world.prompt("more");
    let root = world.next(1).await;
    let lines = root.lines().split_off(4);
    assert_eq!(lines, ["report of 2: Done A.", "user: more"]);
    root.say(Say::Done("Good."));
    assert_eq!(world.ended(prompt).await, Outcome::Done);
    world.remove();
}

#[tokio::test]
async fn a_session_that_is_registered_again_waits_for_those_that_work() {
    let mut world = World::new("again", Kind::Bare).await;
    let prompt = world.prompt("go");
    world.next(1).await.delegate(start("a"));
    world.next(1).await.say(Say::Done("I wait."));
    let child = world.next(2).await;
    world.stores(1, 4).await;
    world.cancel();
    assert_eq!(world.ended(prompt).await, Outcome::Cancelled);

    world.register(Queue::default()).await;
    let prompt = world.prompt("more");
    world.next(1).await.say(Say::Done("I wait."));
    world.stores(1, 6).await;
    child.say(Say::Done("A."));
    let root = world.next(1).await;
    assert_eq!(root.last(), "report of 2: Done A.");
    root.say(Say::Done("Good."));
    assert_eq!(world.ended(prompt).await, Outcome::Done);
    world.remove();
}

#[tokio::test]
async fn a_root_that_does_not_wait_goes_on_with_each_report_in_the_turns_that_are_left() {
    let mut world = World::with_turns("returns", Kind::Bare, 3).await;
    world.register(Queue::returning()).await;
    let prompt = world.prompt("go");
    world.next(1).await.delegate(start("a"));
    world.next(1).await.say(Say::Done("I am free."));
    assert_eq!(world.ended(prompt).await, Outcome::Done);
    let child = world.next(2).await;
    child.delegate(start("b"));
    let child = world.next(2).await;
    let lowest = world.next(3).await;
    // Those at every level count.
    world.unfinished(2).await;

    child.say(Say::Done("I wait."));
    lowest.say(Say::Done("B."));
    world.next(2).await.say(Say::Done("A."));
    world.unfinished(0).await;
    let prompt = world.woken().await;
    let root = world.next(1).await;
    assert_eq!(root.last(), "report of 2: Done A.");
    // Two of the three were used before it.
    root.delegate(send(2, "again"));
    assert_eq!(world.ended(prompt).await, Outcome::MaxTurns);
    let child = world.next(2).await;
    world.unfinished(1).await;
    world.close().await;
    world.unfinished(0).await;
    drop(child);
    assert!(world.is_free(2));
    world.remove();
}

#[tokio::test]
async fn a_root_that_went_back_before_a_call_hears_nothing_of_its_child() {
    let mut world = World::new("apart", Kind::Bare).await;
    world.register(Queue::returning()).await;
    let prompt = world.prompt("go");
    world.next(1).await.delegate(start("a"));
    world.next(1).await.say(Say::Done("I am free."));
    assert_eq!(world.ended(prompt).await, Outcome::Done);
    let child = world.next(2).await;
    world.go_back(1);
    world.register(Queue::returning()).await;
    child.say(Say::Done("A."));
    world.unfinished(0).await;

    let prompt = world.prompt("more");
    let root = world.next(1).await;
    assert_eq!(root.lines(), ["user: go", "user: more"]);
    root.say(Say::Done("Good."));
    assert_eq!(world.ended(prompt).await, Outcome::Done);
    world.remove();
}

#[test]
fn the_extension_has_a_name_and_one_tool() {
    let extension = Subagents::new().0.extension().unwrap();
    assert_eq!(extension.name, "subagents");
    assert_eq!(extension.tools.len(), 1);
}

#[tokio::test]
async fn reports_do_not_give_a_session_more_turns() {
    let mut world = World::with_turns("turns", Kind::Bare, 3).await;
    let prompt = world.prompt("go");
    world.next(1).await.delegate(start("a"));
    world.next(1).await.say(Say::Done("I wait."));
    world.next(2).await.say(Say::Done("A."));
    world.next(1).await.delegate(send(2, "again"));
    assert_eq!(world.ended(prompt).await, Outcome::MaxTurns);
    world.next(2).await.say(Say::Done("A."));
    world.stop(1).await;
    world.remove();
}

#[tokio::test]
async fn a_child_that_crashes_is_reported_and_so_is_the_end_of_those_below() {
    let mut world = World::new("crash", Kind::Bare).await;
    let prompt = world.prompt("go");
    world.next(1).await.delegate(start("a"));
    world.next(1).await.say(Say::Done("I wait."));
    world.next(2).await.delegate(start("below a"));
    let below = world.next(3).await;
    world.next(2).await.say(Say::Panics);

    let root = world.next(1).await;
    assert_eq!(root.last(), r#"report of 2: Failed("it crashed") "#);
    assert!(world.is_free(3), "nobody would read what it finds");
    drop(below);
    root.say(Say::Done("Too bad."));
    assert_eq!(world.ended(prompt).await, Outcome::Done);
    world.remove();
}

#[tokio::test]
async fn a_message_that_came_too_late_starts_the_child_again() {
    let mut world = World::new("late", Kind::Bare).await;
    let prompt = world.prompt("go");
    world.next(1).await.delegate(start("a"));
    let child = world.next(2).await;
    world.next(1).await.delegate(send(2, "more"));
    world.next(1).await.say(Say::Done("I wait."));
    child.say(Say::Fails);

    let child = world.next(2).await;
    assert_eq!(child.lines(), ["user: a", "user: more"]);
    child.say(Say::Done("Done."));
    let root = world.next(1).await;
    assert_eq!(root.last(), "report of 2: Done Done.");
    root.say(Say::Done("Good."));
    assert_eq!(world.ended(prompt).await, Outcome::Done);
    world.remove();
}

#[tokio::test]
async fn a_call_that_cannot_be_followed_leaves_no_session() {
    let mut world = World::new("refused", Kind::Bare).await;
    let prompt = world.prompt("go");
    world.next(1).await.delegate(start("a"));
    world.next(2).await.delegate(start("below a"));
    let below = world.next(3).await;
    let mut root = world.next(1).await;
    fs::write(world.work("file"), "").unwrap();
    for (input, why) in [
        (send(3, "more"), "session 3 is none that this one started"),
        (send(9, "more"), "session 9 is none that this one started"),
        (send(1, "more"), "session 1 is none that this one started"),
        (json!({ "task": "a", "cwd": "none" }), "/work/none: "),
        (
            json!({ "task": "a", "cwd": "file" }),
            "/work/file is not a directory",
        ),
        (
            json!({ "task": "a", "model": "none" }),
            "it crashed as it was opened",
        ),
    ] {
        root.delegate(input);
        root = world.next(1).await;
        let last = root.last();
        assert!(last.starts_with("failed: ") && last.contains(why), "{last}");
    }
    world.cancel();
    assert_eq!(world.ended(prompt).await, Outcome::Cancelled);
    world.stop(1).await;
    drop((root, below));
    assert!(world.is_free(3));
    assert!(!world.is_free(4), "there is none");
}

#[tokio::test]
async fn a_child_that_is_being_stopped_starts_no_other() {
    let mut world = World::new("stopping", Kind::Bare).await;
    let prompt = world.prompt("go");
    world.next(1).await.delegate(start("a"));
    let child = world.next(2).await;
    let refused = world.delegates_as_it_stops(2, start("below a")).await;
    assert_eq!(refused, Err("this session is being stopped".to_owned()));
    drop(child);
    assert!(!world.is_free(3), "there is none");
    world.cancel();
    assert_eq!(world.ended(prompt).await, Outcome::Cancelled);
}

#[tokio::test]
async fn children_work_at_the_same_time_each_in_its_directory() {
    let mut world = World::new("directories", Kind::Local).await;
    let prompt = world.prompt("go");
    for name in ["one", "two"] {
        let input = json!({ "task": "look", "cwd": name });
        world.next(1).await.delegate(input);
    }
    world.next(1).await.say(Say::Done("I wait."));
    // Both have asked before one is answered.
    let (one, two) = (world.next(2).await, world.next(3).await);
    for (child, id, name) in [(two, 3, "two"), (one, 2, "one")] {
        child.say(Say::Call("nu", json!({ "command": "$env.PWD" })));
        let child = world.next(id).await;
        let there = format!("result: {}", world.work(name).display());
        assert_eq!(child.last(), there);
        child.say(Say::Done("Seen."));
        world.next(1).await.say(Say::Done("I wait."));
    }
    assert_eq!(world.ended(prompt).await, Outcome::Done);
    world.remove();
}

#[tokio::test]
async fn a_message_reaches_a_local_child_between_two_calls() {
    let mut world = World::new("between", Kind::Local).await;
    let prompt = world.prompt("go");
    world.next(1).await.delegate(start("look"));
    let child = world.next(2).await;
    world.next(1).await.delegate(send(2, "closer"));
    world.next(1).await.say(Say::Done("I wait."));
    child.say(Say::Call("nu", json!({ "command": "'far'" })));
    let child = world.next(2).await;
    let known = ["user: look", "assistant", "result: far", "user: closer"];
    assert_eq!(child.lines(), known);
    child.say(Say::Done("Near."));
    world.next(1).await.say(Say::Done("Good."));
    assert_eq!(world.ended(prompt).await, Outcome::Done);
    world.remove();
}
