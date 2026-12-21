//! Non-generic geometry, placement, row-building, and surface assembly helpers outlined from
//! [`super`].

use crate::palette::Pal;
use crate::popover::{self, MENU, Opt};
use crate::virtual_key::{format_index_key, with_prefixed_key};
use rune::{Align, El, PopupAnchor, Side, TextStyle, col, el, icon, row, text};

use super::super::menu::{Entry, Glyph, Indicator, Item, Menu, Sub, hug_width, row_key};
use super::super::rows::{self, CHEVRON, detail_row, diff_note};
use super::super::search::SEARCH_H;
use super::super::{CONTEXT_MIN_W, GAP, GROUP, GROUP_H, PRESS_ON_DOWN, SubOpen, submenu};
use super::takes_focus;

/// Looks up a bundled desktop "Open in …" app mark; gated off `wasm32` (where desktop app
/// launchers are unavailable) so `--gc-sections` drops `rune_theme_opencode::app_icons` (~75 KB).
#[cfg(not(target_arch = "wasm32"))]
fn named_app_icon(id: &str, dark: bool) -> Option<&'static rune::Icon> {
    rune_theme_opencode::app_icons::named(id, dark)
}

#[cfg(target_arch = "wasm32")]
fn named_app_icon(_id: &str, _dark: bool) -> Option<&'static rune::Icon> {
    None
}

#[inline(never)]
fn menu_at_ref<'a>(root: &'a Menu, subs: &[SubOpen], level: usize) -> Option<&'a Menu> {
    subs.get(..level)?
        .iter()
        .try_fold(root, |m, o| m.sub_at(o.at))
}

fn entry_id(entry: &Entry) -> Option<&str> {
    match entry {
        Entry::Item(i) => Some(i.id.as_str()),
        Entry::Sub(sub) => Some(sub.id.as_str()),
        Entry::Separator | Entry::Group(_) => None,
    }
}

fn row_layout(id: &str) -> Option<[f32; 4]> {
    // Matches `super::super::menu::row_key` (`"popup-item-{id}"`) without allocating.
    with_prefixed_key("popup-item-", id, rune::memo::layout)
}

#[inline(never)]
pub(super) fn collect_layout_geometry(
    root: &Menu,
    subs: &[SubOpen],
    rows: &mut Vec<(String, [f32; 4])>,
    targets: &mut Vec<submenu::Target>,
) {
    rows.clear();
    targets.clear();
    for (level, o) in subs.iter().enumerate() {
        let Some(menu) = menu_at_ref(root, subs, level) else {
            break;
        };
        let (Some(trigger), Some(sub)) = (
            menu.entries
                .get(o.at)
                .and_then(entry_id)
                .and_then(row_layout),
            menu_at_ref(root, subs, level + 1),
        ) else {
            break;
        };
        let mut rects = sub
            .entries
            .iter()
            .filter_map(|e| entry_id(e).and_then(row_layout));
        let Some(first) = rects.next() else { break };
        let (left, right, top, bottom) = rects.fold(
            (first[0], first[0] + first[2], first[1], first[1] + first[3]),
            |(l, r, t, b), x| {
                (
                    l.min(x[0]),
                    r.max(x[0] + x[2]),
                    t.min(x[1]),
                    b.max(x[1] + x[3]),
                )
            },
        );
        let opens_right = left >= trigger[0];
        targets.push(submenu::Target {
            edge: if opens_right { left } else { right },
            top,
            bottom,
            right: opens_right,
        });
    }
    for level in 0..=subs.len() {
        let Some(menu) = menu_at_ref(root, subs, level) else {
            continue;
        };
        for e in &menu.entries {
            if let Entry::Item(i) = e
                && i.enabled
                && let Some(r) = row_layout(&i.id)
            {
                rows.push((i.id.clone(), r));
            }
        }
    }
}

pub(super) struct AnchorPlacement {
    pub(super) anchor: String,
    pub(super) point: Option<El>,
    pub(super) align: Align,
    pub(super) side: Side,
    pub(super) gap: f32,
    pub(super) hover_passes: bool,
}

