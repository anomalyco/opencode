//! Rendering for drawn menus (`menu-v2` and `appearance="standard"`), scrim placement, and static
//! preview surfaces.

#[path = "view_inner.rs"]
mod inner;

use crate::palette::Pal;
use crate::popover::{self, MENU};
use rune::{Align, El, Side, Tx};

use super::keys::key;
use super::menu::{Entry, Look, Menu, row_key};
use super::search::search_field;
use super::state::{choose, choose_at, close, hover_row, left, moved, open_sub_at};
use super::{PopupHost, SURFACE, focus, standard};

/// The drawn menu and the scrim under it that dismisses it, for the window's top layer.
pub fn view<S: PopupHost + 'static>(s: &S, p: &Pal) -> Vec<El> {
    let Some(shown) = &s.popup().shown else {
        s.popup().rows.borrow_mut().clear();
        return vec![];
    };
    inner::collect_layout_geometry(
        &shown.menu,
        &shown.subs,
        &mut s.popup().rows.borrow_mut(),
        &mut s.popup().targets.borrow_mut(),
    );
    let over_modal = s.over_modal();
    let placed = inner::resolve_anchor_placement(&shown.anchor, &shown.menu, over_modal);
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
    let menu = inner::apply_card_shift(menu, shown.menu.card, at_point);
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

/// Routes `layer` into the canonical `POPOVERS` overlay target under a raised modal scope when
/// another Rune modal sits beneath it, so detached drawn menus, submenus, and outside-dismiss
/// scrims stay above `.raise()`d dialogs in paint order, active-modal hit filtering, and
/// `EscapeBand::POPOVER` dismissal precedence.
fn wrap_modal<S: PopupHost + 'static>(over_modal: bool, layer: Vec<El>) -> Vec<El> {
    if !over_modal {
        return layer;
    }
    let modal = inner::modal_shell(layer).modal_tx(false, |s: &mut S, tx: &mut Tx| {
        close(s, None, focus::Reason::Keys, tx)
    });
    inner::wrap_modal_portal(modal)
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
    let search_el = s
        .zip(search_placeholder)
        .map(|(host, placeholder)| search_field(host, p, placeholder));
    let surface = popover::surface::<S>(
        p,
        MENU,
        &inner::menu_name(level, SURFACE, "popup-submenu"),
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
    inner::build_inner(
        p,
        menu,
        inner::BuildParams {
            active,
            open,
            level,
            has_search: search_placeholder.is_some(),
            at_point,
            max_width: s.and_then(PopupHost::max_width),
            search_el,
            surface,
            footer,
        },
        &inner::BuildHooks {
            app_icon: &|id| s.and_then(|host| host.app_icon(p, id)),
            status_indicator: &|ind| s.map(|host| host.status_indicator(p, ind)),
            project_badge: &|dir| s.and_then(|host| host.project_badge(p, dir)),
            item_row: &|look, opt, n| {
                if nested {
                    popover::option_hover_tx::<S>(
                        p,
                        look,
                        opt,
                        move |s, inside, tx| hover_row(s, level, n, inside, tx),
                        move |s, tx| choose_at(s, level, n, tx),
                    )
                } else {
                    popover::option_hover_tx::<S>(
                        p,
                        look,
                        opt,
                        move |s, inside, tx| hover_row(s, 0, n, inside, tx),
                        move |s, tx| choose(s, n, tx),
                    )
                }
            },
            sub_row: &|look, opt, n| {
                popover::option_hover_tx::<S>(
                    p,
                    look,
                    opt,
                    move |s, inside, tx| hover_row(s, level, n, inside, tx),
                    move |s, tx| open_sub_at(s, level, n, false, tx),
                )
            },
        },
    )
}

/// A row of a menu that holds focus: Kobalte's items take it (tabindex -1), the lit one showing
/// it by its fill, not a ring.
pub(super) fn takes_focus(row: El) -> El {
    row.focusable(true).tab_index(-1).no_focus_ring()
}

/// A window-sized dismiss layer under the popup (`popover::scrim` generalized over [`PopupHost`]).
fn scrim<S: PopupHost + 'static>(hover_passes: bool) -> El {
    inner::scrim_base(hover_passes)
        .on_press(|s: &mut S, tx: &mut Tx| {
            popover::motion::closing(s.knobs(), tx);
            close(s, None, focus::Reason::Outside, tx);
        })
        .on_secondary_press(|s: &mut S, _: rune::PointerPress, tx: &mut Tx| {
            close(s, None, focus::Reason::Outside, tx);
        })
}
