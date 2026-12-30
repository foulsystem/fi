// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Markdown as the rows it is shown in.

use ratatui::style::{Modifier, Style};

use crate::{
    markdown,
    text::{Frame, Row},
    theme,
};

fn rows(source: &str, width: usize) -> Vec<Row> {
    let mut rows = Vec::new();
    let style = Style::new().fg(theme::TEXT);
    markdown::render(source, style, Frame { width, bg: None }, &mut rows);
    rows
}

/// The rows as they are read.
fn shown(source: &str, width: usize) -> Vec<String> {
    rows(source, width)
        .iter()
        .map(|row| {
            let spans = row.lead.iter().chain(&row.spans);
            let text: String = spans.map(|span| &*span.content).collect();
            text.trim_end().to_owned()
        })
        .collect()
}

/// The style of the first span that reads `text`.
fn style(rows: &[Row], text: &str) -> Style {
    rows.iter()
        .flat_map(|row| &row.spans)
        .find(|span| span.content == text)
        .unwrap_or_else(|| panic!("no span {text:?} in {rows:#?}"))
        .style
}

#[test]
fn each_emphasis_adds_to_the_style_of_the_text() {
    let rows = rows("plain *it* **bold** ~~gone~~ `code`", 80);
    assert_eq!(style(&rows, "plain ").fg, Some(theme::TEXT));
    for (text, modifier) in [
        ("it", Modifier::ITALIC),
        ("bold", Modifier::BOLD),
        ("gone", Modifier::CROSSED_OUT),
    ] {
        let style = style(&rows, text);
        assert_eq!(style.add_modifier, modifier, "{text}");
        assert_eq!(style.fg, Some(theme::TEXT), "{text}");
    }
    assert_eq!(style(&rows, "code").fg, Some(theme::MD_CODE));
}

#[test]
fn the_first_heading_is_underlined() {
    let source = "# one\n\n## two\n\n### three";
    assert_eq!(shown(source, 80), [" one", "", " two", "", " ### three"]);
    let rows = rows(source, 80);
    let bold = Modifier::BOLD;
    assert_eq!(
        style(&rows, "one").add_modifier,
        bold | Modifier::UNDERLINED
    );
    assert_eq!(style(&rows, "two").add_modifier, bold);
}

#[test]
fn a_link_shows_its_address_when_its_text_does_not() {
    let source = "[a](u) <http://x.y> [b]()";
    assert_eq!(shown(source, 80), [" a (u) http://x.y b"]);
    let rows = rows(source, 80);
    assert_eq!(style(&rows, "a").fg, Some(theme::MD_LINK));
    assert_eq!(style(&rows, " (u)").fg, Some(theme::MD_LINK));
}

#[test]
fn a_url_that_is_no_link_is_coloured_whole() {
    // The parser cuts it at each of these signs.
    let url = "https://a.b/c_d?e=[f]&g=h";
    let rows = rows(&format!("see **{url}**, then"), 80);
    let style = style(&rows, url);
    assert_eq!(style.fg, Some(theme::MD_LINK));
    assert_eq!(style.add_modifier, Modifier::BOLD | Modifier::UNDERLINED);
}

#[test]
fn each_line_of_an_html_block_is_a_row() {
    assert_eq!(
        shown("<div>\nfoo\n</div>", 80),
        [" <div>", " foo", " </div>"]
    );
}

#[test]
fn a_rule_in_a_quote_is_as_wide_as_what_is_left() {
    assert_eq!(shown("> a\n>\n> ---", 12), [" │ a", " │", " │ ────────"]);
}

#[test]
fn a_wrapped_list_item_goes_on_below_its_text() {
    assert_eq!(
        shown("- one two three", 9),
        [" - one", "   two", "   three"]
    );
}

#[test]
fn a_table_shares_the_width_that_its_borders_leave() {
    let source = "> 1. item\n>\n\
        >    | h | value |\n\
        >    |---|---|\n\
        >    | aaaaaaaaaaaaaaaaaaaa | b |\n\
        >    | c | ddddddddddd |";
    assert_eq!(
        shown(source, 30),
        [
            " │ 1. item",
            " │    ┌──────────┬──────────┐",
            " │    │ h        │ value    │",
            " │    ├──────────┼──────────┤",
            " │    │ aaaaaaaa │ b        │",
            " │    │ aaaaaaaa │          │",
            " │    │ aaaa     │          │",
            " │    ├──────────┼──────────┤",
            " │    │ c        │ dddddddd │",
            " │    │          │ ddd      │",
            " │    └──────────┴──────────┘",
        ]
    );
    let rows = rows(source, 30);
    assert!(style(&rows, "h").add_modifier.contains(Modifier::BOLD));
    assert!(!style(&rows, "c").add_modifier.contains(Modifier::BOLD));
}

