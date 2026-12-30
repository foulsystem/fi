// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Which project a session is of, what its entries say was checked out, and its tags.

use std::{
    path::Path,
    time::{Duration, UNIX_EPOCH},
};

use diesel::connection::SimpleConnection as _;
use fi_core::Journal as _;

use super::{Places, Scratch, Session, append, derived::texts, text};
use crate::{Commit, Project, StoreError, TagKind};

/// A session started in `cwd`, in the repository of `directory` whose remote is `remote`.
fn start(scratch: &Scratch, cwd: &str, directory: Option<&str>, remote: Option<&str>) -> Session {
    let places = Places {
        directory: directory.map(str::to_owned),
        remote: remote.map(str::to_owned),
    };
    scratch
        .store()
        .create(Path::new(cwd), "system", &[], &places)
        .unwrap()
}

/// The number and name of the project of each session.
fn sessions(scratch: &Scratch) -> Vec<String> {
    texts(
        scratch,
        "select p.id || ' ' || p.name as value
         from session s join project p on p.id = s.project order by s.id",
    )
}

/// Each place, with the number of its project.
fn places(scratch: &Scratch) -> Vec<String> {
    texts(
        scratch,
        "select kind || ' ' || value || ' ' || project as value
         from project_location order by kind, value",
    )
}

#[test]
fn a_session_is_in_the_project_of_its_remote_else_of_its_path_else_in_a_new_one() {
    let scratch = Scratch::new("places");
    let remote = Some("host/owner/app");
    // Neither is known: a new project, named after the directory.
    start(&scratch, "/work/app", None, None);
    // The path is known and the remote new: the remote becomes a place of its project.
    start(&scratch, "/work/app", None, remote);
    // The remote is known: the new path becomes a place of its project.
    start(&scratch, "/elsewhere/clone", None, remote);
    // Neither is known: the name is the last two parts of the remote.
    start(&scratch, "/work/lib", None, Some("host/group/subgroup/lib"));
    // The repository says the path, not the working directory.
    start(&scratch, "/work/app/src/deep", Some("/work/app"), None);
    // A remote of one part.
    start(&scratch, "/work/bare", None, Some("host/bare"));

    assert_eq!(
        sessions(&scratch),
        [
            "1 app",
            "1 app",
            "1 app",
            "2 subgroup/lib",
            "1 app",
            "3 host/bare"
        ]
    );
    assert_eq!(
        places(&scratch),
        [
            "path /elsewhere/clone 1",
            "path /work/app 1",
            "path /work/bare 3",
            "path /work/lib 2",
            "remote host/bare 3",
            "remote host/group/subgroup/lib 2",
            "remote host/owner/app 1",
        ]
    );
    // Sessions keep the directory they were started in, which `latest` asks for.
    let store = scratch.store();
    assert_eq!(
        store.latest(Path::new("/work/app/src/deep")).unwrap(),
        Some(5)
    );
}

#[test]
fn a_known_remote_takes_a_path_from_its_project() {
    let scratch = Scratch::new("moved");
    start(&scratch, "/work/a", None, Some("host/o/a"));
    start(&scratch, "/work/b", None, None);
    scratch
        .database()
        .batch_execute("update project_location set first_seen = 1, last_seen = 1")
        .unwrap();
    // Another repository is now where `b` was.
    start(&scratch, "/work/b", None, Some("host/o/a"));

    assert_eq!(sessions(&scratch), ["1 o/a", "2 b", "1 o/a"]);
    assert_eq!(
        places(&scratch),
        ["path /work/a 1", "path /work/b 1", "remote host/o/a 1"]
    );
    // A place is first seen once, and last seen at each session.
    let seen = texts(
        &scratch,
        "select value || ' ' || (first_seen = 1) || ' ' || (last_seen = 1) as value
         from project_location order by value",
    );
    assert_eq!(seen, ["/work/a 1 1", "/work/b 1 0", "host/o/a 1 0"]);
}

/// The hash, subject, branch and dirtiness of each entry.
fn checked_out(scratch: &Scratch) -> Vec<String> {
    texts(
        scratch,
        "select coalesce(c.id || ' ' || c.project || ' ' || c.hash || ' ' || c.subject, '-')
           || ' ' || coalesce(e.git_branch, '-') || ' ' || coalesce(e.git_dirty, '-') as value
         from entry e left join git_commit c on c.id = e.git_commit order by e.id",
    )
}

fn commit(hash: &str, branch: Option<&str>, dirty: bool) -> Commit {
    Commit {
        hash: hash.to_owned(),
        subject: format!("subject of {hash}"),
        branch: branch.map(str::to_owned),
        dirty,
    }
}

