// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tests of reading a table back.

use super::{Table, TableError, is_one_list, table};

fn read(text: &str) -> Table {
    table(text).unwrap().unwrap()
}

/// The text and order of each cell of the column `column`.
fn column(text: &str, column: usize) -> Vec<Option<(String, usize)>> {
    read(text)
        .rows
        .into_iter()
        .map(|mut row| row.swap_remove(column).map(|cell| (cell.text, cell.order)))
        .collect()
}

/// The cells of a column of `values`, as their texts and orders.
fn ordered(values: &[&str]) -> Vec<(String, usize)> {
    let rows: Vec<String> = values.iter().map(|value| format!("[{value}]")).collect();
    let text = format!("[[a];{}]", rows.join(","));
    column(&text, 0).into_iter().map(Option::unwrap).collect()
}

fn cells(pairs: &[(&str, usize)]) -> Vec<(String, usize)> {
    pairs
        .iter()
        .map(|&(text, order)| (text.to_owned(), order))
        .collect()
}

#[test]
fn a_table_has_the_text_of_each_cell_as_nu_writes_it() {
    let text = "[[name,size,modified,ok];['a b',100b,2024-01-02T03:04:05+00:00,true]]\n";
    let found = read(text);
    assert_eq!(found.columns, ["name", "size", "modified", "ok"]);
    let texts: Vec<_> = found.rows[0]
        .iter()
        .map(|cell| cell.as_ref().unwrap().text.clone())
        .collect();
    assert_eq!(texts, ["a b", "100b", "2024-01-02T03:04:05+00:00", "true"]);
}

#[test]
fn numbers_come_by_value() {
    assert_eq!(
        ordered(&["10", "2", "-1", "2.5", "2.0", "2"]),
        cells(&[
            ("10", 3),
            ("2", 1),
            ("-1", 0),
            ("2.5", 2),
            ("2.0", 1),
            ("2", 1)
        ])
    );
    // Two integers that are the same float.
    assert_eq!(
        ordered(&["9007199254740993", "9007199254740992"]),
        cells(&[("9007199254740993", 1), ("9007199254740992", 0)])
    );
}

#[test]
fn file_sizes_durations_and_dates_come_by_value() {
    assert_eq!(
        ordered(&["2kb", "100b", "1mib"]),
        cells(&[("2000b", 1), ("100b", 0), ("1048576b", 2)])
    );
    // As the log of a command writes a duration, and as `to nuon` does.
    let durations = [
        "'1min'", "'1.5sec'", "'-2ns'", "'1wk'", "'2day'", "'3hr'", "'4ms'", "'5µs'", "90sec",
    ];
    let orders: Vec<_> = ordered(&durations).into_iter().map(|cell| cell.1).collect();
    assert_eq!(orders, [4, 3, 0, 8, 7, 6, 2, 1, 5]);
    assert_eq!(ordered(&["90sec"]), cells(&[("1.5min", 0)]));
    for pair in [["'1sec'", "'1.5sec'"], ["'-2ns'", "'1ns'"]] {
        let orders: Vec<_> = ordered(&pair).into_iter().map(|cell| cell.1).collect();
        assert_eq!(orders, [0, 1], "{pair:?}");
    }
    assert_eq!(
        ordered(&[
            "2024-01-01T00:00:00+00:00",
            "2023-05-05T00:00:00+02:00",
            "2023-05-05T00:00:00+00:00"
        ])
        .into_iter()
        .map(|cell| cell.1)
        .collect::<Vec<_>>(),
        [2, 0, 1]
    );
}

#[test]
fn text_that_only_looks_like_a_duration_comes_by_text() {
    // A number without unit, two decimals, another unit and a sign alone are text.
    let orders: Vec<_> = ordered(&["'1.25sec'", "'1.sec'", "'5 apples'", "'-'", "'sec'"])
        .into_iter()
        .map(|cell| cell.1)
        .collect();
    assert_eq!(orders, [1, 2, 3, 0, 4]);
    // More than fits is text too.
    assert_eq!(ordered(&["'1844674407370955161.9sec'"])[0].1, 0);
}

#[test]
fn mixed_types_come_by_kind_then_value() {
    let orders: Vec<_> = ordered(&[
        "zed",
        "2024-01-01T00:00:00+00:00",
        "'1sec'",
        "5b",
        "1000",
        "abc",
        "[1]",
    ])
    .into_iter()
    .map(|cell| cell.1)
    .collect();
    // Text by text: `[1]` is before `abc`.
    assert_eq!(orders, [6, 3, 2, 1, 0, 5, 4]);
}

#[test]
fn a_nested_table_or_record_is_its_nuon_on_one_line() {
    assert_eq!(
        ordered(&["{b:1}", "[[c];[2]]"]),
        cells(&[("{b:1}", 1), ("[[c];[2]]", 0)])
    );
}

