// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The colours: the dark theme of [pi](https://github.com/earendil-works/pi), Copyright (c) 2026
//! Earendil Inc., under the MIT licence.

use fi_core::Effort;
use ratatui::style::Color;

pub(crate) const ACCENT: Color = Color::Rgb(0xa7, 0x98, 0xd7);
pub(crate) const ERROR: Color = Color::Rgb(0xea, 0x7f, 0x81);
pub(crate) const WARNING: Color = Color::Rgb(0xcd, 0x9a, 0x22);
pub(crate) const MUTED: Color = Color::Rgb(0x9d, 0xa5, 0xa9);
pub(crate) const DIM: Color = Color::Rgb(0x7e, 0x88, 0x8e);
pub(crate) const TEXT: Color = Color::Rgb(0xde, 0xe0, 0xe1);
pub(crate) const THINKING_TEXT: Color = Color::Rgb(0x96, 0xa0, 0xa4);
pub(crate) const SEARCH_MATCH_BG: Color = Color::Rgb(0x4e, 0x2f, 0x1b);
pub(crate) const SEARCH_MATCH_TEXT: Color = Color::Rgb(0x9d, 0xa5, 0xa9);
pub(crate) const USER_MESSAGE_BG: Color = Color::Rgb(0x21, 0x3b, 0x49);
pub(crate) const USER_MESSAGE_TEXT: Color = Color::Rgb(0xde, 0xe0, 0xe1);
pub(crate) const TOOL_PENDING_BG: Color = Color::Rgb(0x34, 0x38, 0x3a);
pub(crate) const TOOL_SUCCESS_BG: Color = Color::Rgb(0x25, 0x41, 0x31);
pub(crate) const TOOL_ERROR_BG: Color = Color::Rgb(0x5b, 0x28, 0x2a);
pub(crate) const TOOL_TITLE: Color = Color::Rgb(0xde, 0xe0, 0xe1);
pub(crate) const TOOL_OUTPUT: Color = Color::Rgb(0x9d, 0xa5, 0xa9);
pub(crate) const MD_HEADING: Color = Color::Rgb(0xcd, 0x9a, 0x22);
pub(crate) const MD_LINK: Color = Color::Rgb(0x69, 0xad, 0xd0);
pub(crate) const MD_LINK_URL: Color = Color::Rgb(0x9d, 0xa5, 0xa9);
pub(crate) const MD_CODE: Color = Color::Rgb(0xa7, 0x98, 0xd7);
pub(crate) const MD_CODE_BLOCK: Color = Color::Rgb(0x68, 0xb7, 0x8d);
pub(crate) const MD_CODE_BLOCK_BORDER: Color = Color::Rgb(0x9d, 0xa5, 0xa9);
pub(crate) const MD_QUOTE: Color = Color::Rgb(0x9d, 0xa5, 0xa9);
pub(crate) const MD_QUOTE_BORDER: Color = Color::Rgb(0x9d, 0xa5, 0xa9);
pub(crate) const MD_HR: Color = Color::Rgb(0x9d, 0xa5, 0xa9);
pub(crate) const MD_LIST_BULLET: Color = Color::Rgb(0xa7, 0x98, 0xd7);
pub(crate) const DIFF_ADDED: Color = Color::Rgb(0x68, 0xb7, 0x8d);
pub(crate) const DIFF_REMOVED: Color = Color::Rgb(0xea, 0x7f, 0x81);
pub(crate) const DIFF_CONTEXT: Color = Color::Rgb(0x9d, 0xa5, 0xa9);

/// The border of the prompt at `effort`.
pub(crate) fn effort(effort: Effort) -> Color {
    match effort {
        Effort::Low => Color::Rgb(0x54, 0x89, 0xa4),
        Effort::Medium => Color::Rgb(0x61, 0x85, 0xcc),
        Effort::High => Color::Rgb(0x97, 0x76, 0xe5),
        Effort::Xhigh => Color::Rgb(0xde, 0x54, 0xc1),
        Effort::Max => Color::Rgb(0xfe, 0x54, 0x62),
    }
}
