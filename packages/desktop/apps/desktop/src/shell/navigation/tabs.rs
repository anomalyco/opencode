//! New navigation Tabs mode (side and top tabs with pins and manual groups from
//! `navigation.groups`, `packages/app/src/shell/navigation/tabs.tsx`, `opencode#67793`).

use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use rune::{Color, El, TextStyle, Tx, col, el, icon, oklch, oklcha, row, spacer, text};
use rune_theme_opencode::icons as ic;
use rustc_hash::FxHashSet;

use super::groups::{self, GroupsDoc};
use crate::tabs::{Tab, pins};
use crate::tabs::pins::PinColor;
use crate::view::sidebar::pinned_area;
use crate::view::tab_strip;
use crate::App;

const GROUP_HEAD: TextStyle = TextStyle::new(12.0, 500.0).lh(16.0);

const STRIP_KEY: &str = "nav-tabs-list";
const VERTICAL_GAP: f32 = 3.0;
const GROUP_HDR_H: f32 = 24.0;
const GROUP_GAP_TOP: f32 = 5.0;
// Production includes the strip's bottom fade padding after an expanded group.
const REST_GAP_H: f32 = 2.0;
const REST_GAP_EXPANDED_H: f32 = 18.0;

struct StripLayout<'a> {
    row_h: f32,
    gap: f32,
    rails: &'a [(f32, f32)],
    break_room: f32,
    tab_ys: &'a [f32],
    header_anchors: &'a [(&'a str, f32)],
}

/// Each tab's manual group id (`None` for drafts and unassigned tabs), resolved once per pass
/// through one reused `nav_key` buffer instead of one `String` per tab per group.
fn member_gids<'t, 'd>(doc: &'d GroupsDoc, tabs: impl Iterator<Item = &'t Tab>) -> Vec<Option<&'d str>> {
    let mut key = String::new();
    tabs.map(|t| if t.is_draft() { None } else { doc.membership.get(groups::nav_key_in(&mut key, &t.server, &t.id)).map(String::as_str) })
        .collect()
}

/// Whether manual group ordering/collapse rules apply in this window.
pub(crate) fn order_enabled(s: &App) -> bool {
    s.settings.new_navigation.enabled
}

/// Whether the active surface renders the Tabs-mode group order (side or top tabs).
pub(crate) fn displayed_order_applies(s: &App) -> bool {
    order_enabled(s) && s.nav_surface() == crate::tabs::actions::NavSurface::Tabs
}

struct GroupView<'a> {
    group: &'a groups::NavGroup,
    /// All unpinned in-strip members, in raw `s.tabs` order (used for group existence and
    /// hidden-draft accounting).
    members: Vec<usize>,
    /// Members displayed for this group: every member when open; only the selected member when
    /// collapsed and New navigation is enabled. Empty for a collapsed group otherwise.
    shown: Vec<usize>,
    collapsed: bool,
}

impl GroupView<'_> {
    fn side_indices(&self, enabled: bool) -> &[usize] {
        if enabled {
            &self.shown
        } else if self.collapsed {
            &[]
        } else {
            &self.members
        }
    }

    fn top_indices(&self, enabled: bool) -> &[usize] {
        if enabled { &self.shown } else { &self.members }
    }
}

struct TabLayout<'a> {
    groups: Vec<GroupView<'a>>,
    ungrouped: Vec<usize>,
}