#[inline(never)]
pub(super) fn resolve_anchor_placement(
    anchor: &PopupAnchor,
    menu: &Menu,
    over_modal: bool,
) -> AnchorPlacement {
    // Desktop's context menu is not modal (Kobalte `ContextMenu`: `body` keeps `pointer-events: auto`), so
    // what the pointer rests on beside it stays hovered: a tab keeps its close button under its own menu.
    let hover_passes =
        !over_modal && matches!(anchor, PopupAnchor::Point(..)) && !menu.pointer_trigger;
    // The pointer's spot is physical, so it stays unmirrored in a right-to-left window.
    let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
    let (anchor_key, point, align, side) = match anchor {
        PopupAnchor::Key(key) => (key.clone(), None, menu.align, menu.side),
        &PopupAnchor::Point(x, y) if menu.pointer_trigger => (
            "popup-point".to_owned(),
            Some(
                el().key("popup-point")
                    .absolute(x, y)
                    .unmirrored()
                    .size(1.0, 1.0),
            ),
            Align::Start,
            Side::Bottom,
        ),
        // Kobalte's context menu opens `right-start` of the pointer, 2 off it and shifted 2 down
        // (`gutter: 2, shift: 2`, `context-menu-root.tsx`). Floating UI's `right` is physical in a
        // right-to-left page too, and Rune swaps an anchored side there, so ask for `Left`.
        &PopupAnchor::Point(x, y) => {
            let side = if rtl { Side::Left } else { Side::Right };
            (
                "popup-point".to_owned(),
                Some(
                    el().key("popup-point")
                        .absolute(x, y + 2.0)
                        .unmirrored()
                        .size(0.0, 0.0),
                ),
                Align::Start,
                side,
            )
        }
    };
    let gap = if point.is_some() {
        GAP
    } else {
        menu.gap.unwrap_or(4.0)
    };
    AnchorPlacement {
        anchor: anchor_key,
        point,
        align,
        side,
        gap,
        hover_passes,
    }
}

#[inline(never)]
pub(super) fn apply_card_shift(menu: El, card: bool, at_point: bool) -> El {
    // `shift={-4}` is Floating UI's cross-axis offset, which it negates for a top or bottom
    // placement in a right-to-left page: the card then sits 4 past its trigger's right edge.
    let shift = if opencode_i18n::direction() == opencode_i18n::Direction::Rtl {
        4.0
    } else {
        -4.0
    };
    if card && !at_point {
        menu.offset(shift, 0.0).offset_motion(rune::Anim::INSTANT)
    } else {
        menu
    }
}

#[inline(never)]
pub(super) fn modal_shell(layer: Vec<El>) -> El {
    el().key("popup-modal")
        .role("none")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .transition(rune::Transition::none())
        .escape_band(rune::EscapeBand::POPOVER)
        .children(layer)
        .raise()
}

#[inline(never)]
pub(super) fn wrap_modal_portal(modal: El) -> Vec<El> {
    vec![
        el().key("popup-modal-portal")
            .role("none")
            .absolute(0.0, 0.0)
            .portal(crate::portal::POPOVERS, modal),
    ]
}

#[inline(never)]
pub(super) fn menu_name(level: usize, root: &str, sub: &str) -> String {
    // The first submenu keeps its keys; deeper ones number theirs.
    match level {
        0 => root.to_owned(),
        1 => sub.to_owned(),
        _ => format!("{sub}-{level}"),
    }
}

