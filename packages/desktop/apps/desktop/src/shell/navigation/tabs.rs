//! New navigation Tabs mode (side and top tabs with pins and manual groups from
//! `navigation.groups`, `packages/app/src/shell/navigation/tabs.tsx`, `opencode#67793`).

use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use rune::{El, TextStyle, Tx, col, el, icon, row, spacer, text};
use rune_theme_opencode::icons as ic;
use rustc_hash::FxHashSet;

use super::groups::{self, GroupsDoc};
use crate::tabs::{Tab, pins};
use crate::view::sidebar::pinned_area;
use crate::view::tab_strip;
use crate::App;

const GROUP_HEAD: TextStyle = TextStyle::new(12.0, 500.0).lh(16.0);

/// Each tab's manual group id (`None` for drafts and unassigned tabs), resolved once per pass
/// through one reused `nav_key` buffer instead of one `String` per tab per group.
fn member_gids<'t, 'd>(doc: &'d GroupsDoc, tabs: impl Iterator<Item = &'t Tab>) -> Vec<Option<&'d str>> {
    let mut key = String::new();
    tabs.map(|t| if t.is_draft() { None } else { doc.membership.get(groups::nav_key_in(&mut key, &t.server, &t.id)).map(String::as_str) })
        .collect()
}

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
    let group_ids: FxHashSet<&str> = doc.groups.iter().map(|g| g.id.as_str()).collect();
    let gids = member_gids(doc, unpinned.iter().copied());
    let extra: Vec<&str> = {
        let mut seen: FxHashSet<&str> = out.iter().map(String::as_str).collect();
        seen.reserve(unpinned.len());
        let mut added: Vec<&str> = Vec::with_capacity(unpinned.len());
        for g in &doc.groups {
            let sec_id = format!("tabgroup:{}", g.id);
            if nav.collapsed.contains(&sec_id) {
                continue;
            }
            for (t, gid) in unpinned.iter().zip(&gids) {
                if *gid == Some(g.id.as_str()) {
                    let uid = t.uid_str();
                    if seen.insert(uid) {
                        added.push(uid);
                    }
                }
            }
        }
        for (t, gid) in unpinned.iter().zip(&gids) {
            let grouped = gid.is_some_and(|gid| group_ids.contains(gid));
            if !grouped {
                let uid = t.uid_str();
                if seen.insert(uid) {
                    added.push(uid);
                }
            }
        }
        added
    };
    out.reserve(extra.len());
    out.extend(extra.into_iter().map(str::to_owned));
    out
}

