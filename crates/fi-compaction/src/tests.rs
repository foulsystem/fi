// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use crate::{Item, Kind, view};

fn item(id: i64, kind: Kind<'_>) -> Item<'_> {
    Item { id, kind }
}

fn call<'a>(name: &'a str, input: &'a str, failed: bool) -> Kind<'a> {
    Kind::Call {
        name,
        input,
        failed,
    }
}

#[test]
fn a_heading_starts_each_run_of_the_same_entry_and_role() {
    let items = [
        item(1, Kind::User("hello\n  there")),
        item(2, Kind::Assistant("I look.")),
        item(2, call("nu", r#"{"command":"ls"}"#, false)),
        item(2, call("read", r#"{"path":"a"}"#, true)),
        item(3, Kind::Output("one")),
        item(3, Kind::Output("two")),
        item(4, Kind::User("and now")),
    ];
    assert_eq!(
        view(&items, 4096),
        "#1 user\nhello\n  there\n\n\
         #2 assistant\nI look.\nnu {\"command\":\"ls\"}\nread {\"path\":\"a\"} (failed)\n\n\
         #3 output\none\ntwo\n\n\
         #4 user\nand now\n"
    );
}

#[test]
fn a_call_is_one_line_cut_after_200_bytes() {
    let input = format!("{{\"command\":\n\t \"{}\"}}", "é".repeat(200));
    let shown = view(&[item(1, call("nu", &input, true))], 4096);
    // `{"command": "` is 13 bytes, so the last character that fits ends at 199.
    let cut = format!("{{\"command\": \"{}", "é".repeat(93));
    assert_eq!(shown, format!("#1 assistant\nnu {cut}… (failed)\n"));
    let whole = "x".repeat(200);
    let shown = view(&[item(1, call("nu", &whole, false))], 4096);
    assert_eq!(shown, format!("#1 assistant\nnu {whole}\n"));
}

#[test]
fn only_the_last_100_calls_are_shown_and_all_that_was_said() {
    let inputs: Vec<String> = (1_u8..=102).map(|id| format!("<{id}>")).collect();
    let mut items = vec![item(0, Kind::Assistant("I look."))];
    for (id, input) in (1..).zip(&inputs) {
        items.push(item(id, call("nu", input, false)));
    }
    items.push(item(103, Kind::Assistant("done")));
    let shown = view(&items, 1 << 20);
    assert!(
        shown
            .starts_with("#0 assistant\nI look.\n\n[left out: #1 to #2]\n\n#3 assistant\nnu <3>\n"),
        "{shown}"
    );
    assert_eq!(shown.matches("nu <").count(), 100);
    assert!(
        shown.ends_with("nu <102>\n\n#103 assistant\ndone\n"),
        "{shown}"
    );
}

#[test]
fn a_long_text_loses_its_middle() {
    let text = format!("{}{}{}", "a".repeat(512), "é".repeat(1000), "z".repeat(512));
    assert_eq!(
        view(&[item(1, Kind::User(&text))], 4096),
        format!(
            "#1 user\n{}\n[2000 bytes left out]\n{}\n",
            "a".repeat(512),
            "z".repeat(512)
        )
    );
    // Never cut inside a character: each end stops before the one that does not fit.
    let text = "é".repeat(600);
    assert_eq!(
        view(&[item(1, Kind::User(&format!("a{text}a")))], 4096),
        format!(
            "#1 user\na{}\n[180 bytes left out]\n{}a\n",
            "é".repeat(255),
            "é".repeat(255)
        )
    );
}

#[test]
fn the_oldest_are_left_out_and_the_first_message_stays() {
    let long = "x".repeat(800);
    let items = [
        item(1, Kind::User("first")),
        item(2, Kind::Assistant("small and old")),
        item(3, Kind::Assistant(&long)),
        item(4, Kind::Assistant(&long)),
        item(5, Kind::Assistant(&long)),
        item(6, Kind::Assistant(&long)),
        item(7, Kind::User("last")),
    ];
    // Filling stops at the first that does not fit, so the small one before it is left out too.
    assert_eq!(
        view(&items, 3300),
        format!(
            "#1 user\nfirst\n\n[left out: #2 to #3]\n\n#4 assistant\n{long}\n\n\
             #5 assistant\n{long}\n\n#6 assistant\n{long}\n\n#7 user\nlast\n"
        )
    );
}

#[test]
fn everything_fits_in_exactly_its_own_size() {
    let items = [
        item(1, Kind::User("first")),
        item(2, Kind::Assistant("second")),
    ];
    let whole = view(&items, 4096);
    assert_eq!(view(&items, whole.len()), whole);
    assert_eq!(
        view(&items, whole.len() - 1),
        "#1 user\nfirst\n\n[left out: #2]\n"
    );
}

#[test]
fn the_first_message_is_there_even_when_it_does_not_fit() {
    let items = [item(1, Kind::User("x")), item(2, Kind::Assistant("y"))];
    assert_eq!(view(&items, 4), "#1 user\nx\n\n[left out: #2]\n");
}

#[test]
fn what_the_user_said_and_the_outputs_are_kept_before_the_rest() {
    let long = "x".repeat(800);
    let items = [
        item(1, Kind::User("first")),
        item(2, Kind::Assistant("small and old")),
        item(3, Kind::User("middle")),
        item(4, Kind::Assistant(&long)),
        item(5, Kind::Assistant(&long)),
        item(6, Kind::Assistant(&long)),
        item(7, Kind::Assistant(&long)),
        item(8, Kind::User("last")),
        item(9, Kind::Output(&long)),
    ];
    assert_eq!(
        view(&items, 3300),
        format!(
            "#1 user\nfirst\n\n[left out: #2]\n\n#3 user\nmiddle\n\n[left out: #4 to #5]\n\n\
             #6 assistant\n{long}\n\n#7 assistant\n{long}\n\n#8 user\nlast\n\n#9 output\n{long}\n"
        )
    );
}

#[test]
fn the_outputs_get_room_before_older_messages_of_the_user() {
    let long = "x".repeat(900);
    let items = [
        item(1, Kind::User(&long)),
        item(2, Kind::User(&long)),
        item(3, Kind::User(&long)),
        item(4, Kind::Assistant("a")),
        item(5, Kind::Output(&long)),
        item(5, Kind::Output("end")),
    ];
    assert_eq!(
        view(&items, 3640),
        format!(
            "#1 user\n{long}\n\n[left out: #2]\n\n#3 user\n{long}\n\n[left out: #4]\n\n\
             #5 output\n{long}\nend\n"
        )
    );
}

#[test]
fn a_view_may_have_no_message_of_the_user_and_no_item() {
    assert_eq!(view(&[], 0), "");
    assert_eq!(
        view(&[item(4, Kind::Output("out"))], 4096),
        "#4 output\nout\n"
    );
    assert_eq!(view(&[item(4, Kind::Output("out"))], 0), "[left out: #4]\n");
}