#[inline(never)]
fn build_item_opt(
    p: &Pal,
    card: bool,
    i: &Item,
    is_active: bool,
    role: &'static str,
    custom_glyph: Option<El>,
    project_badge: Option<El>,
) -> Opt {
    let o = Opt::new(row_key(&i.id), i.title.clone())
        .role(if i.radio { "menuitemradio" } else { role })
        .active(is_active)
        .checked(i.checked)
        .danger(i.danger)
        .disabled(!i.enabled)
        .medium(i.medium);
    let ink = if i.danger { p.danger } else { p.text };
    // Menu items draw Desktop's `<Icon>` at its default `size="normal"` (16 pt, `icon.tsx:59`).
    let o = match &i.glyph {
        Some(Glyph::Ink(g)) if card => o.lead(icon(g, 16.0).color(p.icon_muted)),
        Some(Glyph::Ink(g)) => o.lead(icon(g, 16.0).color(ink)),
        Some(Glyph::Weak(g)) => o.lead(
            icon(*g, 14.0)
                .color(crate::palette::token(p.dark, "icon-weak-base").unwrap_or(p.icon_faint)),
        ),
        Some(Glyph::App(id)) => match named_app_icon(id, p.dark) {
            Some(g) => o.lead(icon(g, 16.0)),
            None => o.lead(custom_glyph.unwrap_or_else(|| el().size(16.0, 16.0))),
        },
        Some(Glyph::Slot(g)) => o.lead(
            row()
                .size(16.0, 16.0)
                .center()
                .child(icon(*g, 16.0).color(p.icon_muted)),
        ),
        Some(Glyph::Status(ind)) => {
            let mark = custom_glyph.unwrap_or_else(|| rows::status_mark(p, *ind));
            o.lead(row().size(16.0, 16.0).center().child(mark))
        }
        Some(Glyph::Swatch(light, dark)) => {
            let [fill, edge] = if p.dark { *dark } else { *light };
            o.lead(
                el().size(10.0, 10.0)
                    .radius(2.0)
                    .fill(fill)
                    .box_shadow(Pal::ring_in(edge))
                    .a11y_hidden(),
            )
        }
        None => o,
    };
    let tone = if is_active {
        crate::keycap::Tone::Selected
    } else {
        crate::keycap::Tone::Row
    };
    let o = if i.keycaps.is_empty() {
        o
    } else {
        o.trailing(crate::keycap::chord(
            p,
            &i.keycaps,
            crate::keycap::Size::Md,
            tone,
        ))
    };
    let o = match &i.hint {
        // `ServerLabel`'s `gap-1`: 4 from the name.
        Some(hint) => o.after(
            rune::el::text_fmt(format_args!("· {hint}"))
                .font(TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04))
                .color(p.muted)
                .ml(4.0 - MENU.gap),
        ),
        None => o,
    };
    // A status word sits at the words' end, before the check (`settings-server-switcher-status`).
    let o = match &i.note {
        Some(note) => o.after(el().grow(1.0)).after(
            text(note.clone())
                .font(TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04))
                .color(p.faint),
        ),
        None => o,
    };
    // A server row keeps its check's column when unchecked, as a radio item's indicator does.
    let o = if matches!(i.glyph, Some(Glyph::Status(_))) && !i.checked {
        o.trailing(el().size(16.0, 16.0))
    } else {
        o
    };
    let o = match i.diff {
        Some((a, d)) => o.after(diff_note(p, a, d)),
        None => o,
    };
    match project_badge {
        Some(badge) => o.lead(badge),
        None => o,
    }
}

#[inline(never)]
fn build_separator(p: &Pal, card: bool, n: usize) -> (El, f32) {
    // A 1 pt rule across the whole surface, 2 above and below (`menu.css:163-169`):
    // stretched past the inset on both sides, as `width: calc(100% + 4px)` is.
    // In the location card the rows' own 2 pt gaps are that room (rows 33 apart across
    // it), and the line is `border-base` scaled to a hairline in its 1 pt box.
    let mut key_buf = [0u8; 32];
    let key = format_index_key(b"popup-sep-", n, &mut key_buf);
    let line = if card {
        // `session-identity-header.css:19-25` (`4d4a95a3239c`): `width: calc(100% + 4px);
        // margin: 0 -2px; background: var(--v2-border-border-base); transform: scaleY(0.5);`
        rune::hairline(p.border).key(key).mx(-MENU.inset)
    } else {
        // Single-device-pixel hairline with 4 pt breathing room so an adjacent hovered
        // row's pill never visually doubles against a thick 1 pt bar.
        rune::hairline(p.border_muted)
            .key(key)
            .my(4.0)
            .mx(-MENU.inset)
    };
    (line, if card { 1.0 } else { 9.0 })
}

#[inline(never)]
fn build_group_label(p: &Pal, title: &str, n: usize) -> El {
    let mut key_buf = [0u8; 32];
    let key = format_index_key(b"popup-group-", n, &mut key_buf);
    row()
        .key(key)
        .w_full()
        .h(GROUP_H)
        .pl(MENU.pad_l)
        .pr(MENU.pad_r)
        .center_y()
        .child(
            text(title.to_owned())
                .font(GROUP)
                .color(p.faint)
                .shrink()
                .truncate_fade(),
        )
}

