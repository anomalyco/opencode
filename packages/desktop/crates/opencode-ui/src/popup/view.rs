//! Rendering for drawn menus (`menu-v2` and `appearance="standard"`), scrim placement, and static
//! preview surfaces.

#[path = "view_inner.rs"]
mod inner;

use crate::palette::Pal;
use crate::popover::{self, MENU, Opt};
use crate::virtual_key::with_prefixed_key;
use rune::{Align, El, Side, Tx};

use super::keys::key;
use super::menu::{Entry, Look, Menu};
use super::search::search_field;
use super::state::{choose_at, close, hover_row, left, moved, open_sub_at};
use super::{PopupHost, SURFACE, SubOpen, focus, standard, submenu};

mod ops {
    use std::cell::RefCell;

    use crate::palette::Pal;
    use rune::{El, PopupAnchor};
    use rune_knobs::Knobs;

    use super::super::menu::{Indicator, Menu};
    use super::{PopupHost, SubOpen, search_field, submenu};

    pub(super) struct ViewShown<'a> {
        pub(super) menu: &'a Menu,
        pub(super) anchor: &'a PopupAnchor,
        pub(super) active: Option<usize>,
        pub(super) subs: &'a [SubOpen],
        pub(super) search_placeholder: Option<&'a str>,
    }

    pub(super) trait ViewOps {
        fn shown(&self) -> Option<ViewShown<'_>>;
        fn rows(&self) -> &RefCell<Vec<(String, [f32; 4])>>;
        fn targets(&self) -> &RefCell<Vec<submenu::Target>>;
        fn knobs(&self) -> &Knobs;
        fn over_modal(&self) -> bool;
        fn hairline(&self) -> f32;
        fn holds_focus(&self) -> bool;
        fn takes_focus(&self) -> bool;
        fn edits(&self) -> bool;
        fn max_width(&self) -> Option<f32>;
        fn search_rows(&self) -> Option<Menu>;
        fn search_field(&self, p: &Pal, placeholder: &str) -> El;
        fn menu_footer(&self, p: &Pal, menu: &Menu) -> Vec<El>;
        fn app_icon(&self, p: &Pal, id: &str) -> Option<El>;
        fn status_indicator(&self, p: &Pal, indicator: Indicator) -> El;
        fn project_badge(&self, p: &Pal, dir: &str) -> Option<El>;
    }

    const _: Option<&dyn ViewOps> = None;

    impl<S: PopupHost + 'static> ViewOps for S {
        fn shown(&self) -> Option<ViewShown<'_>> {
            let m = self.popup().shown.as_ref()?;
            Some(ViewShown {
                menu: &m.menu,
                anchor: &m.anchor,
                active: m.active,
                subs: &m.subs,
                search_placeholder: m.search.as_ref().map(|x| x.placeholder.as_str()),
            })
        }
        fn rows(&self) -> &RefCell<Vec<(String, [f32; 4])>> {
            &self.popup().rows
        }
        fn targets(&self) -> &RefCell<Vec<submenu::Target>> {
            &self.popup().targets
        }
        fn knobs(&self) -> &Knobs {
            PopupHost::knobs(self)
        }
        fn over_modal(&self) -> bool {
            PopupHost::over_modal(self)
        }
        fn hairline(&self) -> f32 {
            PopupHost::hairline(self)
        }
        fn holds_focus(&self) -> bool {
            self.popup().holds_focus()
        }
        fn takes_focus(&self) -> bool {
            self.popup().takes_focus()
        }
        fn edits(&self) -> bool {
            self.popup().edits()
        }
        fn max_width(&self) -> Option<f32> {
            PopupHost::max_width(self)
        }
        fn search_rows(&self) -> Option<Menu> {
            let popup = self.popup();
            let search = popup.shown.as_ref()?.search.as_ref()?;
            Some((search.rows)(self, &popup.query.text))
        }
        fn search_field(&self, p: &Pal, placeholder: &str) -> El {
            search_field(self, p, placeholder)
        }
        fn menu_footer(&self, p: &Pal, menu: &Menu) -> Vec<El> {
            PopupHost::menu_footer(self, p, menu)
        }
        fn app_icon(&self, p: &Pal, id: &str) -> Option<El> {
            PopupHost::app_icon(self, p, id)
        }
        fn status_indicator(&self, p: &Pal, indicator: Indicator) -> El {
            PopupHost::status_indicator(self, p, indicator)
        }
        fn project_badge(&self, p: &Pal, dir: &str) -> Option<El> {
            PopupHost::project_badge(self, p, dir)
        }
    }
}

type MakeSurfaceFn = fn(&Pal, &str, &str, bool, bool) -> El;
type RowFn = fn(&Pal, popover::Look, Opt, usize, usize) -> El;
type StandardRootFn = fn(&Pal, &Menu, Option<usize>, Option<SubOpen>, f32) -> El;
type StandardSubFn = fn(&Pal, &Menu, Option<usize>, f32) -> El;

struct SurfaceHandlers {
    make_surface: MakeSurfaceFn,
    item_row: RowFn,
    sub_row: RowFn,
}