/// One displayed layout for side tabs, top tabs, visible-UIDS navigation, close menus and
/// successor selection: unpinned tabs are grouped in `GroupsDoc.groups` order (raw `s.tabs`
/// order inside each group), then ungrouped tabs in raw order. Pins stay ahead of this list in
/// `pins::visible_uids` and keep their own Rune order.
fn tab_layout(s: &App) -> TabLayout<'_> {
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
    let enabled = order_enabled(s);
    let has_collapsed = enabled
        && doc
            .groups
            .iter()
            .any(|group| nav.collapsed.contains(&format!("tabgroup:{}", group.id)));
    let selected = if has_collapsed { s.current_tab_str() } else { None };
    let groups = doc
        .groups
        .iter()
        .filter_map(|group| {
            let members: Vec<usize> = unpinned
                .iter()
                .zip(&gids)
                .filter(|(_, gid)| **gid == Some(group.id.as_str()))
                .map(|((i, _), _)| *i)
                .collect();
            if members.is_empty() {
                return None;
            }
            let collapsed = nav.collapsed.contains(&format!("tabgroup:{}", group.id));
            let shown = if !collapsed {
                members.clone()
            } else if enabled {
                members
                    .iter()
                    .copied()
                    .filter(|&i| selected.is_some_and(|uid| s.tabs[i].uid_eq(uid)))
                    .collect()
            } else {
                Vec::new()
            };
            Some(GroupView { group, members, shown, collapsed })
        })
        .collect();
    let ungrouped = unpinned
        .iter()
        .zip(&gids)
        .filter(|(_, gid)| !gid.is_some_and(|gid| group_ids.contains(gid)))
        .map(|((i, _), _)| *i)
        .collect();
    TabLayout { groups, ungrouped }
}

/// Visible tab UIDs in exact rendered order (pins, then manual groups' tabs, then ungrouped tabs).
/// A collapsed group keeps its selected member visible when New navigation is enabled.
pub fn visible_uids(s: &App) -> Vec<String> {
    let mut out = pins::visible_uids(s);
    let enabled = order_enabled(s);
    let layout = tab_layout(s);
    let extra: Vec<&str> = {
        let mut seen: FxHashSet<&str> = out.iter().map(String::as_str).collect();
        let mut added: Vec<&str> = Vec::with_capacity(s.tabs.len());
        for gv in &layout.groups {
            if gv.collapsed && !enabled {
                continue;
            }
            let indices = if enabled { &gv.shown } else { &gv.members };
            for &i in indices {
                let uid = s.tabs[i].uid_str();
                if seen.insert(uid) {
                    added.push(uid);
                }
            }
        }
        for &i in &layout.ungrouped {
            let uid = s.tabs[i].uid_str();
            if seen.insert(uid) {
                added.push(uid);
            }
        }
        added
    };
    out.reserve(extra.len());
    out.extend(extra.into_iter().map(str::to_owned));
    out
}

/// Open tabs in the displayed Tabs-mode order (pins first in Rune pin order, then the displayed
/// manual-group/ungrouped sequence). Pinned sessions without an open tab are skipped. Outside
/// Tabs mode (or with New navigation off) this keeps the raw visible tab order.
pub(crate) fn displayed_open_uids(s: &App) -> Vec<String> {
    if !displayed_order_applies(s) {
        return s.tabs.iter().filter(|t| s.tab_in_strip(t)).map(Tab::uid).collect();
    }
    visible_uids(s)
        .into_iter()
        .filter(|uid| s.tabs.iter().any(|t| t.uid_eq(uid.as_str())))
        .collect()
}

/// Tabs shown by the Tabs-mode strip in displayed order. Pinned tabs live in the pinned area and
/// stay excluded here so strip close commands keep their pin protection. Narrow windows and
/// disabled New navigation keep the previous raw tab order.
pub(crate) fn displayed_strip_tabs(s: &App) -> Vec<&Tab> {
    if !displayed_order_applies(s) {
        if s.narrow() {
            return s.tabs.iter().collect();
        }
        return s.tabs.iter().filter(|t| !pins::holds(s, t)).collect();
    }
    displayed_open_uids(s)
        .into_iter()
        .filter_map(|uid| {
            let tab = s.tabs.iter().find(|t| t.uid_eq(uid.as_str()))?;
            (!pins::holds(s, tab)).then_some(tab)
        })
        .collect()
}

const SIDE_HEADER_H: f32 = 26.0;
const SIDE_HEAD: TextStyle = TextStyle::new(13.0, 500.0).lh(16.0);
const CHIP: TextStyle = GROUP_HEAD.tracking(-0.04);