#[test]
fn a_list_of_records_is_a_table_and_a_value_it_lacks_is_empty() {
    let text = "[{a:1,b:x},{b:y,c:2},{a:null},{a:''}]";
    assert_eq!(read(text).columns, ["a", "b", "c"]);
    // By their names, in whatever order.
    assert_eq!(
        column("[{a:1,b:2},{b:3,a:4}]", 0),
        [Some(("1".to_owned(), 0)), Some(("4".to_owned(), 1))]
    );
    assert_eq!(
        column(text, 0),
        [Some(("1".to_owned(), 0)), None, None, None]
    );
    assert_eq!(
        column(text, 2),
        [None, Some(("2".to_owned(), 0)), None, None]
    );
}

#[test]
fn any_other_text_is_no_table() {
    for text in [
        "",
        "3",
        "plain text",
        "{a:1}",
        "[]",
        "[1,2]",
        "[{a:1},2]",
        "[{}]",
        "[[a];[1]] and more",
        "so: [[a];[1]]",
        "[[a];[1]]\n[[a];[1]]",
        "[[a];[1]] | length",
        "[[a];[1]",
        "[[a];[1]}",
        "[[a];['1]]",
        "[[a];[1]] # note",
        "[[a];[# ]]",
        "[[a];[$'(1)']]",
        "[[a];[r#'x]]",
        "[[a];[r#x]]",
    ] {
        assert!(matches!(table(text), Ok(None)), "{text:?}");
    }
    // Without a row, the names of the columns are lost.
    assert!(matches!(table("[[a,b];]"), Ok(None)));
}

#[test]
fn brackets_in_strings_are_not_counted() {
    let text = r#"[[a,b,c,d,e];["]\"[","'","]",r#'[']'#,`]`]]"#;
    assert_eq!(read(text).rows[0].len(), 5);
    let text = r"[[a];[r##'a'#b]'##]]";
    assert_eq!(column(text, 0), [Some(("a'#b]".to_owned(), 0))]);
    assert_eq!(column("[[a];[x#y]]", 0), [Some(("x#y".to_owned(), 0))]);
    assert_eq!(column("[[a];[à#y]]", 0), [Some(("à#y".to_owned(), 0))]);
}

#[test]
fn names_and_cells_are_read_with_their_control_characters() {
    let found = read("[[\"a\\tb\"];[\"c\\nd\\u{1b}[31m\"]]");
    assert_eq!(found.columns, ["a\tb"]);
    assert_eq!(found.rows[0][0].as_ref().unwrap().text, "c\nd\u{1b}[31m");
}

#[test]
fn text_nested_thousands_of_levels_deep_is_no_table() {
    for (open, close) in [("[", "]"), ("{a:", "}"), ("(", ")")] {
        let deep = |levels| format!("[{}1{}]", open.repeat(levels), close.repeat(levels));
        assert!(matches!(table(&deep(100_000)), Ok(None)));
    }
    // As deep as is read.
    let nested = |levels| format!("[{{a:{}1{}}}]", "[".repeat(levels), "]".repeat(levels));
    assert_eq!(read(&nested(super::DEPTH - 2)).columns, ["a"]);
    assert!(matches!(table(&nested(super::DEPTH - 1)), Ok(None)));
}

#[test]
fn a_table_has_at_most_100000_rows() {
    let rows = |count| format!("[[a];{}]", vec!["[1]"; count].join(","));
    assert_eq!(read(&rows(100_000)).rows.len(), 100_000);
    assert!(matches!(table(&rows(100_001)), Err(TableError::Rows)));
}

#[test]
fn a_table_is_read_from_at_most_16_mib() {
    let sized = |size: usize| format!("[[a];[{}]]", "x".repeat(size - "[[a];[]]".len()));
    assert_eq!(read(&sized(16_usize << 20_u32)).rows.len(), 1);
    let large = (16_usize << 20_u32) + 1;
    assert!(matches!(table(&sized(large)), Err(TableError::Bytes)));
    let records = format!("[{{a:'{}'}}]", "x".repeat(large));
    assert!(matches!(table(&records), Err(TableError::Bytes)));
    // A large log is no table, and says nothing.
    assert!(matches!(table(&"x".repeat(large)), Ok(None)));
    assert!(matches!(table(&"[INFO] x\n".repeat(large / 8)), Ok(None)));
}

#[test]
fn a_table_has_at_most_a_million_cells() {
    // A thousand rows, of which the first names every column.
    let wide = |columns| {
        let first: Vec<String> = (0..columns).map(|n| format!("k{n}:1")).collect();
        format!("[{{{}}}{}]", first.join(","), ",{k0:1}".repeat(999))
    };
    assert_eq!(read(&wide(1000_u32)).columns.len(), 1000);
    assert!(matches!(table(&wide(1001)), Err(TableError::Cells)));
}

#[test]
fn a_hash_starts_a_comment_only_outside_a_word_and_a_raw_string() {
    for text in [
        "[a#]",
        "[_#]",
        "[à#]",
        "[r#'a']'#]",
        "[r#'#]'#]",
        "[r##'a'#]'##]",
    ] {
        assert!(is_one_list(text.as_bytes()), "{text}");
    }
    for text in ["[ #]", "[-#]", "[1,#]"] {
        assert!(!is_one_list(text.as_bytes()), "{text}");
    }
}
