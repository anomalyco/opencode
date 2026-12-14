//! Rendering for drawn menus (`menu-v2` and `appearance="standard"`), scrim placement, and static
//! preview surfaces.

use crate::palette::Pal;
use crate::popover::{self, MENU, Opt};
use rune::{Align, El, PopupAnchor, Side, TextStyle, Tx, col, el, icon, row, text};

use super::keys::key;
use super::menu::{Entry, Glyph, Item, Look, Menu, Sub, hug_width, key_at, row_key};
use super::rows::{self, CHEVRON, detail_row, diff_note};
use super::search::{SEARCH_H, search_field};
use super::state::{choose, choose_at, close, hover_row, left, moved, open_sub_at};
use super::{
    CONTEXT_MIN_W, GAP, GROUP, GROUP_H, PRESS_ON_DOWN, PopupHost, SURFACE, SubOpen, focus,
    standard, submenu,
};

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

#[inline(never)]
fn collect_layout_geometry(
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
            key_at(menu, o.at).and_then(|k| rune::memo::layout(&k)),
            menu_at_ref(root, subs, level + 1),
        ) else {
            break;
        };
        let rects: Vec<[f32; 4]> = sub
            .entries
            .iter()
            .filter_map(|e| match e {
                Entry::Item(i) => rune::memo::layout(&row_key(&i.id)),
                Entry::Sub(x) => rune::memo::layout(&row_key(&x.id)),
                _ => None,
            })
            .collect();
        let Some(first) = rects.first() else { break };
        let (left, right, top, bottom) = rects.iter().fold(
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
                && let Some(r) = rune::memo::layout(&row_key(&i.id))
            {
                rows.push((i.id.clone(), r));
            }
        }
    }
}

struct AnchorPlacement {
    anchor: String,
    point: Option<El>,
    align: Align,
    side: Side,
    gap: f32,
    hover_passes: bool,
}

#[inline(never)]
fn resolve_anchor_placement(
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
fn apply_card_shift(menu: El, card: bool, at_point: bool) -> El {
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

/// The drawn menu and the scrim under it that dismisses it, for the window's top layer.
pub fn view<S: PopupHost + 'static>(s: &S, p: &Pal) -> Vec<El> {
    let Some(shown) = &s.popup().shown else {
        s.popup().rows.borrow_mut().clear();
        return vec![];
    };
    collect_layout_geometry(
        &shown.menu,
        &shown.subs,
        &mut s.popup().rows.borrow_mut(),
        &mut s.popup().targets.borrow_mut(),
    );
    let over_modal = s.over_modal();
    let placed = resolve_anchor_placement(&shown.anchor, &shown.menu, over_modal);
    let at_point = placed.point.is_some();
    let mut layer = vec![scrim::<S>(placed.hover_passes)];
    layer.extend(placed.point);
    if shown.menu.look == Look::Standard {
        let hair = s.hairline();
        let first = shown.subs.first().copied();
        layer.push(popover::place(
            s.knobs(),
            standard::root::<S>(p, &shown.menu, shown.active, first, hair),
            &placed.anchor,
            placed.side,
            placed.align,
            placed.gap,
        ));
        let sub = first.and_then(|o| Some((o, shown.menu.entries.get(o.at)?)));
        if let Some((o, Entry::Sub(sub))) = sub {
            layer.push(popover::place(
                s.knobs(),
                standard::sub::<S>(p, &sub.menu, o.active, hair),
                &row_key(&sub.id),
                Side::Right,
                Align::Start,
                0.0,
            ));
        }
        return wrap_modal::<S>(over_modal, layer);
    }
    // A searchable menu lists what matches the field as it is now.
    let fresh = shown.search.as_ref().map(|search| {
        let query = &s.popup().query.text;
        let menu = (search.rows)(s, query);
        // Rows that changed since the menu last lit one light their first (`refresh`).
        let active = if menu.entries == shown.menu.entries {
            shown.active
        } else {
            menu.offered().first().copied()
        };
        (menu, active)
    });
    let (listed, active) = match &fresh {
        Some((menu, active)) => (menu, *active),
        None => (&shown.menu, shown.active),
    };
    let search_placeholder = shown.search.as_ref().map(|x| x.placeholder.as_str());
    // A right-click menu is at least Desktop's context-menu width; one from a control hugs its rows.
    let menu = drawn(
        s,
        p,
        listed,
        active,
        shown.subs.first().map(|o| o.at),
        search_placeholder,
        at_point,
    );
    let menu = apply_card_shift(menu, shown.menu.card, at_point);
    layer.push(popover::place(
        s.knobs(),
        menu,
        &placed.anchor,
        placed.side,
        placed.align,
        placed.gap,
    ));
    // Each open submenu beside its row, 4 off it (`Menu.Sub gutter={4}`) unless it says.
    let mut parent = listed;
    for (k, o) in shown.subs.iter().enumerate() {
        let Some(Entry::Sub(sub)) = parent.entries.get(o.at) else {
            break;
        };
        let open = shown.subs.get(k + 1).map(|o| o.at);
        let gap = sub.menu.gap.unwrap_or(4.0);
        layer.push(popover::place(
            s.knobs(),
            build(Some(s), p, &sub.menu, o.active, open, k + 1, None, false),
            &row_key(&sub.id),
            Side::Right,
            Align::Start,
            gap,
        ));
        parent = &sub.menu;
    }
    wrap_modal::<S>(over_modal, layer)
}

#[inline(never)]
fn modal_shell(layer: Vec<El>) -> El {
    el().key("popup-modal")
        .role("none")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .transition(rune::Transition::none())
        .escape_band(rune::EscapeBand::POPOVER)
        .children(layer)
        .raise()
}

#[inline(never)]
fn wrap_modal_portal(modal: El) -> Vec<El> {
    vec![
        el().key("popup-modal-portal")
            .role("none")
            .absolute(0.0, 0.0)
            .portal(crate::portal::POPOVERS, modal),
    ]
}

/// Routes `layer` into the canonical `POPOVERS` overlay target under a raised modal scope when
/// another Rune modal sits beneath it, so detached drawn menus, submenus, and outside-dismiss
/// scrims stay above `.raise()`d dialogs in paint order, active-modal hit filtering, and
/// `EscapeBand::POPOVER` dismissal precedence.
fn wrap_modal<S: PopupHost + 'static>(over_modal: bool, layer: Vec<El>) -> Vec<El> {
    if !over_modal {
        return layer;
    }
    let modal = modal_shell(layer).modal_tx(false, |s: &mut S, tx: &mut Tx| {
        close(s, None, focus::Reason::Keys, tx)
    });
    wrap_modal_portal(modal)
}