/// Both orientations share the disclosure state, menu and keyboard focus return target.
fn disclosure(p: &Pal, gv: &GroupView<'_>, hidden_draft: bool) -> El {
    let g = gv.group;
    let sec_id = format!("tabgroup:{}", g.id);
    let gid = g.id.clone();
    let rename_id = gid.clone();
    let menu_id = gid.clone();
    let button = row()
        .key(format!("nav-tabgrp-hdr-{gid}"))
        .role("button")
        .focusable(true)
        .press_on_return()
        .label(g.name.clone())
        .expanded(!gv.collapsed)
        .center_y()
        .radius(6.0)
        .focus_inset(p)
        .on_press(move |s: &mut App, tx: &mut Tx| {
            tx.instant();
            let collapsed = &mut super::state_mut(s).collapsed;
            if !collapsed.remove(&sec_id) {
                collapsed.insert(sec_id.clone());
            }
        })
        .on_key(move |s: &mut App, ev, tx| groups::header_key(s, &gid, ev, tx))
        .on_double_press(move |s: &mut App, tx: &mut Tx| groups::start_rename(s, &rename_id, tx))
        .on_secondary_press(move |s: &mut App, press, tx| groups::open_group_options(s, &menu_id, press.into(), tx));
    if hidden_draft { button.description_static(t!("rune.sidebar.unsentDraft")) } else { button }
}

fn side_header(s: &App, p: &Pal, gv: &GroupView<'_>) -> El {
    let g = gv.group;
    let marker = el().size(16.0, 16.0).center().child(pinned_area::group_square(g.color, p.dark));
    let header = if let Some(field) = groups::editing(s, &g.id) {
        row().key(format!("nav-tabgrp-hdr-{}", g.id)).center_y().gap(8.0)
            .child(marker)
            .child(groups::rename_field(p, field, SIDE_HEAD))
    } else {
        let draft = gv.collapsed && crate::view::sidebar::pins::any_hidden_tab_draft(s, &gv.members);
        disclosure(p, gv, draft)
            .hover_group_focus()
            .gap(4.0)
            .child(marker)
            .child(text(g.name.clone()).font(SIDE_HEAD).ml(4.0).color(p.faint).group_color(p.text)
                .shrink().min_w(0.0).truncate().dir(rune::Direction::Auto))
            .child(icon(&ic::FILL_TRIANGLE_DOWN, 16.0).color(p.icon_muted)
                .icon_rotation(if gv.collapsed { -std::f32::consts::FRAC_PI_2 } else { 0.0 })
                .mirror_in_rtl())
            .child(spacer())
            .children(draft.then(|| crate::view::sidebar::pins::draft_mark(p)))
    };
    header.w_full().h(SIDE_HEADER_H).pr(2.0)
}

// Electron tab-groups.css: the pill and rail have distinct light/dark chroma per hue.
struct ChipColors {
    bg: Color,
    ink: Color,
    border: Color,
    rail: Color,
}

fn chip_colors(color: PinColor, dark: bool) -> ChipColors {
    let (h, bg_dark, ink_dark, bg_light, ink_light) = match color {
        PinColor::Blue => (254.0, 0.056, 0.068, 0.032, 0.105),
        PinColor::Cyan => (206.0, 0.046, 0.060, 0.028, 0.092),
        PinColor::Green => (158.0, 0.044, 0.058, 0.028, 0.095),
        PinColor::Orange => (56.0, 0.045, 0.062, 0.030, 0.100),
        PinColor::Purple => (292.0, 0.056, 0.068, 0.032, 0.105),
        PinColor::Pink => (350.0, 0.050, 0.064, 0.030, 0.102),
        PinColor::Gray if dark => return ChipColors {
            bg: oklch(0.248, 0.006, 260.0), ink: oklch(0.855, 0.008, 260.0),
            border: oklcha(0.35, 0.008, 260.0, 0.5), rail: oklcha(0.64, 0.010, 260.0, 0.78),
        },
        PinColor::Gray => return ChipColors {
            bg: oklch(0.942, 0.004, 260.0), ink: oklch(0.39, 0.008, 260.0),
            border: oklcha(0.865, 0.006, 260.0, 0.72), rail: oklcha(0.54, 0.010, 260.0, 0.78),
        },
    };
    if dark {
        ChipColors {
            bg: oklch(0.252, bg_dark, h), ink: oklch(0.875, ink_dark, h),
            border: oklcha(0.36, bg_dark * 1.3, h, 0.5), rail: oklcha(0.65, ink_dark * 1.45, h, 0.78),
        }
    } else {
        ChipColors {
            bg: oklch(0.942, bg_light, h), ink: oklch(0.39, ink_light, h),
            border: oklcha(0.865, bg_light * 1.55, h, 0.72), rail: oklcha(0.55, ink_light, h, 0.78),
        }
    }
}