struct ViewHandlers {
    scrim: fn(bool) -> El,
    wrap_modal: fn(bool, Vec<El>) -> Vec<El>,
    standard_root: StandardRootFn,
    standard_sub: StandardSubFn,
    surface: SurfaceHandlers,
}

struct BuildSpec<'a> {
    active: Option<usize>,
    open: Option<usize>,
    level: usize,
    search_placeholder: Option<&'a str>,
    at_point: bool,
    focusable_rows: bool,
}

fn surface_handlers<S: PopupHost + 'static>() -> SurfaceHandlers {
    SurfaceHandlers {
        make_surface: make_surface::<S>,
        item_row: item_row::<S>,
        sub_row: sub_row::<S>,
    }
}

fn view_handlers<S: PopupHost + 'static>() -> ViewHandlers {
    ViewHandlers {
        scrim: scrim::<S>,
        wrap_modal: wrap_modal::<S>,
        standard_root: standard::root::<S>,
        standard_sub: standard::sub::<S>,
        surface: surface_handlers::<S>(),
    }
}

#[inline(never)]
fn view_ops(s: &dyn ops::ViewOps, p: &Pal, h: &ViewHandlers) -> Vec<El> {
    let Some(shown) = s.shown() else {
        s.rows().borrow_mut().clear();
        return vec![];
    };
    inner::collect_layout_geometry(
        shown.menu,
        shown.subs,
        &mut s.rows().borrow_mut(),
        &mut s.targets().borrow_mut(),
    );
    let over_modal = s.over_modal();
    let placed = inner::resolve_anchor_placement(shown.anchor, shown.menu, over_modal);
    let at_point = placed.point.is_some();
    let mut layer = vec![(h.scrim)(placed.hover_passes)];
    layer.extend(placed.point);
    if shown.menu.look == Look::Standard {
        let hair = s.hairline();
        let first = shown.subs.first().copied();
        layer.push(popover::place(
            s.knobs(),
            (h.standard_root)(p, shown.menu, shown.active, first, hair),
            placed.anchor,
            placed.side,
            placed.align,
            placed.gap,
        ));
        if let Some((o, sub)) = inner::first_standard_sub(shown.menu, shown.subs) {
            let surface = (h.standard_sub)(p, &sub.menu, o.active, hair);
            layer.push(with_prefixed_key("popup-item-", &sub.id, |anchor| {
                popover::place(s.knobs(), surface, anchor, Side::Right, Align::Start, 0.0)
            }));
        }
        return (h.wrap_modal)(over_modal, layer);
    }
    // A searchable menu lists what matches the field as it is now.
    let fresh = s.search_rows().map(|menu| {
        let active = inner::resolve_search_active(&menu, &shown.menu.entries, shown.active);
        (menu, active)
    });
    let (listed, active) = match &fresh {
        Some((menu, active)) => (menu, *active),
        None => (shown.menu, shown.active),
    };
    // A right-click menu is at least Desktop's context-menu width; one from a control hugs its rows.
    let menu = build_ops(
        Some(s),
        p,
        listed,
        BuildSpec {
            active,
            open: shown.subs.first().map(|o| o.at),
            level: 0,
            search_placeholder: shown.search_placeholder,
            at_point,
            focusable_rows: s.takes_focus(),
        },
        &h.surface,
    );
    let menu = inner::apply_card_shift(menu, shown.menu.card, at_point);
    layer.push(popover::place(
        s.knobs(),
        menu,
        placed.anchor,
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
        let surface = build_ops(
            Some(s),
            p,
            &sub.menu,
            BuildSpec {
                active: o.active,
                open,
                level: k + 1,
                search_placeholder: None,
                at_point: false,
                focusable_rows: s.takes_focus(),
            },
            &h.surface,
        );
        layer.push(with_prefixed_key("popup-item-", &sub.id, |anchor| {
            popover::place(s.knobs(), surface, anchor, Side::Right, Align::Start, gap)
        }));
        parent = &sub.menu;
    }
    (h.wrap_modal)(over_modal, layer)
}

/// The drawn menu and the scrim under it that dismisses it, for the window's top layer.
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline(never)]
pub fn view<S: PopupHost + 'static>(s: &S, p: &Pal) -> Vec<El> {
    view_impl(s, p)
}

/// The drawn menu and the scrim under it that dismisses it, for the window's top layer.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub fn view<S: PopupHost + 'static>(s: &S, p: &Pal) -> Vec<El> {
    if s.popup().shown.is_none() {
        s.popup().rows.borrow_mut().clear();
        return Vec::new();
    }
    super::split::view(s, p)
}

#[inline(never)]
pub(super) fn view_impl<S: PopupHost + 'static>(s: &S, p: &Pal) -> Vec<El> {
    view_ops(s, p, &view_handlers::<S>())
}

/// Routes `layer` into the canonical `POPOVERS` overlay target under a raised modal scope when
/// another Rune modal sits beneath it, so detached drawn menus, submenus, and outside-dismiss
/// scrims stay above `.raise()`d dialogs in paint order, active-modal hit filtering, and
/// `EscapeBand::POPOVER` dismissal precedence.
#[inline(never)]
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
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub fn surface<S: PopupHost + 'static>(p: &Pal, menu: &Menu, active: Option<usize>) -> El {
    surface_impl::<S>(p, menu, active)
}