/// `menu` as a drawn surface, row `active` lit. Its rows light and pick the open menu's, so a
/// copy drawn while none is open (a storybook preview) stays still.
pub fn surface<S: PopupHost + 'static>(p: &Pal, menu: &Menu, active: Option<usize>) -> El {
    build::<S>(None, p, menu, active, None, 0, None, false)
}

/// [`surface`] with the host's project avatars, optional search field, and open submenu row.
fn drawn<S: PopupHost + 'static>(
    s: &S,
    p: &Pal,
    menu: &Menu,
    active: Option<usize>,
    open: Option<usize>,
    search_placeholder: Option<&str>,
    at_point: bool,
) -> El {
    build(
        Some(s),
        p,
        menu,
        active,
        open,
        0,
        search_placeholder,
        at_point,
    )
}

#[inline(never)]
fn menu_name(level: usize, root: &str, sub: &str) -> String {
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
            text(format!("· {hint}"))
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
    let line = if card {
        // `session-identity-header.css:19-25` (`4d4a95a3239c`): `width: calc(100% + 4px);
        // margin: 0 -2px; background: var(--v2-border-border-base); transform: scaleY(0.5);`
        rune::hairline(p.border)
            .key(format!("popup-sep-{n}"))
            .mx(-MENU.inset)
    } else {
        // Single-device-pixel hairline with 4 pt breathing room so an adjacent hovered
        // row's pill never visually doubles against a thick 1 pt bar.
        rune::hairline(p.border_muted)
            .key(format!("popup-sep-{n}"))
            .my(4.0)
            .mx(-MENU.inset)
    };
    (line, if card { 1.0 } else { 9.0 })
}

#[inline(never)]
fn build_group_label(p: &Pal, title: &str, n: usize) -> El {
    row()
        .key(format!("popup-group-{n}"))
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
        None if menu.look == Look::Menu && !has_search => Some(hug_width(menu).max(min_w)),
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
            foot = foot.child(
                col()
                    .key(format!("popup-footer-{idx}"))
                    .w_full()
                    .child(item),
            );
        }
        return surface.child(foot);
    }
    surface
}