#[test]
fn a_table_too_wide_for_its_borders_is_shown_as_written() {
    let source = "| a | b | c |\n|---|---|---|\n| 1 | 2 | 3 |";
    assert_eq!(
        shown(source, 18),
        [
            " ┌───┬───┬───┐",
            " │ a │ b │ c │",
            " ├───┼───┼───┤",
            " │ 1 │ 2 │ 3 │",
            " └───┴───┴───┘",
        ]
    );
    assert_eq!(
        shown(source, 17),
        [" | a | b | c |", " |---|---|---|", " | 1 | 2 | 3 |"]
    );
}

/// The same, without the padding on the left.
fn unpadded(source: &str, width: usize) -> Vec<String> {
    shown(source, width)
        .iter()
        .map(|row| row.strip_prefix(' ').unwrap_or(row).to_owned())
        .collect()
}

#[test]
fn a_block_in_an_item_starts_its_own_row() {
    for (source, rows) in [
        ("- foo\n  # bar", &["- foo", "  bar"][..]),
        ("- foo\n  <div>", &["- foo", "  <div>"]),
        ("- foo\n  ***\n  bar", &["- foo", "  ────────", "  bar"]),
        ("- - foo", &["- - foo"]),
        ("- ```\n  a\n  ```", &["- ```", "    a", "  ```"]),
        ("- foo\n-\n- bar", &["- foo", "-", "- bar"]),
    ] {
        assert_eq!(unpadded(source, 12), rows, "{source:?}");
    }
}

#[test]
fn quotes_and_items_lead_a_row_in_their_order() {
    for (source, rows) in [
        ("- a\n  > b", &["- a", "  │ b"][..]),
        ("> - a\n> - b", &["│ - a", "│ - b"]),
        ("1. > a\n   > b", &["1. │ a", "   │ b"]),
        ("> 1. > a", &["│ 1. │ a"]),
    ] {
        assert_eq!(unpadded(source, 20), rows, "{source:?}");
    }
}

#[test]
fn only_a_loose_list_has_empty_lines() {
    for (source, rows) in [
        ("- a\n- b\n  - c\n- d", &["- a", "- b", "  - c", "- d"][..]),
        ("- a\n\n- b", &["- a", "", "- b"]),
        ("- a\n\n  b", &["- a", "", "  b"]),
        ("> - a\n>\n> - b", &["│ - a", "│", "│ - b"]),
        ("- a\n\nb", &["- a", "", "b"]),
    ] {
        assert_eq!(unpadded(source, 20), rows, "{source:?}");
    }
}

#[test]
fn a_tab_indents_as_the_specification_says() {
    for (source, rows) in [
        ("- a\n\n\tb", &["- a", "", "  b"][..]),
        (" - a\n   - b\n\t - c", &["- a", "  - b", "    - c"]),
        ("\ta", &["```", "  a", "```"]),
        ("a\tb", &["a   b"]),
    ] {
        assert_eq!(unpadded(source, 20), rows, "{source:?}");
    }
}

#[test]
fn a_link_without_text_shows_its_address() {
    assert_eq!(unpadded("![](u) and [a](v)", 40), ["(u) and a (v)"]);
}

#[test]
fn a_tab_in_a_table_keeps_the_columns_aligned() {
    let rows = unpadded("| a\tb |\n|---|\n| c |", 20);
    assert_eq!(rows.get(1).map(String::as_str), Some("│ a   b │"));
    assert_eq!(rows.get(3).map(String::as_str), Some("│ c     │"));
}

#[test]
fn a_copy_has_the_markers_but_not_the_borders() {
    for (source, copied) in [
        ("- a\n  - b", &["- a", "  - b"][..]),
        ("> - a", &["- a"]),
        ("- a\n  > b", &["- a", "b"]),
    ] {
        let texts: Vec<String> = rows(source, 20)
            .iter()
            .map(|row| row.spans.iter().map(|span| &*span.content).collect())
            .collect();
        assert_eq!(texts, copied, "{source:?}");
    }
}