/// `menu` as a drawn surface, row `active` lit. Its rows light and pick the open menu's, so a
/// copy drawn while none is open (a storybook preview) stays still.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub fn surface<S: PopupHost + 'static>(p: &Pal, menu: &Menu, active: Option<usize>) -> El {
    super::split::surface(p, menu, active)
}

#[inline(never)]
pub(super) fn surface_impl<S: PopupHost + 'static>(p: &Pal, menu: &Menu, active: Option<usize>) -> El {
    build_ops(
        None,
        p,
        menu,
        BuildSpec { active, open: None, level: 0, search_placeholder: None, at_point: false, focusable_rows: true },
        &surface_handlers::<S>(),
    )
}

#[inline(never)]
fn make_surface<S: PopupHost + 'static>(
    p: &Pal,
    name: &str,
    label: &str,
    takes_keys: bool,
    watch_leave: bool,
) -> El {
    let surface = popover::surface::<S>(p, MENU, name, label).on_pointer_move_local(
        |s: &mut S, e: rune::PointerEvent, tx: &mut Tx| {
            moved(s, [e.window_x, e.window_y], tx);
        },
    );
    // An open menu holds focus (`menu-v2-content`, tabindex -1) and takes the keys from there.
    // A menu under an editing field holds it too ([`super::open_with_field`]); a search field keeps it.
    let surface = if takes_keys {
        takes_focus(surface).on_key(|s: &mut S, ev, tx: &mut Tx| key(s, ev, tx))
    } else {
        surface
    };
    // A menu under an editing field is a Kobalte menu: the row the pointer lit goes dark as it leaves.
    if watch_leave {
        surface.on_hover_change(|s: &mut S, inside, tx: &mut Tx| {
            if !inside {
                left(s, tx);
            }
        })
    } else {
        surface
    }
}

#[inline(never)]
fn item_row<S: PopupHost + 'static>(
    p: &Pal,
    look: popover::Look,
    opt: Opt,
    level: usize,
    n: usize,
) -> El {
    popover::option_hover_tx::<S>(
        p,
        look,
        opt,
        move |s, inside, tx| hover_row(s, level, n, inside, tx),
        move |s, tx| choose_at(s, level, n, tx),
    )
}

#[inline(never)]
fn sub_row<S: PopupHost + 'static>(
    p: &Pal,
    look: popover::Look,
    opt: Opt,
    level: usize,
    n: usize,
) -> El {
    popover::option_hover_tx::<S>(
        p,
        look,
        opt,
        move |s, inside, tx| hover_row(s, level, n, inside, tx),
        move |s, tx| open_sub_at(s, level, n, false, tx),
    )
}

/// A menu's surface: the root's (`level` 0), or the submenu open `level` deep, whose rows light,
/// pick and open their own submenus in it.
#[inline(never)]
fn build_ops(
    s: Option<&dyn ops::ViewOps>,
    p: &Pal,
    menu: &Menu,
    spec: BuildSpec<'_>,
    h: &SurfaceHandlers,
) -> El {
    let nested = spec.level > 0;
    let search_el = s
        .zip(spec.search_placeholder)
        .map(|(host, placeholder)| host.search_field(p, placeholder));
    let takes_keys = s.is_some_and(|host| host.holds_focus());
    let watch_leave = !nested && s.is_some_and(|host| host.edits());
    let surface = (h.make_surface)(
        p,
        &inner::menu_name(spec.level, SURFACE, "popup-submenu"),
        menu.label.as_str(),
        takes_keys,
        watch_leave,
    );
    let footer = if !nested && let Some(host) = s {
        host.menu_footer(p, menu)
    } else {
        Vec::new()
    };
    let level = spec.level;
    inner::build_inner(
        p,
        menu,
        inner::BuildParams {
            active: spec.active,
            open: spec.open,
            level,
            has_search: spec.search_placeholder.is_some(),
            at_point: spec.at_point,
            focusable_rows: spec.focusable_rows,
            max_width: s.and_then(|host| host.max_width()),
            search_el,
            surface,
            footer,
        },
        &inner::BuildHooks {
            app_icon: &|id| s.and_then(|host| host.app_icon(p, id)),
            status_indicator: &|ind| s.map(|host| host.status_indicator(p, ind)),
            project_badge: &|dir| s.and_then(|host| host.project_badge(p, dir)),
            item_row: &|look, opt, n| (h.item_row)(p, look, opt, level, n),
            sub_row: &|look, opt, n| (h.sub_row)(p, look, opt, level, n),
        },
    )
}

/// A row of a menu that holds focus: Kobalte's items take it (tabindex -1), the lit one showing
/// it by its fill, not a ring.
#[inline(never)]
pub(super) fn takes_focus(row: El) -> El {
    row.focusable(true).tab_index(-1).no_focus_ring()
}

/// A window-sized dismiss layer under the popup (`popover::scrim` generalized over [`PopupHost`]).
#[inline(never)]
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