/// A menu's surface: the root's (`level` 0), or the submenu open `level` deep, whose rows light,
/// pick and open their own submenus in it.
#[allow(clippy::too_many_arguments)]
fn build<S: PopupHost + 'static>(
    s: Option<&S>,
    p: &Pal,
    menu: &Menu,
    active: Option<usize>,
    open: Option<usize>,
    level: usize,
    search_placeholder: Option<&str>,
    at_point: bool,
) -> El {
    let nested = level > 0;
    let mut list = popover::List::new(
        &menu_name(level, "popup-rows", "popup-sub-rows"),
        menu.list_look(),
    );
    if let (Some(s), Some(placeholder)) = (s, search_placeholder) {
        list.other(search_field(s, p, placeholder), SEARCH_H);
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
                        s.and_then(|host| host.app_icon(p, id))
                    }
                    Some(Glyph::Status(ind)) => s.map(|host| host.status_indicator(p, *ind)),
                    _ => None,
                };
                let project_badge = s
                    .zip(i.project.as_deref())
                    .and_then(|(host, dir)| host.project_badge(p, dir));
                let o = build_item_opt(
                    p,
                    menu.card,
                    i,
                    active == Some(n),
                    role,
                    custom_glyph,
                    project_badge,
                );
                let row = if nested {
                    popover::option_hover_tx::<S>(
                        p,
                        item_look,
                        o,
                        move |s, inside, tx| hover_row(s, level, n, inside, tx),
                        move |s, tx| choose_at(s, level, n, tx),
                    )
                } else {
                    popover::option_hover_tx::<S>(
                        p,
                        item_look,
                        o,
                        move |s, inside, tx| hover_row(s, 0, n, inside, tx),
                        move |s, tx| choose(s, n, tx),
                    )
                };
                list.row(if i.enabled { takes_focus(row) } else { row });
            }
            Entry::Separator => {
                let (line, h) = build_separator(p, menu.card, n);
                list.other(line, h);
            }
            Entry::Group(title) => list.other(build_group_label(p, title, n), GROUP_H),
            Entry::Sub(sub) => {
                let is_lit =
                    sub.enabled && (active == Some(n) || (active.is_none() && open == Some(n)));
                let o = build_sub_opt(p, sub, is_lit);
                let row = popover::option_hover_tx::<S>(
                    p,
                    menu.sub_look(),
                    o,
                    move |s, inside, tx| hover_row(s, level, n, inside, tx),
                    move |s, tx| open_sub_at(s, level, n, false, tx),
                );
                list.row(if sub.enabled { takes_focus(row) } else { row });
            }
        }
    }
    let min_w = if at_point {
        CONTEXT_MIN_W.max(menu.min_w)
    } else {
        menu.min_w
    };
    let surface = popover::surface::<S>(
        p,
        MENU,
        &menu_name(level, SURFACE, "popup-submenu"),
        menu.label.clone(),
    )
    .on_pointer_move_local(|s: &mut S, e: rune::PointerEvent, tx: &mut Tx| {
        moved(s, [e.window_x, e.window_y], tx);
    });
    // An open menu holds focus (`menu-v2-content`, tabindex -1) and takes the keys from there.
    // A menu under an editing field holds it too ([`super::open_with_field`]); a search field keeps it.
    let holds_focus = search_placeholder.is_none() || s.is_some_and(|s| s.popup().holds_focus());
    let surface = match s {
        Some(_) if holds_focus => surface
            .focusable(true)
            .tab_index(-1)
            .no_focus_ring()
            .on_key(|s: &mut S, ev, tx: &mut Tx| key(s, ev, tx)),
        _ => surface,
    };
    // A menu under an editing field is a Kobalte menu: the row the pointer lit goes dark as it leaves.
    let surface = if !nested && s.is_some_and(|s| s.popup().edits()) {
        surface.on_hover_change(|s: &mut S, inside, tx: &mut Tx| {
            if !inside {
                left(s, tx);
            }
        })
    } else {
        surface
    };
    let footer = if !nested && let Some(host) = s {
        host.menu_footer(p, menu)
    } else {
        Vec::new()
    };
    finish_surface(
        p,
        menu,
        surface,
        list,
        level,
        min_w,
        search_placeholder.is_some(),
        s.and_then(PopupHost::max_width),
        footer,
    )
}

/// A row of a menu that holds focus: Kobalte's items take it (tabindex -1), the lit one showing
/// it by its fill, not a ring.
pub(super) fn takes_focus(row: El) -> El {
    row.focusable(true).tab_index(-1).no_focus_ring()
}

#[inline(never)]
fn scrim_base(hover_passes: bool) -> El {
    // A press outside focuses the scroll region it lands on ("scrollable content"), as one
    // outside Desktop's context menu does; a dropdown then hands focus back to its trigger.
    // Kobalte's menus dismiss on a press outside as the button goes down; a tap on the release.
    let base = el()
        .key("popup-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .focusable(false)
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

/// A window-sized dismiss layer under the popup (`popover::scrim` generalized over [`PopupHost`]).
fn scrim<S: PopupHost + 'static>(hover_passes: bool) -> El {
    scrim_base(hover_passes)
        .on_press(|s: &mut S, tx: &mut Tx| {
            popover::motion::closing(s.knobs(), tx);
            close(s, None, focus::Reason::Outside, tx);
        })
        .on_secondary_press(|s: &mut S, _: rune::PointerPress, tx: &mut Tx| {
            close(s, None, focus::Reason::Outside, tx);
        })
}