/// Side tabs with pinned area, manual groups, and ungrouped open tabs.
pub fn vertical(s: &App, p: &Pal) -> El {
    let nav = super::state(s);
    let doc = &nav.groups.doc;
    let group_ids: FxHashSet<&str> = doc.groups.iter().map(|g| g.id.as_str()).collect();
    let unpinned: Vec<(usize, &Tab)> = s
        .tabs
        .iter()
        .enumerate()
        .filter(|(_, t)| s.tab_in_strip(t) && !pins::holds(s, t))
        .collect();
    let gids = member_gids(doc, unpinned.iter().map(|&(_, t)| t));

    let mut body = col().key("nav-tabs-side").w_full().gap(8.0);
    if let Some(pinned) = pinned_area::vertical(s, p, true) {
        body = body.child(pinned);
    }
    for g in &doc.groups {
        let indices: Vec<usize> = unpinned
            .iter()
            .zip(&gids)
            .filter(|(_, gid)| **gid == Some(g.id.as_str()))
            .map(|((i, _), _)| *i)
            .collect();
        if indices.is_empty() {
            continue;
        }
        let sec_id = format!("tabgroup:{}", g.id);
        let collapsed = nav.collapsed.contains(&sec_id);
        let hdr_key = ["nav-tabgrp-hdr-", g.id.as_str()].concat();
        let hdr = if let Some(field) = groups::editing(s, &g.id) {
            let chevron = icon(&ic::CHEVRON_DOWN, 12.0)
                .color(p.icon_muted)
                .icon_rotation(if collapsed { -std::f32::consts::FRAC_PI_2 } else { 0.0 })
                .mirror_in_rtl();
            let dot = el().size(8.0, 8.0).radius(4.0).fill(groups::swatch_color(p, g.color));
            row()
                .key(hdr_key)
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
            let hidden_draft = collapsed && crate::view::sidebar::pins::any_hidden_tab_draft(s, &indices);
            let hdr_ver = {
                use std::hash::{DefaultHasher, Hash, Hasher};
                let mut h = DefaultHasher::new();
                (
                    (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
                    opencode_i18n::locale().id(),
                    opencode_ui::scroller::device_scale().to_bits(),
                    (g.id.as_str(), g.name.as_str(), g.color, collapsed, hidden_draft),
                )
                    .hash(&mut h);
                h.finish()
            };
            rune::memo(hdr_key.as_str(), hdr_ver, || {
                let chevron = icon(&ic::CHEVRON_DOWN, 12.0)
                    .color(p.icon_muted)
                    .icon_rotation(if collapsed { -std::f32::consts::FRAC_PI_2 } else { 0.0 })
                    .mirror_in_rtl();
                let dot = el().size(8.0, 8.0).radius(4.0).fill(groups::swatch_color(p, g.color));
                let gid = g.id.clone();
                let rename_id = g.id.clone();
                let header_row = row()
                    .key(hdr_key.clone())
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
                    .on_press(move |s: &mut App, tx: &mut Tx| {
                        tx.instant();
                        let c = &mut super::state_mut(s).collapsed;
                        if !c.remove(&sec_id) {
                            c.insert(sec_id.clone());
                        }
                    })
                    .on_double_press(move |s: &mut App, tx: &mut Tx| {
                        groups::start_rename(s, &rename_id, tx);
                    })
                    .on_secondary_press(move |s: &mut App, press, tx| {
                        groups::open_group_options(s, &gid, press.into(), tx);
                    })
                    .child(chevron)
                    .child(dot)
                    .child(text(g.name.clone()).font(GROUP_HEAD).color(p.muted).truncate())
                    .child(spacer())
                    .children(hidden_draft.then(|| crate::view::sidebar::pins::draft_mark(p)));
                if hidden_draft { header_row.description_static(t!("rune.sidebar.unsentDraft")) } else { header_row }
            })
        };
        let mut block = col().key(["nav-tabgrp-", g.id.as_str()].concat()).w_full().gap(2.0).child(hdr);
        if !collapsed {
            block = block.child(sized_strip(s, p, &["nav-tabgrp-strip-", g.id.as_str()].concat(), &indices));
        }
        body = body.child(block);
    }
    let ungrouped: Vec<usize> = unpinned
        .iter()
        .zip(&gids)
        .filter(|(_, gid)| !gid.is_some_and(|gid| group_ids.contains(gid)))
        .map(|((i, _), _)| *i)
        .collect();
    if !ungrouped.is_empty() {
        body = body.child(sized_strip(s, p, "nav-tabs-ungrouped", &ungrouped));
    } else if doc.groups.is_empty() && pins::visible_items(s).is_empty() && !(s.live() && crate::launch::waiting(s)) {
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
    // 28 pt scaled row + 3 pt vertical gap between rows + 16 pt default bottom scroll-fade padding.
    let row_h = opencode_ui::palette::kit(p).text_size(28.0);
    let pitch = row_h + 3.0;
    let fallback = (indices.len() as f32 * pitch - 3.0).max(0.0) + 16.0;
    let h = rune::memo::layout_with(&list_key, |r| r[3])
        .filter(|&h| h > 0.0)
        .map_or(fallback, |h| h.max(fallback));
    // Out-of-flow per-tab scroll anchors directly inside `{key}-box` so `nav-tabs-scroll` can
    // reveal an exact tab row even in groups taller than the viewport (the real `t-{uid}` lives
    // inside `TabStrip`'s nested scroll viewport).
    let mut box_el = col()
        .key(format!("{key}-box"))
        .w_full()
        .h(h)
        .child(tab_strip::section_strip(s, p, key, indices, false));
    for (pos, &idx) in indices.iter().enumerate() {
        if let Some(tab) = s.tabs.get(idx) {
            box_el = box_el.child(
                el().key(["nav-tab-anchor-", tab.uid_str()].concat())
                    .pin(Some(0.0), Some(pos as f32 * pitch), None, None)
                    .size(0.0, row_h)
                    .a11y_hidden(),
            );
        }
    }
    box_el
}

/// Ordered horizontal tab indices + divider breaks for New navigation top-tabs mode.
pub fn horizontal_strip_indices(s: &App, p: &Pal) -> (Vec<usize>, tab_strip::Sections) {
    let doc = &super::state(s).groups.doc;
    let group_ids: FxHashSet<&str> = doc.groups.iter().map(|g| g.id.as_str()).collect();
    let unpinned: Vec<(usize, &Tab)> = s
        .tabs
        .iter()
        .enumerate()
        .filter(|(_, t)| s.tab_in_strip(t) && !pins::holds(s, t))
        .collect();
    let gids = member_gids(doc, unpinned.iter().map(|&(_, t)| t));
    let mut shown = Vec::new();
    let mut sections = tab_strip::Sections::default();
    for g in &doc.groups {
        let members: Vec<usize> = unpinned
            .iter()
            .zip(&gids)
            .filter(|(_, gid)| **gid == Some(g.id.as_str()))
            .map(|((i, _), _)| *i)
            .collect();
        if members.is_empty() {
            continue;
        }
        if !shown.is_empty() {
            let dot = el().key("nav-top-group-dot").size(6.0, 6.0).radius(3.0).fill(groups::swatch_color(p, g.color));
            sections.push_break(format!("nav-top-grp-{}", g.id), shown.len(), dot, 10.0);
        }
        shown.extend(members);
    }
    let rest: Vec<usize> = unpinned
        .iter()
        .zip(&gids)
        .filter(|(_, gid)| !gid.is_some_and(|gid| group_ids.contains(gid)))
        .map(|((i, _), _)| *i)
        .collect();
    if !shown.is_empty() && !rest.is_empty() {
        let line = el().key("nav-top-rest-divider").size(1.0, 16.0).fill(p.border_muted).a11y_hidden();
        sections.push_break("nav-top-rest", shown.len(), line, 1.0);
    }
    shown.extend(rest);
    (shown, sections)
}