#[inline(never)]
fn build_sub_opt(p: &Pal, sub: &Sub, is_lit: bool) -> Opt {
    // A row that opens its menu beside it (`Menu.SubTrigger`), lit while active or while
    // its submenu is open with no other row active (`packages/ui/src/navigation/menu/menu.css`
    // `:not(:has([data-highlighted])) [data-component="menu-v2-item"][data-expanded]`).
    let o = Opt::new(row_key(&sub.id), sub.title.clone())
        .role("menuitem")
        .active(is_lit)
        .disabled(!sub.enabled)
        .middle_split(sub.split_at)
        .trailing(
            icon(&CHEVRON, 16.0)
                .key("chevron")
                .color(p.icon_muted)
                .mirror_in_rtl(),
        );
    let o = match &sub.note {
        Some(note) => o.after(el().grow(1.0)).after(
            text(note.clone())
                .font(TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04))
                .color(p.muted),
        ),
        None => o,
    };
    match sub.glyph.as_ref().and_then(Glyph::mono) {
        Some(g) => o.lead(icon(g, 16.0).color(p.icon_muted)),
        None => o,
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn finish_surface(
    p: &Pal,
    menu: &Menu,
    surface: El,
    list: popover::List,
    level: usize,
    min_w: f32,
    has_search: bool,
    max_width: Option<f32>,
    footer: Vec<El>,
) -> El {
    // Every non-searchable `menu-v2` surface (root, submenu, or standalone preview) hugs its widest
    // row (`w-max`), floored at `min_w` and capped by the host's viewport ceiling when present.
    let width = match menu.width {
        Some(w) => Some(w.max(min_w)),
        None if menu.look == super::super::menu::Look::Menu && !has_search => {
            Some(hug_width(menu).max(min_w))
        }
        None => None,
    };
    let surface = match width {
        Some(w) => {
            let w = w.min(max_width.unwrap_or(w));
            surface.min_w(min_w.min(w)).w(w).max_w(w)
        }
        None => surface.min_w(min_w),
    };
    let surface = surface.child(list.build(
        &menu_name(level, "popup-scroll", "popup-sub-scroll"),
        menu.max_h.resolve(),
    ));
    if !footer.is_empty() {
        let mut foot = col()
            .key("popup-menu-footer")
            .w_full()
            .px(MENU.inset)
            .pb(MENU.inset)
            .gap(MENU.row_gap);
        if !menu.entries.is_empty() {
            foot = foot.child(
                rune::hairline(p.border_muted)
                    .key("popup-sep-footer")
                    .my(4.0)
                    .mx(-MENU.inset),
            );
        }
        for (idx, item) in footer.into_iter().enumerate() {
            let mut key_buf = [0u8; 32];
            let key = format_index_key(b"popup-footer-", idx, &mut key_buf);
            foot = foot.child(col().key(key).w_full().child(item));
        }
        return surface.child(foot);
    }
    surface
}

pub(super) struct BuildParams {
    pub(super) active: Option<usize>,
    pub(super) open: Option<usize>,
    pub(super) level: usize,
    pub(super) has_search: bool,
    pub(super) at_point: bool,
    pub(super) max_width: Option<f32>,
    pub(super) search_el: Option<El>,
    pub(super) surface: El,
    pub(super) footer: Vec<El>,
}

pub(super) struct BuildHooks<'a> {
    pub(super) app_icon: &'a dyn Fn(&str) -> Option<El>,
    pub(super) status_indicator: &'a dyn Fn(Indicator) -> Option<El>,
    pub(super) project_badge: &'a dyn Fn(&str) -> Option<El>,
    pub(super) item_row: &'a dyn Fn(popover::Look, Opt, usize) -> El,
    pub(super) sub_row: &'a dyn Fn(popover::Look, Opt, usize) -> El,
}

