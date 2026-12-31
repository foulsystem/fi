// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The commands of the user in the shell of the model, and the messages that tell of them.

use fi_store::Search;

use super::{
    shown::{answered, session, shown, texts},
    *,
};
use crate::{Message, UserCommand, When, compact};

const LIMITS: Limits = Limits {
    turns: 9,
    limit: u64::MAX,
    idle_limit: u64::MAX,
    cache_lifetime: Duration::ZERO,
};

/// What `command` of the user gives when nobody cancels.
async fn user(tools: &Toolbox, command: &str) -> UserCommand {
    let (_sender, cancel) = watch::channel(false);
    tools.user_command(command, &cancel).await.unwrap()
}

/// Sends `message`, which the model answers after `calls`, one a turn.
async fn send(
    session: &mut Session,
    tools: &Toolbox,
    queue: &Queue,
    message: Option<Message>,
    calls: Vec<Call>,
) {
    let mut turns: VecDeque<Turn> = calls
        .into_iter()
        .map(|call| turn(Stop::Tools, vec![Part::Call(call)]))
        .collect();
    let done = || turn(Stop::Done, vec![Part::Text("done".to_owned())]);
    // One for the message, and one for each that waits for the end.
    turns.extend(std::iter::repeat_with(done).take(1 + queue.waiting().len()));
    let provider = Script(Mutex::new(turns));
    let (events, _shown) = mpsc::unbounded_channel();
    let (_sender, cancel) = watch::channel(false);
    let extensions = Extensions::default();
    let tools = Extended {
        tools,
        extensions: &extensions,
    };
    let user = User {
        events: &events,
        cancel: &cancel,
        queue,
    };
    crate::prompt(&provider, &tools, session, message, LIMITS, user)
        .await
        .unwrap();
}

/// The content of each message of the user.
fn messages(session: &Session) -> Vec<Vec<Content>> {
    session
        .context()
        .unwrap()
        .into_iter()
        .filter_map(|entry| match entry {
            Entry::User(content) => Some(content),
            Entry::Assistant { .. }
            | Entry::Results(_)
            | Entry::Effort(_)
            | Entry::Compaction(_)
            | Entry::Report(_) => None,
        })
        .collect()
}

