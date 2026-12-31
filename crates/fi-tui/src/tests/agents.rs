// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The list of the agents, and the log of one.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crossterm::event::{Event as Input, KeyCode, KeyModifiers, MouseButton, MouseEventKind};
use fi_core::{Content, Cost, Ended, Entry, Money, Report};

use super::Window;
use crate::{AgentRow, Command, Footer, Update, app::Effect};

fn agent(id: i64, depth: usize, task: &str, ended: Option<Ended>) -> AgentRow {
    AgentRow {
        id,
        depth,
        task: task.to_owned(),
        took: Duration::from_secs(u64::try_from(id).unwrap() * 20),
        ended,
        cost: Cost {
            spent: Money(420_000),
            priced: 1,
            unpriced: 0,
        },
    }
}

fn agents() -> Vec<AgentRow> {
    vec![
        agent(2, 1, "review", None),
        agent(3, 2, "read", Some(Ended::Failed("no network".to_owned()))),
        agent(5, 1, "write", Some(Ended::Done)),
    ]
}

/// A window with the list of agents open, before anything is known of them.
fn asked() -> Window {
    let mut window = Window::new(80, 24);
    window.update(Update::Footer(Footer {
        children: Some(1),
        ..Footer::default()
    }));
    window.write("/agents");
    let asked = window.command(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(asked, Some(Command::Agents));
    window
}

fn user(text: &str) -> (SystemTime, Entry) {
    let content = vec![Content::Text(text.to_owned())];
    (UNIX_EPOCH, Entry::User(content))
}

fn log(id: i64, entries: Vec<(SystemTime, Entry)>, whole: bool) -> Update {
    Update::Log {
        agent: agent(id, 1, "review", None),
        entries,
        whole,
    }
}

/// A window with the log of agent 2 open, in which `lines` are.
fn opened(lines: usize) -> Window {
    let mut window = asked();
    window.update(Update::Agents(agents()));
    let open = window.command(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(open, Some(Command::Log(2)));
    window.update(log(2, vec![user(&super::numbered(lines))], true));
    window
}

/// The row of the list that has `text`, with one space between its cells.
fn row(window: &mut Window, text: &str) -> String {
    let (_, y) = window.place(text);
    let row = window.screen().swap_remove(usize::from(y));
    row.split_whitespace().collect::<Vec<&str>>().join(" ")
}

#[test]
fn the_list_says_how_each_agent_is() {
    let mut window = asked();
    assert!(window.text().contains("loading"));
    window.update(Update::Agents(Vec::new()));
    assert!(window.text().contains("no agent yet"));

    window.update(Update::Agents(agents()));
    assert_eq!(row(&mut window, "review"), "→ 2 review working 40 s $0.42");
    assert_eq!(row(&mut window, "read"), "3 read failed 1 min $0.42");
    assert_eq!(row(&mut window, "write"), "5 write done 1 min $0.42");
    let [above, below] = ["2 review", "3 read"].map(|text| window.place(text).0);
    assert_eq!(below, above + 2, "it is below the one that asked it");

    window.write("nothing");
    assert!(window.text().contains("no match"));
}

#[test]
fn the_list_takes_half_of_the_window() {
    let mut window = asked();
    window.update(Update::Agents(
        (1..=30).map(|id| agent(id, 1, "look", None)).collect(),
    ));
    let screen = window.screen();
    let shown = screen.iter().filter(|row| row.contains("look")).count();
    assert!((6..=12).contains(&shown), "{screen:#?}");
    assert!(
        screen.iter().any(|row| row.contains("Agents")),
        "{screen:#?}"
    );
}

#[test]
fn the_choice_stays_on_an_agent_when_the_list_changes() {
    let mut window = asked();
    window.update(Update::Agents(agents()));
    window.key(KeyCode::Down);
    window.key(KeyCode::Down);
    let mut more = agents();
    more.insert(2, agent(4, 1, "test", None));
    window.update(Update::Agents(more));
    assert!(row(&mut window, "5 write").starts_with('→'));

    let left = window.command(KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(left, Some(Command::LeaveAgents));
    assert!(!window.text().contains("5 write"));
    // What was still on its way opens nothing.
    window.update(Update::Agents(agents()));
    window.update(log(2, vec![user("late")], true));
    let text = window.text();
    assert!(
        !text.contains("5 write") && !text.contains("late"),
        "{text}"
    );
}

#[test]
fn a_log_follows_its_agent_and_goes_back_to_the_list() {
    let mut window = asked();
    window.update(Update::Agents(agents()));
    window.key(KeyCode::Down);
    let open = window.command(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(open, Some(Command::Log(3)));
    assert_eq!(window.screen()[0], "agent 3");

    window.update(log(3, vec![user("first")], true));
    window.update(log(3, vec![user("second")], false));
    window.update(log(2, vec![user("of another")], false));
    let text = window.text();
    assert!(text.contains("first") && text.contains("second"), "{text}");
    assert!(!text.contains("of another"), "{text}");
    assert_eq!(window.screen()[0], "agent 3, working, 1 min, $0.42: review");
    assert!(text.contains("esc back"), "{text}");
    window.update(log(3, vec![user("anew")], true));
    assert!(!window.text().contains("first"));

    // Nothing is typed in the prompt meanwhile.
    window.write("c");
    let back = window.command(KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(back, Some(Command::Agents));
    assert!(row(&mut window, "3 read").starts_with('→'));
    window.key(KeyCode::Esc);
    assert!(window.app.prompt.is_empty());
}

#[test]
fn a_log_says_why_its_agent_failed() {
    let mut window = opened(1);
    let failed = agent(2, 1, "review", Some(Ended::Failed("no network".to_owned())));
    window.update(Update::Log {
        agent: AgentRow {
            cost: Cost::default(),
            ..failed
        },
        entries: Vec::new(),
        whole: false,
    });
    let title = "agent 2, failed (no network), 40 s: review";
    assert_eq!(window.screen()[0], title);
}

#[test]
fn a_log_scrolls_by_line() {
    let mut window = opened(60);
    assert!(window.text().contains("line 60"));
    assert!(window.screen()[0].starts_with("agent 2, "));
    window.key(KeyCode::Up);
    window.key(KeyCode::Up);
    let up = window.text();
    assert!(up.contains("line 59") && !up.contains("line 60"), "{up}");
    window.key(KeyCode::Down);
    let down = window.text();
    assert!(down.contains("line 60"), "{down}");
}

#[test]
fn a_log_is_searched_and_copied_from() {
    let mut window = opened(3);
    window.press(
        KeyCode::Char('f'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );
    let pasted = window
        .app
        .input(Input::Paste("line 2".to_owned()), window.now);
    assert!(pasted.is_empty());
    let text = window.text();
    assert!(text.contains("search: line 2") && text.contains("1/1"));
    // The first one closes the search only.
    assert!(window.key(KeyCode::Esc).is_empty());
    assert!(window.text().contains("esc back"));

    let (x, y) = window.place("line 2");
    window.mouse(MouseEventKind::Down(MouseButton::Left), x, y);
    window.mouse(MouseEventKind::Drag(MouseButton::Left), x + 5, y);
    let copied = window.mouse(MouseEventKind::Up(MouseButton::Left), x + 5, y);
    let again = window.press(KeyCode::Char('c'), KeyModifiers::SUPER);
    for effects in [copied, again] {
        assert!(matches!(effects.as_slice(), [Effect::Copy(text)] if text == "line 2"));
    }

    let back = window.command(KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert_eq!(back, Some(Command::Agents));
}

#[test]
fn the_reports_of_a_log_open_like_those_of_the_session() {
    let mut window = opened(1);
    let report = Entry::Report(Report {
        session: 3,
        entry: 9,
        task: "read".to_owned(),
        ended: Ended::Done,
        text: "Found.".to_owned(),
    });
    window.update(log(2, vec![(UNIX_EPOCH, report)], false));
    assert!(!window.text().contains("Found."));
    window.control('o');
    assert!(window.text().contains("Found."));
}
