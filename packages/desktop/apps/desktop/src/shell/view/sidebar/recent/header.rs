//! Memoized group header for Consolidated List's virtualized Recent sidebar (`recent-sessions.tsx`,
//! `opencode#66265`), extracted from [`super`].

use std::hash::{DefaultHasher, Hash, Hasher};

use super::HOVERED_HEADER;
use super::super::recent_view::{self, RecentStatus};
use super::super::*;
use crate::popup::MenuButton as _;
use opencode_i18n::t;

/// Display state for one virtualized Recent group header row.
pub(super) struct GroupHeader {
    pub label: String,
    pub count: Option<usize>,
    pub collapsible: bool,
    pub collapsed: bool,
    pub mark: Option<RecentStatus>,
    pub hidden_draft: bool,
}

/// Explicit hover-header transition: returns `Some(next)` only when `HOVERED_HEADER` changes.
fn next_hovered_header(cur: Option<&str>, key: &str, inside: bool) -> Option<Option<String>> {
    match (inside, cur == Some(key)) {
        (true, false) => Some(Some(key.to_owned())),
        (false, true) => Some(None),
        _ => None,
    }
}

pub(super) fn group_header(s: &App, p: &Pal, group_key: &str, g: &GroupHeader) -> El {
    let (label, count, collapsible, collapsed, mark, hidden_draft) = (g.label.as_str(), g.count, g.collapsible, g.collapsed, g.mark, g.hidden_draft);
    let trigger_key = format!("recent-view-trigger-{group_key}");
    let menu_open = s.popup.open_at(&trigger_key);
    let button_key = format!("recent-header-{group_key}");
    let hovered = collapsible && s.kernel.slots.get(&HOVERED_HEADER).as_deref() == Some(button_key.as_str());
    let nav_proto = collapsible && s.settings.navigation_prototype();
    let hover_none = session_view::style::hover_none();
    let row_key = format!("recent-head-row-{group_key}");
    let row_ver = {
        let mut h = DefaultHasher::new();
        (
            (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
            opencode_i18n::locale().id(),
            session_view::scroller::device_scale().to_bits(),
            hover_none,
            (group_key, label, count, collapsible, collapsed, mark.map(|m| m as u8), hidden_draft, menu_open, hovered, nav_proto),
        )
            .hash(&mut h);
        h.finish()
    };
    rune::memo(row_key.as_str(), row_ver, || {
        let open_key = trigger_key.clone();
        let sliders = super::super::super::home::projects::icon_button(p, &trigger_key, t!("sidebar.recent.view.options"), &ic::OUTLINE_SLIDERS, menu_open)
            .focus_inset(p)
            .menu_button(trigger_key.clone(), move |s: &mut App, tx: &mut Tx| recent_view::open_menu(s, open_key.clone(), tx));
        let sliders = if menu_open { sliders } else { sliders.help(t!("sidebar.recent.view.options")) };
        let sliders = el().pin(None, Some(2.0), Some(4.0), None).child(if menu_open { sliders } else { session_view::style::hover_reveal(sliders) });

        let heading = if collapsible {
            let toggle_key = group_key.to_owned();
            let mut btn = row()
                .key(button_key.clone())
                .role("button")
                .label(label.to_owned())
                .expanded(!collapsed)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .h(24.0)
                .pl(8.0)
                .pr(32.0)
                .gap(4.0)
                .center_y()
                .radius(6.0)
                .focus_inset(p)
                // Commit without `tx.instant()` so the chevron rotates smoothly over 150 ms (`CHEVRON`,
                // `recent-sessions.tsx:1222-1225`, `opencode#66265`).
                .on_press(move |s: &mut App, _tx: &mut Tx| {
                    recent_view::toggle_collapsed(s, &toggle_key);
                })
                // Track pointer hover on the heading button itself so hovering the sibling Group and
                // sort button keeps the heading label muted while keeping the chevron visible
                // (`packages/app/src/shell/titlebar/recent-sessions.tsx:1201`, `opencode#66265`).
                .on_hover_change({
                    let key = button_key.clone();
                    move |s: &mut App, inside: bool, tx: &mut Tx| {
                        let next = next_hovered_header(s.kernel.slots.untracked(&HOVERED_HEADER).as_deref(), &key, inside);
                        if let Some(next) = next {
                            *s.kernel.slots.get_mut(&HOVERED_HEADER) = next;
                            tx.instant();
                        } else {
                            tx.live_only();
                        }
                    }
                })
                .child(
                    text(label.to_owned())
                        .font(UI_MED)
                        .color(if hovered { p.text } else { p.muted })
                        .shrink()
                        .truncate(),
                );
            if let Some(n) = count {
                btn = btn.child(text(n.to_string()).font(UI_SMALL).color(p.faint));
            }
            if hidden_draft {
                btn = btn.description_static(t!("rune.sidebar.unsentDraft")).child(super::super::pins::draft_mark(p));
            }
            if let Some(m) = mark {
                let dot = if m == RecentStatus::Attention { session_view::style::Dot::Attention } else { session_view::style::Dot::Unread };
                btn = btn.child(el().key("group-dot").child(session_view::style::status_dot(p, dot, session_view::style::DOT)));
            }
            // Under Consolidated the chevron shows with the pointer over the header or the keyboard's
            // focus on the header's button, on a 150 ms fade (`recent-sessions.tsx:1222-1225`,
            // `GroupHeader`'s `hoverReveal`, opencode#66265); otherwise it always shows.
            btn.child(if nav_proto {
                super::super::pinned_area::group_chevron(p, !collapsed, &button_key)
            } else {
                icon(&ic::FILL_TRIANGLE_DOWN, 14.0).color(p.icon_muted).icon_rotation(if collapsed { -std::f32::consts::FRAC_PI_2 } else { 0.0 }).mirror_in_rtl()
            })
        } else {
            row()
                .key(button_key.clone())
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .h(24.0)
                .pl(8.0)
                .pr(32.0)
                .center_y()
                .child(text(label.to_owned()).font(UI_MED).color(p.muted).shrink().truncate())
        };
        // Only the pointer lights the header (`group-hover/header`): the Group and sort button shows
        // for the header's hover or its own focus (`recent-sessions.tsx:1231`), not for focus on
        // the header's button.
        row().key(row_key.clone()).w_full().h(24.0).center_y().hover_group_pointer().child(heading).child(sliders)
    })
}