#[test]
fn an_entry_says_what_was_checked_out_when_it_was_stored() {
    let scratch = Scratch::new("commits");
    let mut session = start(&scratch, "/work/a", None, None);
    let checkout = session.checkout();
    append(&mut session, &["before anything is known"]);
    checkout.set(Some(commit("aaaa", Some("main"), false)));
    append(&mut session, &["clean"]);
    // Detached, with changes.
    checkout.set(Some(commit("bbbb", None, true)));
    append(&mut session, &["detached"]);
    // The same commit again.
    checkout.set(Some(commit("aaaa", Some("other"), true)));
    append(&mut session, &["again"]);
    checkout.set(None);
    append(&mut session, &["not known"]);
    // The same hash in another project is another commit.
    let mut other = start(&scratch, "/work/b", None, None);
    other
        .checkout()
        .set(Some(commit("aaaa", Some("main"), false)));
    other.append(&text("there")).unwrap();

    assert_eq!(
        checked_out(&scratch),
        [
            "- - -",
            "1 1 aaaa subject of aaaa main 0",
            "2 1 bbbb subject of bbbb - 1",
            "1 1 aaaa subject of aaaa other 1",
            "- - -",
            "3 2 aaaa subject of aaaa main 0",
        ]
    );
}

#[test]
fn a_project_is_tagged_with_each_language_once() {
    let scratch = Scratch::new("languages");
    let mut session = start(&scratch, "/work/a", None, None);
    assert!(!session.has_language().unwrap());
    session.add_languages(&[]).unwrap();
    assert!(!session.has_language().unwrap());
    session.add_languages(&["rust", "nushell"]).unwrap();
    session.add_languages(&["rust"]).unwrap();
    assert!(session.has_language().unwrap());
    assert!(
        !start(&scratch, "/work/b", None, None)
            .has_language()
            .unwrap()
    );
    // A tag of another kind is no language.
    scratch
        .database()
        .batch_execute("insert into project_tag values (2, 'domain', 'security')")
        .unwrap();
    assert!(
        !start(&scratch, "/work/b", None, None)
            .has_language()
            .unwrap()
    );

    let tags = texts(
        &scratch,
        "select project || ' ' || kind || ' ' || value as value from project_tag
         order by project, kind, value",
    );
    assert_eq!(
        tags,
        ["1 language nushell", "1 language rust", "2 domain security"]
    );
}

/// The number of each project, of its sessions and of its tags, and the places.
fn listed(scratch: &Scratch) -> Vec<Project> {
    scratch.store().projects().unwrap()
}