fn top_group(s: &App, p: &Pal, gv: &GroupView<'_>, sections: &mut tab_strip::Sections, before: usize) {
    let g = gv.group;
    let colors = chip_colors(g.color, p.dark);
    let (header, width) = if let Some(field) = groups::editing(s, &g.id) {
        (row().key(format!("nav-tabgrp-hdr-{}", g.id)).center_y().child(groups::rename_field(p, field, GROUP_HEAD)), 144.0)
    } else {
        let draft = gv.collapsed && crate::view::sidebar::pins::any_hidden_tab_draft(s, &gv.members);
        let count = gv.collapsed.then(|| gv.members.len().to_string());
        let measure = |label: &str| rune::text::measure(label, &[], CHIP, None).0.ceil();
        let width = measure(&g.name).clamp(12.0, 144.0) + 15.0
            + count.as_deref().map_or(0.0, |n| measure(n) + 5.0)
            + if draft { 17.0 } else { 0.0 };
        let pill = row().w_full().h(20.0).center_y().gap(5.0).px(7.5).radius(5.0)
            .fill(colors.bg).box_shadow(Pal::ring_in(colors.border))
            .child(text(g.name.clone()).font(CHIP).color(colors.ink).shrink().min_w(0.0).truncate().dir(rune::Direction::Auto))
            .children(count.map(|n| text(n).font(CHIP).color(colors.ink).opacity(0.7)))
            .children(draft.then(|| crate::view::sidebar::pins::draft_mark(p)));
        (disclosure(p, gv, draft).child(pill), width)
    };
    let end = if gv.shown.is_empty() { 2.0 } else { -3.0 };
    let header = header.w(width).h(28.0)
        .child(el().pin(Some(2.0), None, Some(end), Some(0.0)).h(2.0).radius(1.0).fill(colors.rail).a11y_hidden());
    sections.push_break(format!("nav-top-grp-{}", g.id), before, header, width);
    sections.rails.extend((0..gv.shown.len()).map(|i| (colors.rail, i + 1 == gv.shown.len())));
}

