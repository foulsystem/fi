// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The sessions of another agent, as they are stored and continued.

use std::{
    fs, thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use diesel::connection::SimpleConnection as _;
use fi_core::{
    Effort, Entry, ErrorName, Failure, Foreign, Money, Origin, Part, ProviderId, Reported, Stop,
    Tokens, ToolSpec, Usage,
};

use super::{Places, Scratch, append, derived::texts, raw, text};
use crate::{Emit, Ending, Imported, Source, StoreError, machine::Machine};

/// The time `second` seconds after the start of the sessions.
fn time(second: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_767_355_200 + second)
}

/// The rows of a session, and what they say of it.
#[derive(Clone)]
struct Rows {
    rows: Vec<Foreign>,
    ending: Ending,
}

impl Rows {
    /// Each entry follows the one before, a second after it.
    fn chain(entries: Vec<Entry>) -> Self {
        let count: usize = entries.len();
        let rows: Vec<Foreign> = entries
            .into_iter()
            .enumerate()
            .map(|(number, entry)| Foreign::Entry {
                parent: number.checked_sub(1),
                at: time(u64::try_from(number).unwrap() + 1),
                entry,
            })
            .collect();
        let ending = Ending {
            head: count.checked_sub(1),
            latest: (count > 0).then(|| time(u64::try_from(count).unwrap())),
        };
        Self { rows, ending }
    }

    fn texts(texts: &[&str]) -> Self {
        Self::chain(texts.iter().map(|words| text(words)).collect())
    }

    fn read(&self, emit: Emit<'_>) -> Result<Ending, StoreError> {
        for row in &self.rows {
            emit(row.clone())?;
        }
        Ok(self.ending)
    }
}

/// Imports the session `id` of `pi`, started in `/work/app`.
fn import(scratch: &Scratch, id: &str, rows: &Rows) -> Result<Imported, StoreError> {
    let places = Places::default();
    let source = Source {
        origin: "pi",
        id,
        cwd: "/work/app",
        created_at: time(0),
        places: &places,
    };
    scratch.store().import(&source, |emit| rows.read(emit))
}

fn answer(words: &str, output: u64) -> Entry {
    Entry::Assistant {
        origin: Origin {
            provider: ProviderId::new("pi"),
            model: "m".to_owned(),
        },
        parts: vec![Part::Text(words.to_owned())],
        native: raw("{}"),
        usage: Usage {
            output,
            ..Usage::default()
        },
    }
}

/// The number, parent and kind of each entry, in order.
fn entries(scratch: &Scratch) -> Vec<String> {
    texts(
        scratch,
        "select concat_ws(' ', id, coalesce(parent, '-'), created_at / 1000 - 1767355200, kind) \
         as value from entry order by id",
    )
}

fn sessions(scratch: &Scratch) -> Vec<String> {
    texts(
        scratch,
        "select concat_ws(' ', id, coalesce(parent, '-'), imported_id, coalesce(head, '-'), \
         created_at / 1000 - 1767355200, last_active_at / 1000 - 1767355200, \
         coalesce(title, '-')) as value from session order by id",
    )
}