#[test]
fn a_project_is_listed_with_its_places_tags_sessions_and_last_use() {
    let scratch = Scratch::new("listed");
    assert_eq!(listed(&scratch), []);
    start(&scratch, "/work/a", None, Some("host/o/a"));
    start(&scratch, "/work/a2", None, Some("host/o/a"));
    start(&scratch, "/work/b", None, None);
    let store = scratch.store();
    store.tag(1, TagKind::Technology, "tokio").unwrap();
    store.tag(1, TagKind::Language, "rust").unwrap();
    store.tag(1, TagKind::Domain, "security").unwrap();
    store.tag(1, TagKind::Domain, "agents").unwrap();
    let at = |sql: &str| {
        scratch.database().batch_execute(sql).unwrap();
        listed(&scratch).remove(0).last_used
    };
    // Each of the three may be the latest. The middle of June of a year is in it in every zone.
    at("update project set created_at = 992606400000;
        update project_location set last_seen = 0;
        update session set last_active_at = 0");
    let made = at("select 1");
    let seen = at("update project_location set last_seen = 1055678400000 where value = '/work/a'");
    let active = at("update session set last_active_at = 1118750400000 where id = 2");
    for (time, year) in [
        (&made, "2001-06-1"),
        (&seen, "2003-06-1"),
        (&active, "2005-06-1"),
    ] {
        assert!(time.starts_with(year) && time.len() == 16, "{time}");
    }

    let projects = listed(&scratch);
    let [ref first, ref second] = *projects.as_slice() else {
        panic!("not two projects");
    };
    assert_eq!(
        *first,
        Project {
            id: 1,
            name: "o/a".to_owned(),
            paths: vec!["/work/a".to_owned(), "/work/a2".to_owned()],
            remotes: vec!["host/o/a".to_owned()],
            tags: vec![
                (TagKind::Domain, "agents".to_owned()),
                (TagKind::Domain, "security".to_owned()),
                (TagKind::Language, "rust".to_owned()),
                (TagKind::Technology, "tokio".to_owned()),
            ],
            sessions: 2,
            last_used: active,
        }
    );
    assert_eq!((second.id, second.sessions, second.tags.len()), (2, 1, 0));
}

#[test]
fn a_tag_is_added_once_and_removed() {
    let scratch = Scratch::new("tags");
    start(&scratch, "/work/a", None, None);
    let store = scratch.store();
    let tags = || listed(&scratch).remove(0).tags;
    for _ in 0_u8..2 {
        store.tag(1, TagKind::Domain, "security").unwrap();
    }
    store.tag(1, TagKind::Technology, "security").unwrap();
    store.untag(1, TagKind::Technology, "security").unwrap();
    // What it does not have is not removed, and nothing is said.
    store.untag(1, TagKind::Language, "security").unwrap();
    assert_eq!(tags(), [(TagKind::Domain, "security".to_owned())]);
    for refused in [
        store.tag(7, TagKind::Domain, "security"),
        store.untag(7, TagKind::Domain, "security"),
    ] {
        assert!(
            matches!(refused, Err(StoreError::NoProject(7))),
            "{refused:?}"
        );
    }
}

#[test]
fn a_merged_project_gives_all_it_has_to_the_other() {
    let scratch = Scratch::new("merged");
    let store = scratch.store();
    let mut kept = start(&scratch, "/work/a", None, Some("host/o/a"));
    let mut gone = start(&scratch, "/work/b", None, None);
    let mut apart = start(&scratch, "/work/c", None, None);
    let stored = |session: &mut Session, hash: &str| {
        session.checkout().set(Some(commit(hash, None, false)));
        append(session, &[hash]);
    };
    stored(&mut kept, "aaaa");
    stored(&mut gone, "aaaa");
    stored(&mut gone, "bbbb");
    stored(&mut apart, "aaaa");
    store.tag(1, TagKind::Domain, "security").unwrap();
    store.tag(2, TagKind::Domain, "security").unwrap();
    store.tag(2, TagKind::Language, "rust").unwrap();

    let before = (listed(&scratch), checked_out(&scratch));
    for (from, into, wanted) in [(2, 7, Some(7)), (7, 1, Some(7)), (1, 1, None)] {
        let refused = store.merge_projects(from, into);
        match (refused, wanted) {
            (Err(StoreError::NoProject(found)), Some(wanted)) => assert_eq!(found, wanted),
            (Err(StoreError::MergeSelf(1)), None) => {}
            (refused, _) => panic!("{from} into {into}: {refused:?}"),
        }
    }
    assert_eq!((listed(&scratch), checked_out(&scratch)), before);

    store.merge_projects(2, 1).unwrap();

    assert_eq!(sessions(&scratch), ["1 o/a", "1 o/a", "3 c"]);
    assert_eq!(
        places(&scratch),
        [
            "path /work/a 1",
            "path /work/b 1",
            "path /work/c 3",
            "remote host/o/a 1",
        ]
    );
    let merged = listed(&scratch);
    assert_eq!(
        merged.iter().map(|project| project.id).collect::<Vec<_>>(),
        [1, 3]
    );
    assert_eq!(
        merged[0].tags,
        [
            (TagKind::Domain, "security".to_owned()),
            (TagKind::Language, "rust".to_owned()),
        ]
    );
    // The entry of a commit that both had names the one that stays.
    assert_eq!(
        checked_out(&scratch),
        [
            "1 1 aaaa subject of aaaa - 0",
            "1 1 aaaa subject of aaaa - 0",
            "3 1 bbbb subject of bbbb - 0",
            "4 3 aaaa subject of aaaa - 0",
        ]
    );
    let commits = texts(
        &scratch,
        "select id || ' ' || project as value from git_commit order by id",
    );
    assert_eq!(commits, ["1 1", "3 1", "4 3"]);
    // A session that was running goes on in the project it is now in.
    append(&mut gone, &["after"]);
    assert_eq!(checked_out(&scratch)[4], "3 1 bbbb subject of bbbb - 0");
}

#[test]
fn the_sessions_listed_are_those_with_a_title_the_one_used_last_first() {
    let scratch = Scratch::new("listed");
    for (cwd, said) in [("/work/app", "one"), ("/work/lib", "two")] {
        let mut session = start(&scratch, cwd, None, None);
        session.append(&text(said)).unwrap();
    }
    // It has nothing to say.
    start(&scratch, "/work/app", None, None);
    scratch
        .database()
        .batch_execute("update session set last_active_at = id * 1000")
        .unwrap();
    let listed = scratch.store().sessions().unwrap();
    let said: Vec<_> = listed
        .iter()
        .map(|s| {
            (
                s.id,
                s.title.as_str(),
                s.project,
                s.project_name.as_str(),
                s.cwd.as_path(),
                s.last_active_at,
            )
        })
        .collect();
    let at = |seconds| UNIX_EPOCH + Duration::from_secs(seconds);
    assert_eq!(
        said,
        [
            (2, "two", 2, "lib", Path::new("/work/lib"), at(2)),
            (1, "one", 1, "app", Path::new("/work/app"), at(1)),
        ]
    );
    assert_eq!(scratch.resume(2).unwrap().project().unwrap(), 2);
}