/// Side tabs with pinned area, manual groups, and ungrouped open tabs.
pub fn vertical(s: &App, p: &Pal) -> El {
    let layout = tab_layout(s);
    let enabled = order_enabled(s);
    let doc = &super::state(s).groups.doc;

    let mut body = col().key("nav-tabs-side").w_full().gap(if enabled { 3.0 } else { 8.0 });
    if let Some(pinned) = pinned_area::vertical(s, p, true) {
        body = body.child(pinned);
    }
    let row_h = opencode_ui::palette::kit(p).text_size(28.0);
    // One strip owns the drag gesture. Its slots, anchors and drag lanes use the same pitch.
    let grouped = enabled && !layout.groups.is_empty();
    let gap = if grouped { 2.0 } else { VERTICAL_GAP };
    let pitch = row_h + gap;
    let mut shown = Vec::new();
    let mut tab_ys = Vec::new();
    let mut header_anchors = Vec::new();
    let mut rails = Vec::new();
    let mut sections = tab_strip::Sections::default();
    let mut break_room = 0.0f32;
    for gv in &layout.groups {
        let g = gv.group;
        let indices = gv.side_indices(enabled);
        let sec_id = format!("tabgroup:{}", g.id);
        let collapsed = gv.collapsed;
        let first = sections.breaks.is_empty() && shown.is_empty();
        let top_gap = if first { 0.0 } else { GROUP_GAP_TOP };
        // The strip adds a full gap after each break. Leave 1 pt before the first member.
        let trim = if enabled && !indices.is_empty() { gap - 1.0 } else { 0.0 };
        let hdr_len = top_gap + if enabled { SIDE_HEADER_H - trim } else { GROUP_HDR_H };
        let hdr_row_key = ["nav-tabgrp-hdr-row-", g.id.as_str()].concat();
        let hdr = if enabled {
            side_header(s, p, gv).mt(top_gap).mb(-trim)
        } else if let Some(field) = groups::editing(s, &g.id) {
            let chevron = icon(&ic::CHEVRON_DOWN, 12.0)
                .color(p.icon_muted)
                .icon_rotation(if collapsed { -std::f32::consts::FRAC_PI_2 } else { 0.0 })
                .mirror_in_rtl();
            let dot = el().size(8.0, 8.0).radius(4.0).fill(groups::swatch_color(p, g.color));
            row()
                .key(hdr_row_key)
                .w_full()
                .h(GROUP_HDR_H)
                .mt(top_gap)
                .px(8.0)
                .gap(6.0)
                .center_y()
                .radius(4.0)
                .child(chevron)
                .child(dot)
                .child(groups::rename_field(p, field, GROUP_HEAD))
        } else {
            let hidden_draft = collapsed && crate::view::sidebar::pins::any_hidden_tab_draft(s, &gv.members);
            let hdr_ver = {
                use std::hash::{DefaultHasher, Hash, Hasher};
                let mut h = DefaultHasher::new();
                (
                    (p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::readability::stamp()),
                    opencode_i18n::locale().id(),
                    opencode_ui::scroller::device_scale().to_bits(),
                    (g.id.as_str(), g.name.as_str(), g.color, collapsed, hidden_draft, first),
                )
                    .hash(&mut h);
                h.finish()
            };
            rune::memo(hdr_row_key.as_str(), hdr_ver, || {
                let chevron = icon(&ic::CHEVRON_DOWN, 12.0)
                    .color(p.icon_muted)
                    .icon_rotation(if collapsed { -std::f32::consts::FRAC_PI_2 } else { 0.0 })
                    .mirror_in_rtl();
                let dot = el().size(8.0, 8.0).radius(4.0).fill(groups::swatch_color(p, g.color));
                let gid = g.id.clone();
                let rename_id = g.id.clone();
                let header_row = row()
                    .key(hdr_row_key.clone())
                    .role("button")
                    .label(g.name.clone())
                    .expanded(!collapsed)
                    .w_full()
                    .h(GROUP_HDR_H)
                    .mt(top_gap)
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
        // In the experiment the real button owns nav-tabgrp-hdr-{gid} for focus return
        // and Shift+F10. Never shadow it with the production scroll anchor.
        if !enabled {
            let hdr_y = shown.len() as f32 * pitch + break_room + top_gap;
            header_anchors.push((g.id.as_str(), hdr_y));
        }
        sections.push_break(["nav-tabgrp-", g.id.as_str()].concat(), shown.len(), hdr, hdr_len);
        break_room += hdr_len + gap;
        if !indices.is_empty() {
            let base_y = shown.len() as f32 * pitch + break_room;
            if enabled {
                let height = indices.len() as f32 * pitch - gap;
                rails.push((base_y + 3.0, height - 8.0));
            }
            tab_ys.extend((0..indices.len()).map(|k| base_y + k as f32 * pitch));
            shown.extend_from_slice(indices);
        }
    }
    let ungrouped = layout.ungrouped;
    if !ungrouped.is_empty() {
        if !sections.breaks.is_empty() {
            let height = if enabled {
                1.0
            } else if layout.groups.last().is_some_and(|group| !group.collapsed) {
                REST_GAP_EXPANDED_H
            } else {
                REST_GAP_H
            };
            let barrier = el().key("nav-tabs-rest-gap").w_full().h(height).a11y_hidden();
            sections.push_break("nav-tabs-rest", shown.len(), barrier, height);
            break_room += height + gap;
        }
        let base_y = shown.len() as f32 * pitch + break_room;
        tab_ys.extend((0..ungrouped.len()).map(|k| base_y + k as f32 * pitch));
        shown.extend(ungrouped);
    }
    if !shown.is_empty() || !sections.breaks.is_empty() {
        let layout = StripLayout { row_h, gap, rails: &rails, break_room, tab_ys: &tab_ys, header_anchors: &header_anchors };
        // Keep the production strip memo separate from the experiment's fade and spacing.
        let key = if enabled { "nav-side-tabs" } else { STRIP_KEY };
        if enabled {
            sections.side_gap = Some(gap);
        }
        body = body.child(sized_strip(s, p, key, &shown, sections, &layout));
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

/// Wraps a vertical `grouped_strip` in a height matching its rows and breaks.
/// Vertical `TabStrip` nests its rows inside a `grow(1.0).min_h(0.0).scroll(...)` viewport, which
/// collapses to 0 pt inside an outer auto-height scroll container (`nav-tabs-scroll`) unless its
/// parent supplies an explicit height (matching `pinned_area::side_tabs`).
fn sized_strip(
    s: &App,
    p: &Pal,
    key: &str,
    indices: &[usize],
    sections: tab_strip::Sections,
    layout: &StripLayout<'_>,
) -> El {
    let pitch = layout.row_h + layout.gap;
    let height = (indices.len() as f32 * pitch + layout.break_room - layout.gap).max(0.0);
    let h = if order_enabled(s) {
        height
    } else {
        let list_key = [key, "-list"].concat();
        let fallback = height + 16.0;
        rune::memo::layout_with(&list_key, |r| r[3])
            .filter(|&h| h > 0.0)
            .map_or(fallback, |h| h.max(fallback))
    };
    // Out-of-flow header and per-tab scroll anchors directly inside `{key}-box` so `nav-tabs-scroll`
    // can reveal exact headings and rows even in groups taller than the viewport (the real headers
    // and `t-{uid}` slots live inside `TabStrip`'s nested scroll viewport).
    let mut box_el = col()
        .key([key, "-box"].concat())
        .w_full()
        .h(h)
        .child(tab_strip::grouped_strip(s, p, key, indices, sections));
    for &(y, height) in layout.rails {
        box_el = box_el.child(
            el().pin(Some(7.5), Some(y), None, None).w(1.0).h(height).fill(p.q.border_strong).a11y_hidden(),
        );
    }
    for &(gid, y) in layout.header_anchors {
        box_el = box_el.child(
            el().key(["nav-tabgrp-hdr-", gid].concat())
                .pin(Some(0.0), Some(y), None, None)
                .size(0.0, GROUP_HDR_H)
                .a11y_hidden(),
        );
    }
    for (&idx, &y) in indices.iter().zip(layout.tab_ys) {
        if let Some(tab) = s.tabs.get(idx) {
            box_el = box_el.child(
                el().key(["nav-tab-anchor-", tab.uid_str()].concat())
                    .pin(Some(0.0), Some(y), None, None)
                    .size(0.0, layout.row_h)
                    .a11y_hidden(),
            );
        }
    }
    box_el
}

/// Ordered horizontal tabs with group headers or production dividers.
pub fn horizontal_strip_indices(s: &App, p: &Pal) -> (Vec<usize>, tab_strip::Sections) {
    let layout = tab_layout(s);
    let enabled = order_enabled(s);
    let mut shown = Vec::new();
    let mut sections = tab_strip::Sections::default();
    for gv in &layout.groups {
        let g = gv.group;
        let members = gv.top_indices(enabled);
        // A break may precede the first tab, share a boundary or follow the last tab.
        if enabled {
            top_group(s, p, gv, &mut sections, shown.len());
        } else if members.is_empty() {
            continue;
        } else if !shown.is_empty() {
            let dot = el().key("nav-top-group-dot").size(6.0, 6.0).radius(3.0).fill(groups::swatch_color(p, g.color));
            sections.push_break(format!("nav-top-grp-{}", g.id), shown.len(), dot, 10.0);
        }
        shown.extend_from_slice(members);
    }
    if !shown.is_empty() && !layout.ungrouped.is_empty() {
        let line = el().key("nav-top-rest-divider").size(1.0, 16.0).fill(p.border_muted).a11y_hidden();
        sections.push_break("nav-top-rest", shown.len(), line, 1.0);
    }
    shown.extend_from_slice(&layout.ungrouped);
    (shown, sections)
}
