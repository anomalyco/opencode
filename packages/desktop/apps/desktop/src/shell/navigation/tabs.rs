//! Navigation Tabs mode (side and top tabs with pins, `packages/app/src/shell/navigation/tabs.tsx`,
//! `opencode#67793`). Side tabs list in sections (`tabs::sections`).

use opencode_i18n::t;
use opencode_ui::palette::Pal;
use rune::{El, TextStyle, col, row, text};

use crate::tabs::{Tab, pins};
use crate::view::sidebar::pinned_area;
use crate::view::tab_strip;
use crate::App;

const EMPTY_TEXT: TextStyle = TextStyle::new(12.0, 500.0).lh(16.0);

/// Visible tab UIDs in exact rendered order (pins, then the open tabs, a folded section's hidden).
/// Sorted by Manual there are no pins apart: ⌘1–9 take the list's first nine rows.
pub fn visible_uids(s: &App) -> Vec<String> {
    let mut out = if pins::apart(s) { pins::visible_uids(s) } else { Vec::new() };
    let rest = crate::tabs::sections::visible_uids(s)
        .unwrap_or_else(|| s.tabs.iter().filter(|t| s.tab_in_strip(t) && !pins::holds(s, t)).map(Tab::uid).collect());
    let pinned = out.len();
    out.reserve(rest.len());
    for uid in rest {
        if !out[..pinned].contains(&uid) {
            out.push(uid);
        }
    }
    out
}

/// Side tabs: the pinned area (none sorted by Manual), then the open tabs in their sections.
pub fn vertical(s: &App, p: &Pal) -> El {
    let pinned = pins::apart(s).then(|| pinned_area::vertical(s, p, false)).flatten();
    let empty = pinned.is_none()
        && !s.tabs.iter().any(|t| s.tab_in_strip(t) && !pins::holds(s, t))
        && !(s.live() && crate::launch::waiting(s));
    let lead = if empty {
        let note = row().key("nav-tabs-empty").w_full().py(24.0).center().child(text(t!("navigation.empty.title")).font(EMPTY_TEXT).color(p.faint));
        Some(col().key("nav-tabs-lead").w_full().child(note))
    } else {
        pinned
    };
    crate::view::sidebar::sections::list(s, p, lead)
}

/// Ordered horizontal tab indices for top tabs (no breaks between them).
pub fn horizontal_strip_indices(s: &App) -> (Vec<usize>, tab_strip::Sections) {
    let shown = s.tabs.iter().enumerate().filter(|(_, t)| s.tab_in_strip(t) && !pins::holds(s, t)).map(|(i, _)| i).collect();
    (shown, tab_strip::Sections::default())
}