#[inline(never)]
pub(super) fn build_inner(p: &Pal, menu: &Menu, params: BuildParams, hooks: &BuildHooks<'_>) -> El {
    let mut list = popover::List::new(
        &menu_name(params.level, "popup-rows", "popup-sub-rows"),
        menu.list_look(),
    );
    if let Some(search_el) = params.search_el {
        list.other(search_el, SEARCH_H);
    }
    let role = if menu.selected.is_some() {
        "menuitemradio"
    } else {
        "menuitem"
    };
    let item_look = menu.item_look();
    for (n, entry) in menu.entries.iter().enumerate() {
        match entry {
            Entry::Item(i) if i.detail => {
                list.other(
                    detail_row(p, item_look, &row_key(&i.id), i),
                    item_look.row_h_for_pointer(),
                );
            }
            Entry::Item(i) => {
                let custom_glyph = match &i.glyph {
                    Some(Glyph::App(id)) if named_app_icon(id, p.dark).is_none() => {
                        (hooks.app_icon)(id)
                    }
                    Some(Glyph::Status(ind)) => (hooks.status_indicator)(*ind),
                    _ => None,
                };
                let project_badge = i
                    .project
                    .as_deref()
                    .and_then(|dir| (hooks.project_badge)(dir));
                let o = build_item_opt(
                    p,
                    menu.card,
                    i,
                    params.active == Some(n),
                    role,
                    custom_glyph,
                    project_badge,
                );
                let mut row = (hooks.item_row)(item_look, o, n);
                // Rune prefers pointer help to keyboard focus. A stationary
                // pointer over the previous row must not mask the new choice.
                // Hover already moves the highlight for every enabled item.
                if let Some(help) = i.help.as_deref()
                    && (params.active == Some(n) || !i.enabled)
                {
                    row = row.help(help);
                    // When the viewport limits the menu width, a tip beside the
                    // row could cover both choices. Anchor it below the whole menu.
                    row = if params.max_width.is_some() {
                        row.help_anchor(menu_name(params.level, super::SURFACE, "popup-submenu"))
                            .help_side(Side::Bottom)
                    } else {
                        row.help_side(Side::Left)
                    };
                } else if let Some(help) = i.help.as_deref() {
                    row = row.description(help);
                }
                list.row(if i.enabled { takes_focus(row) } else { row });
            }
            Entry::Separator => {
                let (line, h) = build_separator(p, menu.card, n);
                list.other(line, h);
            }
            Entry::Group(title) => list.other(build_group_label(p, title, n), GROUP_H),
            Entry::Sub(sub) => {
                let is_lit = sub.enabled
                    && (params.active == Some(n)
                        || (params.active.is_none() && params.open == Some(n)));
                let o = build_sub_opt(p, sub, is_lit);
                let row = (hooks.sub_row)(menu.sub_look(), o, n);
                list.row(if sub.enabled { takes_focus(row) } else { row });
            }
        }
    }
    let min_w = if params.at_point {
        CONTEXT_MIN_W.max(menu.min_w)
    } else {
        menu.min_w
    };
    finish_surface(
        p,
        menu,
        params.surface,
        list,
        params.level,
        min_w,
        params.has_search,
        params.max_width,
        params.footer,
    )
}

#[inline(never)]
pub(super) fn scrim_base(hover_passes: bool) -> El {
    // A press outside focuses the scroll region it lands on ("scrollable content"), as one
    // outside Desktop's context menu does; a dropdown then hands focus back to its trigger.
    // Kobalte's menus dismiss on a press outside as the button goes down; a tap on the release.
    let base = el()
        .key("popup-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .focusable(false)
        .a11y_hidden()
        .press_focuses_below();
    let base = if hover_passes {
        base.hover_passes_below()
    } else {
        base
    };
    if PRESS_ON_DOWN {
        base.press_on_down()
    } else {
        base
    }
}

#[inline(never)]
pub(super) fn resolve_search_active(
    menu: &Menu,
    prev_entries: &[Entry],
    prev_active: Option<usize>,
) -> Option<usize> {
    // Rows that changed since the menu last lit one light their first (`refresh`).
    if menu.entries == prev_entries {
        prev_active
    } else {
        menu.offered().first().copied()
    }
}

#[inline(never)]
pub(super) fn first_standard_sub<'a>(
    menu: &'a Menu,
    subs: &[SubOpen],
) -> Option<(SubOpen, &'a Sub)> {
    let o = *subs.first()?;
    let Entry::Sub(sub) = menu.entries.get(o.at)? else {
        return None;
    };
    Some((o, sub))
}