/// The directories of sessions.
fn directories(scratch: &Scratch) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(scratch.path.join("sessions"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort_unstable();
    names
}

#[test]
fn a_session_of_another_agent_is_stored_once() {
    let scratch = Scratch::new("import");
    let mut rows = Rows::chain(vec![text("Look at it"), answer("Done", 7)]);
    rows.rows.push(Foreign::Entry {
        parent: Some(0),
        at: time(3),
        entry: text("Instead"),
    });
    rows.ending = Ending {
        head: Some(2),
        latest: Some(time(3)),
    };
    assert_eq!(import(&scratch, "a", &rows).unwrap(), Imported::Added(1));
    assert_eq!(
        entries(&scratch),
        ["1 - 1 user", "2 1 2 assistant", "3 1 3 user"]
    );
    assert_eq!(sessions(&scratch), ["1 - a 3 0 3 Look at it"]);
    assert_eq!(
        texts(
            &scratch,
            "select concat_ws('|', origin, cwd, system, tools, coalesce(fi_version, '-'), uuid <> '') \
             as value from session",
        ),
        ["pi|/work/app||[]|-|1"]
    );
    assert_eq!(
        texts(
            &scratch,
            "select concat_ws(' ', p.name, l.value) as value from session s \
             join project p on p.id = s.project join project_location l on l.project = p.id",
        ),
        ["app /work/app"]
    );
    assert_eq!(
        texts(
            &scratch,
            "select concat(message_tokens) as value from entry where kind = 'assistant'",
        ),
        ["7"]
    );
    assert_eq!(
        import(&scratch, "a", &rows).unwrap(),
        Imported::Unchanged(1)
    );
    assert_eq!(entries(&scratch).len(), 3);
    assert_eq!(directories(&scratch), ["1"]);
}

#[test]
fn a_request_is_stored_as_the_other_agent_tells_it() {
    let scratch = Scratch::new("import-requests");
    let told = Reported {
        purpose: "turn".to_owned(),
        provider: "p".to_owned(),
        model: "m".to_owned(),
        answered_by: Some("m-1".to_owned()),
        effort: Some(Effort::Xhigh),
        started_at: time(2),
        duration: Some(Duration::from_millis(20)),
        ended: Some(Ok(Stop::Tools)),
        request_id: Some("r".to_owned()),
        tokens: Some(Tokens {
            input: 1,
            output: 2,
            thinking: Some(3),
            cache_read: 4,
            cache_write_5m: 5,
            cache_write_1h: 6,
        }),
        cost: Some(Money(9)),
    };
    let untold = Reported {
        purpose: "compaction".to_owned(),
        answered_by: None,
        effort: None,
        duration: None,
        ended: Some(Err(Failure::Named(ErrorName::parse("error").unwrap()))),
        request_id: None,
        tokens: None,
        cost: None,
        ..told.clone()
    };
    let mut rows = Rows::texts(&["a"]);
    rows.rows.push(Foreign::Request {
        entry: Some(0),
        request: told,
    });
    rows.rows.push(Foreign::Request {
        entry: None,
        request: untold,
    });
    import(&scratch, "a", &rows).unwrap();
    assert_eq!(
        texts(
            &scratch,
            "select json_array(session, entry, purpose, provider, subscription, model, \
             answered_by, effort, duration_ms, stop, error, request_id, reported_cost, input, \
             output, thinking, cache_read, cache_write_5m, cache_write_1h) as value \
             from request order by id",
        ),
        [
            r#"[1,1,"turn","p",0,"m","m-1","xhigh",20,"tools",null,"r",9,1,2,3,4,5,6]"#,
            r#"[1,null,"compaction","p",0,"m",null,null,null,null,"error",null,null,null,null,null,null,null,null]"#,
        ]
    );
    // A request that is newer than every entry is something new too.
    let mut later = rows.clone();
    later.ending.latest = Some(time(2));
    assert_eq!(
        import(&scratch, "a", &later).unwrap(),
        Imported::Unchanged(1)
    );
}

#[test]
fn a_session_that_grew_is_stored_again() {
    let scratch = Scratch::new("import-grown");
    import(&scratch, "a", &Rows::texts(&["old title", "old words"])).unwrap();
    import(&scratch, "b", &Rows::texts(&["other"])).unwrap();
    let grown = Rows::texts(&["new title", "new words", "more"]);
    assert_eq!(
        import(&scratch, "a", &grown).unwrap(),
        Imported::Replaced(1)
    );
    assert_eq!(
        sessions(&scratch),
        ["1 - a 6 0 3 new title", "2 - b 3 0 1 other"]
    );
    // Nothing of the first time stays, in the search either.
    assert_eq!(
        entries(&scratch),
        ["3 - 1 user", "4 - 1 user", "5 4 2 user", "6 5 3 user"]
    );
    assert_eq!(
        texts(
            &scratch,
            "select concat(rowid) as value from search where search match 'old' order by rowid",
        ),
        [""; 0]
    );
}

#[test]
fn a_session_that_fi_continued_stays() {
    let scratch = Scratch::new("import-continued");
    let rows = Rows::texts(&["one"]);
    import(&scratch, "a", &rows).unwrap();
    let mut session = scratch.store().resume(1).unwrap();
    assert!(session.is_foreign());
    let tools = [ToolSpec {
        name: "nu".to_owned(),
        description: "d".to_owned(),
        input: raw("{}"),
        deferred: false,
    }];
    session.adopt("system", &tools).unwrap();
    assert!(!session.is_foreign());
    assert_eq!(session.preamble().system, "system");
    assert_eq!(session.preamble().tools.len(), 1);
    append(&mut session, &["two"]);
    drop(session);
    let written = scratch.written(1);
    assert_eq!(written.system, "system");
    assert!(
        written.tools.contains(r#""name":"nu""#),
        "{}",
        written.tools
    );

    assert_eq!(
        import(&scratch, "a", &rows).unwrap(),
        Imported::Unchanged(1)
    );
    let grown = Rows::texts(&["one", "from the other agent"]);
    assert_eq!(import(&scratch, "a", &grown).unwrap(), Imported::Kept(1));
    assert_eq!(written.kinds.len(), 2);
    assert!(!scratch.store().resume(1).unwrap().is_foreign());
}

#[test]
fn a_session_is_of_the_machine_it_was_stored_on() {
    let scratch = Scratch::new("import-machine");
    // A container may have no id, and its sessions have no machine then.
    let this: Vec<String> = Machine::this().map(|this| this.uid).into_iter().collect();
    let seen = "select uid as value from machine where last_seen > 0";
    let unseen = || {
        let forget = "update machine set last_seen = 0";
        scratch.database().batch_execute(forget).unwrap();
    };
    import(&scratch, "a", &Rows::texts(&["one"])).unwrap();
    assert_eq!(texts(&scratch, seen), this);
    unseen();
    drop(scratch.session());
    assert_eq!(texts(&scratch, seen), this);
    unseen();
    drop(scratch.store().resume(2).unwrap());
    assert_eq!(texts(&scratch, seen), this);
    unseen();
    let mut foreign = scratch.store().resume(1).unwrap();
    foreign.adopt("system", &[]).unwrap();
    assert_eq!(texts(&scratch, seen), this);
    let machines = "select concat(m.uid) as value from session s \
                    left join machine m on m.id = s.machine order by s.id";
    let uid = this.first().cloned().unwrap_or_default();
    assert_eq!(texts(&scratch, machines), [uid.clone(), uid]);
}

#[test]
fn a_session_of_another_agent_is_not_active_for_being_resumed() {
    let scratch = Scratch::new("import-resume");
    import(&scratch, "a", &Rows::texts(&["one"])).unwrap();
    drop(scratch.store().resume(1).unwrap());
    assert_eq!(sessions(&scratch), ["1 - a 1 0 1 one"]);
    // `fi -c` leaves it out.
    assert_eq!(scratch.latest("/work/app"), None);
    // A session of fi is its own.
    assert!(!scratch.session().is_foreign());
}

#[test]
fn a_session_in_use_is_not_stored_again() {
    let scratch = Scratch::new("import-in-use");
    import(&scratch, "a", &Rows::texts(&["one"])).unwrap();
    let session = scratch.store().resume(1).unwrap();
    let grown = Rows::texts(&["one", "two"]);
    let refused = import(&scratch, "a", &grown);
    assert!(matches!(refused, Err(StoreError::InUse(1))), "{refused:?}");
    assert_eq!(entries(&scratch).len(), 1);
    drop(session);
    assert_eq!(
        import(&scratch, "a", &grown).unwrap(),
        Imported::Replaced(1)
    );
}

#[test]
fn nothing_is_stored_of_a_session_that_cannot_be_read() {
    let scratch = Scratch::new("import-broken");
    let places = Places::default();
    let source = Source {
        origin: "pi",
        id: "a",
        cwd: "/work/app",
        created_at: time(0),
        places: &places,
    };
    let rows = Rows::texts(&["one", "two"]);
    let broken = |emit: Emit<'_>, left: &mut usize| {
        rows.read(&mut |row| {
            *left = left.checked_sub(1).ok_or(StoreError::NoSession(0))?;
            emit(row)
        })
    };
    let mut left: usize = 1;
    let refused = scratch
        .store()
        .import(&source, |emit| broken(emit, &mut left));
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(sessions(&scratch), [""; 0]);
    assert_eq!(entries(&scratch), [""; 0]);
    assert_eq!(directories(&scratch), [""; 0]);

    import(&scratch, "a", &Rows::texts(&["one"])).unwrap();
    // The first reading is whole, the one that stores fails.
    let mut reading: usize = 0;
    let refused = scratch.store().import(&source, |emit| {
        reading += 1;
        if reading == 1 {
            return rows.read(emit);
        }
        rows.read(emit)?;
        Err(StoreError::NoSession(0))
    });
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(entries(&scratch), ["1 - 1 user"]);
    assert_eq!(sessions(&scratch), ["1 - a 1 0 1 one"]);
}

#[test]
fn a_session_without_rows_has_nothing_new() {
    let scratch = Scratch::new("import-empty");
    let empty = Rows::texts(&[]);
    assert_eq!(import(&scratch, "a", &empty).unwrap(), Imported::Added(1));
    assert_eq!(sessions(&scratch), ["1 - a - 0 0 -"]);
    assert_eq!(
        import(&scratch, "a", &empty).unwrap(),
        Imported::Unchanged(1)
    );
    assert_eq!(
        import(&scratch, "a", &Rows::texts(&["one"])).unwrap(),
        Imported::Replaced(1)
    );
}

#[test]
fn another_process_that_stores_the_session_first_wins() {
    let scratch = Scratch::new("import-taken");
    import(&scratch, "a", &Rows::texts(&["one"])).unwrap();
    let places = Places::default();
    let source = Source {
        origin: "pi",
        id: "a",
        cwd: "/work/app",
        created_at: time(0),
        places: &places,
    };
    let rows = Rows::texts(&["one", "two"]);
    let store = scratch.store();
    let added: Result<bool, StoreError> =
        store.database.add(2, &source, &mut |emit| rows.read(emit));
    assert!(!added.unwrap());

    // And fi may have continued it meanwhile.
    let mut session = scratch.store().resume(1).unwrap();
    session.adopt("system", &[]).unwrap();
    let replaced: Result<bool, StoreError> = store
        .database
        .replace(1, &source, &mut |emit| rows.read(emit));
    assert!(!replaced.unwrap());
    assert_eq!(entries(&scratch), ["1 - 1 user"]);
}

#[test]
fn imports_at_once_store_one_session() {
    let scratch = Scratch::new("import-at-once");
    // The database is made before them.
    drop(scratch.store());
    let rows = Rows::texts(&["one", "two", "three"]);
    let done: Vec<Imported> = thread::scope(|scope| {
        let imports: Vec<_> = (0_i32..4_i32)
            .map(|_| scope.spawn(|| import(&scratch, "a", &rows).unwrap()))
            .collect();
        imports
            .into_iter()
            .map(|import| import.join().unwrap())
            .collect()
    });
    let added = done
        .iter()
        .filter(|done| matches!(done, Imported::Added(_)))
        .count();
    assert_eq!(added, 1, "{done:?}");
    assert_eq!(entries(&scratch).len(), 3);
    assert_eq!(sessions(&scratch).len(), 1);
    assert_eq!(directories(&scratch).len(), 1);
}

#[test]
fn a_session_is_linked_to_the_one_it_started_from() {
    let scratch = Scratch::new("import-link");
    import(&scratch, "child", &Rows::texts(&["one"])).unwrap();
    let store = scratch.store();
    let parents = || {
        texts(
            &scratch,
            "select coalesce(parent, '-') as value from session order by id",
        )
    };
    // Neither a session that is not stored nor itself.
    store.link("pi", "child", "parent").unwrap();
    store.link("pi", "child", "child").unwrap();
    assert_eq!(parents(), ["-"]);

    import(&scratch, "parent", &Rows::texts(&["one"])).unwrap();
    import(&scratch, "other", &Rows::texts(&["one"])).unwrap();
    store.link("other agent", "child", "parent").unwrap();
    assert_eq!(parents(), ["-", "-", "-"]);
    store.link("pi", "child", "parent").unwrap();
    assert_eq!(parents(), ["2", "-", "-"]);
    // The first one stays.
    store.link("pi", "child", "other").unwrap();
    assert_eq!(parents(), ["2", "-", "-"]);
}

#[test]
fn a_project_was_seen_from_its_first_session_to_its_last() {
    let scratch = Scratch::new("import-seen");
    import(&scratch, "a", &Rows::texts(&["one"])).unwrap();
    let places = Places::default();
    for (id, second) in [("b", 100), ("c", 50)] {
        let source = Source {
            origin: "pi",
            id,
            cwd: "/work/app",
            created_at: time(second),
            places: &places,
        };
        scratch
            .store()
            .import(&source, |emit| Rows::texts(&[]).read(emit))
            .unwrap();
    }
    assert_eq!(
        texts(
            &scratch,
            "select concat_ws(' ', first_seen / 1000 - 1767355200, \
             last_seen / 1000 - 1767355200) as value from project_location",
        ),
        ["0 100"]
    );
    // The repository says where the session is, else its working directory.
    let places = Places {
        directory: Some("/work".to_owned()),
        remote: Some("host/owner/app".to_owned()),
    };
    let source = Source {
        origin: "pi",
        id: "d",
        cwd: "/work/lib/deep",
        created_at: time(0),
        places: &places,
    };
    scratch
        .store()
        .import(&source, |emit| Rows::texts(&[]).read(emit))
        .unwrap();
    assert_eq!(
        texts(
            &scratch,
            "select concat_ws(' ', kind, value) as value from project_location \
             order by kind, value",
        ),
        ["path /work", "path /work/app", "remote host/owner/app",]
    );
}
