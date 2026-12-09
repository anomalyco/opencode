//! New navigation Tabs mode (side and top tabs with pins and manual groups from
//! `navigation.groups`, `packages/app/src/shell/navigation/tabs.tsx`, `opencode#67793`).

use std::collections::HashSet;

use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use rune::{El, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_theme_opencode::icons as ic;

use super::groups::{self, nav_key};
use crate::tabs::{Tab, pins};
use crate::view::sidebar::pinned_area;
use crate::view::tab_strip;
use crate::App;

const GROUP_HEAD: TextStyle = TextStyle::new(12.0, 500.0).lh(16.0);

/// Visible tab UIDs in exact rendered order (pins, then manual groups' tabs, then ungrouped tabs).
pub fn visible_uids(s: &App) -> Vec<String> {
    let mut out = pins::visible_uids(s);
    let nav = super::state(s);
    let doc = &nav.groups.doc;
    let unpinned: Vec<&Tab> = s
        .tabs
        .iter()
        .filter(|t| s.tab_in_strip(t) && !pins::holds(s, t))
        .collect();
    let group_ids: HashSet<&str> = doc.groups.iter().map(|g| g.id.as_str()).collect();
    for g in &doc.groups {
        let sec_id = format!("tabgroup:{}", g.id);
        if nav.collapsed.contains(&sec_id) {
            continue;
        }
        for t in &unpinned {
            if !t.is_draft() && doc.membership.get(&nav_key(&t.server, &t.id)).map(String::as_str) == Some(g.id.as_str()) {
                let uid = t.uid();
                if !out.contains(&uid) {
                    out.push(uid);
                }
            }
        }
    }
    for t in &unpinned {
        let grouped = !t.is_draft()
            && doc.membership.get(&nav_key(&t.server, &t.id)).is_some_and(|gid| group_ids.contains(gid.as_str()));
        if !grouped {
            let uid = t.uid();
            if !out.contains(&uid) {
                out.push(uid);
            }
        }
    }
    out
}

/// Side tabs with pinned area, manual groups, and ungrouped open tabs.
pub fn vertical(s: &App, p: &Pal) -> El {
    let nav = super::state(s);
    let doc = &nav.groups.doc;
    let group_ids: HashSet<&str> = doc.groups.iter().map(|g| g.id.as_str()).collect();
    let unpinned: Vec<(usize, &Tab)> = s
        .tabs
        .iter()
        .enumerate()
        .filter(|(_, t)| s.tab_in_strip(t) && !pins::holds(s, t))
        .collect();

    let mut body = col().key("nav-tabs-side").w_full().gap(8.0);
    if let Some(pinned) = pinned_area::vertical(s, p, true) {
        body = body.child(pinned);
    }
    for g in &doc.groups {
        let indices: Vec<usize> = unpinned
            .iter()
            .filter(|(_, t)| !t.is_draft() && doc.membership.get(&nav_key(&t.server, &t.id)).map(String::as_str) == Some(g.id.as_str()))
            .map(|(i, _)| *i)
            .collect();
        if indices.is_empty() {
            continue;
        }
        let sec_id = format!("tabgroup:{}", g.id);
        let collapsed = nav.collapsed.contains(&sec_id);
        let chevron = icon(&ic::CHEVRON_DOWN, 12.0)
            .color(p.icon_muted)
            .icon_rotation(if collapsed { -std::f32::consts::FRAC_PI_2 } else { 0.0 })
            .mirror_in_rtl();
        let dot = el().size(8.0, 8.0).radius(4.0).fill(groups::swatch_color(p, g.color));
        let hdr = if let Some(field) = groups::editing(s, &g.id) {
            row()
                .key(format!("nav-tabgrp-hdr-{}", g.id))
                .w_full()
                .h(24.0)
                .px(8.0)
                .gap(6.0)
                .center_y()
                .radius(4.0)
                .child(chevron)
                .child(dot)
                .child(groups::rename_field(p, field, GROUP_HEAD))
        } else {
            let gid = g.id.clone();
            let rename_id = g.id.clone();
            row()
                .key(format!("nav-tabgrp-hdr-{}", g.id))
                .role("button")
                .label(g.name.clone())
                .expanded(!collapsed)
                .w_full()
                .h(24.0)
                .px(8.0)
                .gap(6.0)
                .center_y()
                .radius(4.0)
                .hover(p.hover)
                .focus_inset(p)
                .on_press_tx(move |s: &mut App, tx: &mut Tx| {
                    tx.instant();
                    let c = &mut super::state_mut(s).collapsed;
                    if !c.remove(&sec_id) {
                        c.insert(sec_id.clone());
                    }
                })
                .on_double_press_tx(move |s: &mut App, tx: &mut Tx| {
                    groups::start_rename(s, &rename_id, tx);
                })
                .on_secondary_press(move |s: &mut App, press, tx| {
                    groups::open_group_options(s, &gid, press.into(), tx);
                })
                .child(chevron)
                .child(dot)
                .child(text(g.name.clone()).font(GROUP_HEAD).color(p.muted).truncate())
                .child(spacer())
        };
        let mut block = col().key(format!("nav-tabgrp-{}", g.id)).w_full().gap(2.0).child(hdr);
        if !collapsed {
            block = block.child(sized_strip(s, p, &format!("nav-tabgrp-strip-{}", g.id), &indices));
        }
        body = body.child(block);
    }
    let ungrouped: Vec<usize> = unpinned
        .iter()
        .filter(|(_, t)| {
            t.is_draft()
                || !doc
                    .membership
                    .get(&nav_key(&t.server, &t.id))
                    .is_some_and(|gid| group_ids.contains(gid.as_str()))
        })
        .map(|(i, _)| *i)
        .collect();
    if !ungrouped.is_empty() {
        body = body.child(sized_strip(s, p, "nav-tabs-ungrouped", &ungrouped));
    } else if doc.groups.is_empty() && pins::visible_items(s).is_empty() {
        body = body.child(
            row().key("nav-tabs-empty").w_full().py(24.0).center().child(text(t!("navigation.empty.title")).font(GROUP_HEAD).color(p.faint)),
        );
    }
    let viewport = col()
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .on_layout_tx(|s: &mut App, r: [f32; 4], tx: &mut Tx| {
            tx.live_only();
            s.strip_laid_out(r);
        });
    opencode_ui::scroller::scroller("nav-tabs-scroll").hidden(viewport, body)
}

/// Wraps a vertical `section_strip` in a height matching its measured `{key}-list` content.
/// Vertical `TabStrip` nests its rows inside a `grow(1.0).min_h(0.0).scroll(...)` viewport, which
/// collapses to 0 pt inside an outer auto-height scroll container (`nav-tabs-scroll`) unless its
/// parent supplies an explicit height (matching `pinned_area::side_tabs`).
fn sized_strip(s: &App, p: &Pal, key: &str, indices: &[usize]) -> El {
    let list_key = format!("{key}-list");
    // 28 pt row + 3 pt vertical gap between rows + 16 pt default bottom scroll-fade padding.
    let fallback = (indices.len() as f32 * 31.0 - 3.0).max(0.0) + 16.0;
    let h = rune::memo::layout_with(&list_key, |r| r[3]).filter(|&h| h > 0.0).unwrap_or(fallback);
    col()
        .key(format!("{key}-box"))
        .w_full()
        .h(h)
        .child(tab_strip::section_strip(s, p, key, indices, false))
}

/// Ordered horizontal tab indices for New navigation top-tabs mode.
pub fn horizontal_indices(s: &App) -> Vec<usize> {
    let doc = &super::state(s).groups.doc;
    let group_ids: HashSet<&str> = doc.groups.iter().map(|g| g.id.as_str()).collect();
    let unpinned: Vec<(usize, &Tab)> = s
        .tabs
        .iter()
        .enumerate()
        .filter(|(_, t)| s.tab_in_strip(t) && !pins::holds(s, t))
        .collect();
    let mut shown = Vec::new();
    for g in &doc.groups {
        shown.extend(
            unpinned
                .iter()
                .filter(|(_, t)| !t.is_draft() && doc.membership.get(&nav_key(&t.server, &t.id)).map(String::as_str) == Some(g.id.as_str()))
                .map(|(i, _)| *i),
        );
    }
    shown.extend(
        unpinned
            .iter()
            .filter(|(_, t)| t.is_draft() || !doc.membership.get(&nav_key(&t.server, &t.id)).is_some_and(|gid| group_ids.contains(gid.as_str())))
            .map(|(i, _)| *i),
    );
    shown
}

/// Ordered horizontal tab indices + divider breaks for New navigation top-tabs mode.
pub fn horizontal_strip_indices(s: &App, p: &Pal) -> (Vec<usize>, tab_strip::Sections) {
    let doc = &super::state(s).groups.doc;
    let group_ids: HashSet<&str> = doc.groups.iter().map(|g| g.id.as_str()).collect();
    let unpinned: Vec<(usize, &Tab)> = s
        .tabs
        .iter()
        .enumerate()
        .filter(|(_, t)| s.tab_in_strip(t) && !pins::holds(s, t))
        .collect();
    let mut shown = Vec::new();
    let mut sections = tab_strip::Sections::default();
    for g in &doc.groups {
        let members: Vec<usize> = unpinned
            .iter()
            .filter(|(_, t)| !t.is_draft() && doc.membership.get(&nav_key(&t.server, &t.id)).map(String::as_str) == Some(g.id.as_str()))
            .map(|(i, _)| *i)
            .collect();
        if members.is_empty() {
            continue;
        }
        if !shown.is_empty() {
            let dot = el().key("nav-top-group-dot").size(6.0, 6.0).radius(3.0).fill(groups::swatch_color(p, g.color));
            sections.breaks.push(rune_kit::shell::TabBreak::new(format!("nav-top-grp-{}", g.id), shown.len(), dot, 10.0));
        }
        shown.extend(members);
    }
    let rest: Vec<usize> = unpinned
        .iter()
        .filter(|(_, t)| {
            t.is_draft()
                || !doc
                    .membership
                    .get(&nav_key(&t.server, &t.id))
                    .is_some_and(|gid| group_ids.contains(gid.as_str()))
        })
        .map(|(i, _)| *i)
        .collect();
    if !shown.is_empty() && !rest.is_empty() {
        let line = el().key("nav-top-rest-divider").size(1.0, 16.0).fill(p.border_muted).a11y_hidden();
        sections.breaks.push(rune_kit::shell::TabBreak::new("nav-top-rest".to_owned(), shown.len(), line, 1.0));
    }
    shown.extend(rest);
    (shown, sections)
}