fn read() -> Call {
    call("r", "read", r#"{"path":"a.txt"}"#)
}

#[tokio::test]
async fn the_user_and_the_model_share_the_shell() {
    let scratch = Scratch::new("user-shared");
    let tools = scratch.tools();

    let set = user(&tools, "let mine = 41").await;
    assert_eq!(set.command, "let mine = 41");
    assert!(!set.failed);
    assert_eq!(nu(&tools, "$mine + 1").await, (false, "42\n".to_owned()));
    nu(&tools, "let theirs = 'kept'").await;
    assert_eq!(user(&tools, "$theirs").await.output, "kept\n");

    let failed = user(&tools, "^false").await;
    assert!(failed.failed);
    assert_eq!(failed.command, "^false");
}

#[tokio::test]
async fn a_command_of_the_user_waits_for_the_call_that_runs_and_its_cancel_leaves_that_call() {
    let scratch = Scratch::new("user-waits");
    let tools = scratch.tools();
    let (_sender, model) = watch::channel(false);
    let (stop, stopped) = watch::channel(false);
    let slow = call(
        "c",
        "nu",
        r#"{"command":"sleep 500ms; let late = 'set'; 'called'"}"#,
    );

    let (called, stopped, ()) = tokio::join!(
        answer(&tools, &slow, &model),
        tools.user_command("$late", &stopped),
        async {
            time::sleep(Duration::from_millis(100)).await;
            stop.send(true).unwrap();
        },
    );
    assert_eq!(called, (false, "called\n".to_owned()));
    assert_eq!(stopped, None);

    let slow = call("c", "nu", r#"{"command":"sleep 200ms; let later = 'set'"}"#);
    let (_, ran) = tokio::join!(answer(&tools, &slow, &model), user(&tools, "$later"));
    assert_eq!(ran.output, "set\n");
}

#[tokio::test]
async fn a_command_of_the_user_that_runs_can_be_stopped() {
    let scratch = Scratch::new("user-stop");
    let tools = scratch.tools();
    let (stop, stopped) = watch::channel(false);

    let (ran, ()) = tokio::join!(
        tools.user_command("print 'on'; sleep 1min", &stopped),
        async {
            time::sleep(Duration::from_millis(300)).await;
            stop.send(true).unwrap();
        }
    );
    let ran = ran.unwrap();
    assert!(ran.failed);
    let output = ran.output;
    assert!(output.starts_with("on\n"), "{output}");
    assert!(output.ends_with("\ncancelled by user"), "{output}");
}

#[tokio::test]
async fn a_command_of_the_user_goes_through_no_extension() {
    let scratch = Scratch::new("user-extension");
    let tools = scratch.extended(Extension {
        command: hook(|_| future::ready("^false".to_owned())),
        ..Extension::default()
    });

    assert!(nu(&tools, "^true").await.0);
    assert!(!user(&tools, "^true").await.failed);
}

#[tokio::test]
async fn a_message_is_one_entry_with_its_commands_then_its_notes() {
    let scratch = Scratch::new("user-entry");
    fs::write(scratch.0.join("cwd/a.txt"), "one\n").unwrap();
    let (mut session, tools) = session(&scratch, &Arc::default()).await;
    send(
        &mut session,
        &tools,
        &Queue::default(),
        Some("read it".to_owned().into()),
        vec![read()],
    )
    .await;
    fs::write(scratch.0.join("cwd/a.txt"), "two\n").unwrap();

    // What could be taken for a note, and for the text of a read.
    let gone = user(&tools, r#""a.txt deleted""#).await;
    let failed = user(
        &tools,
        r#"print "a.txt changed: lines 1-1 of 1" "three"; error make {msg: "no"}"#,
    )
    .await;
    assert!(failed.failed);
    let message = Message {
        text: "go".to_owned(),
        commands: vec![gone.clone(), failed.clone()],
    };
    send(
        &mut session,
        &tools,
        &Queue::default(),
        Some(message),
        Vec::new(),
    )
    .await;

    let sent = messages(&session).pop().unwrap();
    let told = [
        "go".to_owned(),
        format!("The user ran `\"a.txt deleted\"`:\n{}", gone.output),
        format!(
            "The user ran `{}`, which failed:\n{}",
            failed.command, failed.output
        ),
        "a.txt changed: lines 1-1 of 1".to_owned(),
        "two\n".to_owned(),
    ];
    assert_eq!(texts(&sent), told);
    let live = shown(&tools);
    tools.restore(&session.context().unwrap());
    assert_eq!(shown(&tools), live);
    assert!(nu(&tools, "1").await.1.starts_with("1\n"));
    assert_eq!(tools.notes(), []);

    // The title and the search take what the user wrote.
    let store = Store::open(&scratch.0.join("data")).unwrap();
    let found = |words: &str| {
        store
            .search(&Search {
                words,
                project: None,
                since: None,
                limit: 9,
            })
            .unwrap()
    };
    assert_eq!(found("go")[0].title.as_deref(), Some("read it"));
    assert_eq!(found("deleted"), []);
}

#[tokio::test]
async fn a_command_text_is_not_taken_for_a_note() {
    let scratch = Scratch::new("user-noted");
    let tools = scratch.tools();
    // A file with a name that the text of a command starts with.
    let name = "The user ran `x`:\n";
    let input = json!({ "path": name }).to_string();
    let mut entries: Vec<Entry> = answered(
        &call("r", "read", &input),
        &["lines 1-1 of 1", "one\n"],
        false,
    )
    .into();
    tools.restore(&entries);
    let read = shown(&tools);
    entries.push(Entry::User(vec![
        Content::Text("go".to_owned()),
        Content::Text(format!("{name} deleted")),
    ]));
    tools.restore(&entries);
    assert_eq!(shown(&tools), read);
}

#[tokio::test]
async fn a_file_that_a_command_of_the_user_changes_is_named_in_the_next_message() {
    let scratch = Scratch::new("user-changes");
    fs::write(scratch.0.join("cwd/a.txt"), "one\n").unwrap();
    let (mut session, tools) = session(&scratch, &Arc::default()).await;
    let queue = Queue::default();
    send(
        &mut session,
        &tools,
        &queue,
        Some("read it".to_owned().into()),
        vec![read()],
    )
    .await;

    let changed = user(&tools, "'two' | save -f a.txt").await;
    assert!(!changed.output.contains("changed"), "{}", changed.output);
    send(
        &mut session,
        &tools,
        &queue,
        Some("go".to_owned().into()),
        Vec::new(),
    )
    .await;
    let sent = messages(&session).pop().unwrap();
    assert_eq!(texts(&sent), ["go", "a.txt changed: lines 1-1 of 1", "two"]);
}

#[tokio::test]
async fn the_first_call_of_the_model_says_the_shell_is_new_after_one_of_the_user() {
    let scratch = Scratch::new("user-resumed");
    let cwd = scratch.0.join("cwd");
    let workspace = Workspace::new(&cwd, [("PATH".to_owned(), PATH.to_owned())]);
    let extensions = Arc::new(Extensions::default());
    let session = scratch.session();
    let tools = Toolbox::new(&session, Path::new("fi"), workspace, extensions, true, true).unwrap();

    assert_eq!(user(&tools, "1").await.output, "1\n");
    let (_, called) = nu(&tools, "1").await;
    assert!(called.starts_with("new shell in "), "{called}");
}

#[tokio::test]
async fn a_compaction_drops_what_commands_of_the_user_gave() {
    let scratch = Scratch::new("user-compaction");
    let (mut session, tools) = session(&scratch, &Arc::default()).await;
    let ran = user(&tools, "'a-secret-output'").await;
    let message = Message {
        text: "go".to_owned(),
        commands: vec![ran],
    };
    send(
        &mut session,
        &tools,
        &Queue::default(),
        Some(message),
        Vec::new(),
    )
    .await;

    let (events, _shown) = mpsc::unbounded_channel();
    assert!(compact(&mut session, &tools, LIMITS, &events).unwrap());
    let context = session.context().unwrap();
    let view = context
        .iter()
        .find_map(|entry| match *entry {
            Entry::Compaction(fi_core::Compaction::View(ref view)) => Some(view),
            Entry::Compaction(fi_core::Compaction::Native { .. })
            | Entry::User(_)
            | Entry::Assistant { .. }
            | Entry::Results(_)
            | Entry::Effort(_)
            | Entry::Report(_) => None,
        })
        .unwrap();
    assert!(view.contains("go"), "{view}");
    assert!(!view.contains("a-secret-output"), "{view}");
}

#[tokio::test]
async fn a_message_taken_back_keeps_its_commands_which_go_once() {
    let scratch = Scratch::new("user-taken");
    let (mut session, tools) = session(&scratch, &Arc::default()).await;
    let ran = user(&tools, "1").await;
    let queue = Queue::default();
    queue.push(
        When::End,
        Message {
            text: "first".to_owned(),
            commands: vec![ran.clone()],
        },
    );
    let mut taken = queue.take();
    assert_eq!(taken[0].commands, [ran]);
    let mut again = taken.remove(0);
    again.text = "again".to_owned();
    queue.push(When::End, again);
    send(
        &mut session,
        &tools,
        &queue,
        Some("go".to_owned().into()),
        Vec::new(),
    )
    .await;

    let sent = messages(&session);
    assert_eq!(texts(&sent[0]), ["go"]);
    assert_eq!(texts(&sent[1]), ["again", "The user ran `1`:\n1\n"]);
    assert_eq!(sent.len(), 2);
}
