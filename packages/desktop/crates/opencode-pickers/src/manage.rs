//! Manage models, the model list's sliders button (Desktop's `DialogManageModels`,
//! `providers/models/manage.tsx`, `manage.css`): every model the server lists, by provider, each
//! with a switch that shows or hides it in the list, and one per provider for all of its models.
//! The choices are the prefs' `user` visibility (`models.tsx:116-144`).

use std::any::TypeId;
use std::collections::HashSet;
use std::rc::Rc;

use opencode_ui::focus::FocusExt;
use opencode_ui::model_paint::{Event as PaintEvent, PaintTracker};
use opencode_ui::palette::Pal;
use opencode_ui::popover::{self as pop, MENU, Opt};
use opencode_ui::style::UI_MED;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Cursor, DragHandler, El, EscapeBand, TextEdit, Tx, col, row, text};
use rune_knobs::Knobs;
use rune_theme_opencode::icons as ic;

#[cfg(target_arch = "wasm32")]
pub mod split_bridge;
#[path = "manage_ui.rs"]
mod ui;
#[cfg(not(target_arch = "wasm32"))]
use super::host;
use super::{Model, ModelAction, PickerHost, Pickers, search};

/// Open provider options menu (`⋯`) in Manage models.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderMenu {
    /// Section category key (`provider` or `FREE_GROUP_KEY`).
    pub provider: String,
    /// Highlighted item index (`0` = Enable all, `1` = Disable all).
    pub active: Option<usize>,
    /// Whether the menu was opened via keyboard (controls focus ring on restore).
    pub by_keys: bool,
}

/// The open dialog: its query, the providers folded shut, the open provider options menu, and
/// active drag-to-toggle paint state (`opencode#67754`).
pub struct Manage {
    pub search: TextEdit,
    pub collapsed: HashSet<String>,
    pub menu: Option<ProviderMenu>,
    pub paint: PaintTracker,
}

pub(super) struct ManageSection<'a> {
    /// Collapse/menu/element key (`provider` or `FREE_GROUP_KEY`, `picker-sections.ts`).
    pub(super) category: String,
    /// Underlying provider id (`"opencode"` for the free section).
    pub(super) provider_id: String,
    pub(super) free: bool,
    pub(super) models: Vec<&'a Model>,
}

impl Pickers {
    /// Opens Manage models with an empty search, its field taking the keys.
    pub fn open_manage(&mut self) {
        #[cfg(target_arch = "wasm32")]
        let was_open = self.manage.is_some();
        let mut search = TextEdit::new("");
        search.focused = true;
        self.manage = Some(Manage {
            search,
            collapsed: HashSet::new(),
            menu: None,
            paint: PaintTracker::default(),
        });
        #[cfg(target_arch = "wasm32")]
        if !was_open {
            split_bridge::note_opened();
        }
    }

    pub fn close_manage(&mut self) {
        self.manage = None;
        #[cfg(target_arch = "wasm32")]
        split_bridge::cancel_and_wake();
    }

    /// Every model the query finds by provider, name or id (`manage.tsx:48-68`,
    /// `provider-group.tsx`), grouped by provider in Desktop's order with Console workspace
    /// providers kept together and free models split into a section of their own, last.
    fn manage_sections(&self) -> Vec<ManageSection<'_>> {
        let query_text = self.manage.as_ref().map_or("", |m| m.search.text.as_str());
        #[cfg(target_arch = "wasm32")]
        let Some(query) = split_bridge::query_new(query_text) else {
            return Vec::new();
        };
        #[cfg(not(target_arch = "wasm32"))]
        let query = search::Query::new(query_text);
        let mut models: Vec<&Model> = self
            .catalog
            .models
            .iter()
            .filter(|m| !m.is_speed())
            .filter(|m| query_matches(&query, &[m.group.as_ref(), m.name.as_ref(), m.id()]))
            .collect();
        models.sort_by(|a, b| cmp_models(a, b));
        let mut groups: Vec<(String, Vec<&Model>)> = Vec::new();
        for m in models {
            match groups.last_mut() {
                Some((p, list)) if p.as_str() == m.provider() => list.push(m),
                _ => groups.push((m.provider().to_owned(), vec![m])),
            }
        }
        #[cfg(target_arch = "wasm32")]
        let split = split_bridge::split_free_models(groups);
        #[cfg(not(target_arch = "wasm32"))]
        let split = opencode_kit::model::split_free_models(groups);
        #[cfg(target_arch = "wasm32")]
        let managed = split_bridge::console_provider_ids(self);
        #[cfg(not(target_arch = "wasm32"))]
        let managed = self.console_provider_ids();
        let first_managed = split
            .groups
            .iter()
            .position(|g| managed.contains(&g.category));
        let mut sections: Vec<ManageSection<'_>> = Vec::new();
        for (idx, group) in split.groups.iter().enumerate() {
            if !managed.contains(&group.category) {
                sections.push(ManageSection {
                    category: group.category.clone(),
                    provider_id: group.items[0].provider().to_owned(),
                    free: false,
                    models: group.items.clone(),
                });
                continue;
            }
            if Some(idx) != first_managed {
                continue;
            }
            for mg in split
                .groups
                .iter()
                .filter(|g| managed.contains(&g.category))
            {
                sections.push(ManageSection {
                    category: mg.category.clone(),
                    provider_id: mg.items[0].provider().to_owned(),
                    free: false,
                    models: mg.items.clone(),
                });
            }
        }
        if let Some(free) = split.free {
            let provider_id = free.items[0].provider().to_owned();
            sections.push(ManageSection {
                category: free.category,
                provider_id,
                free: true,
                models: free.items,
            });
        }
        sections
    }

    pub(super) fn set_manage_shown_direct(&mut self, keys: Vec<String>, shown: bool) {
        self.prefs
            .set_visibility(keys.iter().map(String::as_str), shown);
    }

    pub(super) fn set_manage_shown(&mut self, keys: Vec<String>, shown: bool) {
        #[cfg(target_arch = "wasm32")]
        split_bridge::set_manage_shown(self, keys, shown);
        #[cfg(not(target_arch = "wasm32"))]
        self.set_manage_shown_direct(keys, shown);
    }
}

#[inline]
fn query_matches(query: &search::Query, fields: &[&str]) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        split_bridge::query_score(query, fields).is_some()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        query.score(fields).is_some()
    }
}

#[inline]
fn cmp_models(a: &Model, b: &Model) -> std::cmp::Ordering {
    #[cfg(target_arch = "wasm32")]
    {
        split_bridge::cmp_provider_rank(a, b).then_with(|| split_bridge::newest_first(a, b))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        host::cmp_provider_rank(a, b).then_with(|| super::order::newest_first(a, b))
    }
}

#[inline]
pub(super) fn is_model_visible(pk: &Pickers, m: &Model) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        split_bridge::visible(pk, m)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        pk.visible(m)
    }
}

fn dismiss_menu(pk: &mut Pickers, tx: &mut Tx) {
    let _ = ui::close_menu(pk, false, tx);
}

// Associated functions only (no `self` receiver): the `wasm32` blanket impl covers every
// `S: 'static`, so method-call autoref on `&S` / `&mut S` would select the reference type itself
// and trigger E0521. Call sites use explicit UFCS `<S as ManageHost>::...`.
trait ManageHost: 'static + Sized {
    fn pickers_ref(s: &Self) -> Option<&Pickers>;
    fn with_pickers_mut(s: &mut Self, f: impl FnOnce(&mut Pickers));
    fn with_pickers_mut_or<R>(s: &mut Self, default: R, f: impl FnOnce(&mut Pickers) -> R) -> R;
    fn knobs_ref(s: &Self) -> Option<&Knobs>;
    fn model_actions(s: &Self) -> Vec<ModelAction>;
    fn run_model_action(s: &mut Self, action: ModelAction, tx: &mut Tx);
    fn wire_search_edit(field: El) -> El;
    fn menu_scrim(key: String, close: fn(&mut Pickers, &mut Tx)) -> El;
}

#[cfg(target_arch = "wasm32")]
impl<S: 'static> ManageHost for S {
    fn pickers_ref(s: &Self) -> Option<&Pickers> { split_bridge::pickers(s) }
    fn with_pickers_mut(s: &mut Self, f: impl FnOnce(&mut Pickers)) { split_bridge::with_pickers_mut(s, f); }
    fn with_pickers_mut_or<R>(s: &mut Self, default: R, f: impl FnOnce(&mut Pickers) -> R) -> R { split_bridge::with_pickers_mut_or(s, default, f) }
    fn knobs_ref(s: &Self) -> Option<&Knobs> { split_bridge::knobs(s) }
    fn model_actions(s: &Self) -> Vec<ModelAction> { split_bridge::model_actions(s) }
    fn run_model_action(s: &mut Self, action: ModelAction, tx: &mut Tx) { split_bridge::run_model_action(s, action, tx); }
    fn wire_search_edit(field: El) -> El { split_bridge::wire_search_edit(field) }
    fn menu_scrim(key: String, close: fn(&mut Pickers, &mut Tx)) -> El { split_bridge::menu_scrim(key, close) }
}

#[cfg(not(target_arch = "wasm32"))]
impl<S: PickerHost> ManageHost for S {
    fn pickers_ref(s: &Self) -> Option<&Pickers> { Some(<S as PickerHost>::pickers(s)) }
    fn with_pickers_mut(s: &mut Self, f: impl FnOnce(&mut Pickers)) { f(<S as PickerHost>::pickers_mut(s)); }
    fn with_pickers_mut_or<R>(s: &mut Self, _default: R, f: impl FnOnce(&mut Pickers) -> R) -> R { f(<S as PickerHost>::pickers_mut(s)) }
    fn knobs_ref(s: &Self) -> Option<&Knobs> { Some(<S as PickerHost>::knobs(s)) }
    fn model_actions(s: &Self) -> Vec<ModelAction> { <S as PickerHost>::picker_model_actions(s) }
    fn run_model_action(s: &mut Self, action: ModelAction, tx: &mut Tx) { <S as PickerHost>::picker_model_action(s, action, tx); }
    fn wire_search_edit(field: El) -> El { field.on_edit_opt(|s: &mut S| s.pickers_mut().manage_search_mut()) }
    fn menu_scrim(key: String, close: fn(&mut Pickers, &mut Tx)) -> El {
        pop::scrim_with::<S>(key, |s: &S| s.knobs(), move |s: &mut S, tx: &mut Tx| close(s.pickers_mut(), tx))
    }
}

mod layer_ops {
    use std::collections::HashSet;

    use opencode_ui::palette::Pal;
    use opencode_ui::popover::ViewportWindow;
    use rune::{El, Key, Tx};

    use super::super::{ModelAction, Pickers};
    use super::{ManageHost, ManageSection, ui};

    pub(super) struct RowsWindow<'a> {
        pub(super) rows_top: f32,
        pub(super) window: ViewportWindow,
        pub(super) active_drag_key: Option<&'a str>,
    }

    pub(super) trait LayerOps {
        fn pickers(&self) -> Option<&Pickers>;
        fn wire_search(&self, field: El) -> El;
        fn header(
            &self,
            p: &Pal,
            sec: &ManageSection<'_>,
            open: bool,
            searching: bool,
            menu: Option<(Option<usize>, Vec<String>)>,
        ) -> El;
        fn rows<'a>(
            &self,
            p: &Pal,
            sec: &ManageSection<'a>,
            view: RowsWindow<'_>,
            mounted_keys: &mut HashSet<&'a str>,
        ) -> El;
        fn model_actions(&self) -> Vec<ModelAction>;
        fn connect(&self, p: &Pal) -> El;
        fn wire_dialog(&self, dialog: El) -> El;
    }

    const _: Option<&dyn LayerOps> = None;

    impl<S: ManageHost> LayerOps for S {
        fn pickers(&self) -> Option<&Pickers> { <S as ManageHost>::pickers_ref(self) }
        fn wire_search(&self, field: El) -> El {
            S::wire_search_edit(field)
                .on_input_change(|s: &mut S, _: &mut Tx| {
                    <S as ManageHost>::with_pickers_mut(s, |pk| {
                        // Clear any open inline-portaled provider menu so filtering out its section never
                        // leaves a hidden menu consuming Escape.
                        if let Some(m) = pk.manage.as_mut() {
                            m.menu = None;
                        }
                    });
                })
                .on_input_key(|s: &mut S, ev, tx: &mut Tx| {
                    if ev.key != Key::Escape
                        || <S as ManageHost>::pickers_ref(s).is_none_or(|pk| {
                            pk.manage.as_ref().is_some_and(|m| m.search.is_composing())
                        })
                    {
                        return false;
                    }
                    <S as ManageHost>::with_pickers_mut_or(s, false, |pk| {
                        if ui::close_menu(pk, true, tx) {
                            return true;
                        }
                        tx.instant();
                        pk.close_manage();
                        true
                    })
                })
        }
        fn header(
            &self,
            p: &Pal,
            sec: &ManageSection<'_>,
            open: bool,
            searching: bool,
            menu: Option<(Option<usize>, Vec<String>)>,
        ) -> El {
            super::header::<S>(self, p, sec, open, searching, menu)
        }
        fn rows<'a>(
            &self,
            p: &Pal,
            sec: &ManageSection<'a>,
            view: RowsWindow<'_>,
            mounted_keys: &mut HashSet<&'a str>,
        ) -> El {
            super::rows(
                self,
                p,
                &sec.category,
                &sec.models,
                view.rows_top,
                view.window,
                view.active_drag_key,
                mounted_keys,
            )
        }
        fn model_actions(&self) -> Vec<ModelAction> { <S as ManageHost>::model_actions(self) }
        fn connect(&self, p: &Pal) -> El { super::connect::<S>(p) }
        fn wire_dialog(&self, dialog: El) -> El {
            dialog.modal(true, |s: &mut S| <S as ManageHost>::with_pickers_mut(s, Pickers::close_manage))
        }
    }
}

#[inline(never)]
fn layer_inner(s: &dyn layer_ops::LayerOps, p: &Pal) -> Vec<El> {
    let Some(pk) = s.pickers() else {
        return Vec::new();
    };
    let Some(m) = &pk.manage else {
        return Vec::new();
    };
    let sections = pk.manage_sections();
    let searching = !m.search.text.trim().is_empty();

    let field = s.wire_search(ui::search_field_face(p, &m.search));
    let search_el = ui::search_row(p, field);
    let window = ui::viewport_window(&sections, &m.collapsed, searching);

    let mut body = col()
        .key("manage-models-list")
        .w_full()
        .px(8.0)
        .pb(8.0)
        .gap(ui::SECTION_GAP);
    if sections.is_empty() {
        body = body.child(ui::empty_state(p, searching, &m.search.text));
    }
    let active_drag_key = m.paint.active_key();
    let mut mounted_keys: HashSet<&str> = HashSet::new();
    let mut y = 0.0_f32;
    for (idx, sec) in sections.iter().enumerate() {
        if idx > 0 {
            y += ui::SECTION_GAP;
        }
        let open = searching || !m.collapsed.contains(&sec.category);
        let menu = m
            .menu
            .as_ref()
            .filter(|menu| menu.provider == sec.category)
            .map(|menu| (menu.active, ui::section_menu_keys(pk, sec)));
        let header_el = s.header(p, sec, open, searching, menu);
        let rows_el = open.then(|| {
            let rows_top = y + ui::SECTION_HEADER_H + ui::SECTION_MODELS_TOP_H;
            s.rows(
                p,
                sec,
                layer_ops::RowsWindow {
                    rows_top,
                    window,
                    active_drag_key,
                },
                &mut mounted_keys,
            )
        });
        y += ui::SECTION_HEADER_H
            + if open {
                ui::SECTION_MODELS_CHROME_H + sec.models.len() as f32 * ui::MANAGE_ROW_H
            } else {
                0.0
            };
        body = body.child(ui::section_frame(p, &sec.category, header_el, rows_el));
    }
    m.paint.retain_keys(|k| mounted_keys.contains(k));

    let connect_btn = s
        .model_actions()
        .contains(&ModelAction::Connect)
        .then(|| s.connect(p));
    let dialog = s.wire_dialog(ui::dialog_shell(p, search_el, body, connect_btn));
    ui::modal_layers(p, dialog)
}

#[inline(never)]
fn layer_impl<S: ManageHost>(s: &S, p: &Pal) -> Vec<El> {
    layer_inner(s, p)
}

/// The scrim and the dialog over the window while Manage models is open.
pub fn layer<S: PickerHost>(s: &S, p: &Pal) -> Vec<El> {
    #[cfg(target_arch = "wasm32")]
    {
        split_bridge::layer(s, p)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        layer_impl(s, p)
    }
}

/// A provider's header (`provider-group.tsx:222-270`, `manage.css:34-60`): icon, name, chevron to
/// the right of the name, and an `outline-dots` menu trigger pinned 16 pt from the end.
fn header<S: ManageHost>(
    s: &S,
    p: &Pal,
    sec: &ManageSection<'_>,
    open: bool,
    searching: bool,
    menu: Option<(Option<usize>, Vec<String>)>,
) -> El {
    let category = sec.category.as_str();
    let fold = category.to_owned();
    let mut trigger = ui::header_trigger_face(p, sec, open);
    if !searching {
        trigger =
            trigger
                .hover(p.hover)
                .press(p.pressed)
                .on_press(move |s: &mut S, tx: &mut Tx| {
                    tx.instant();
                    <S as ManageHost>::with_pickers_mut(s, |pk| {
                        let Some(m) = pk.manage.as_mut() else {
                            return;
                        };
                        if !m.collapsed.remove(&fold) {
                            m.collapsed.insert(fold.clone());
                        }
                    });
                });
    }
    let menu_id = category.to_owned();
    let key_id = category.to_owned();
    let mut more = ui::more_button_face(p, category, menu.is_some())
        .on_key(move |s: &mut S, ev, tx: &mut Tx| {
            <S as ManageHost>::with_pickers_mut_or(s, false, |pk| ui::trigger_menu_key(pk, &key_id, ev, tx))
        })
        .on_press(move |s: &mut S, tx: &mut Tx| {
            <S as ManageHost>::with_pickers_mut(s, |pk| ui::toggle_menu(pk, &menu_id, tx));
        });
    if let Some((active, keys)) = menu {
        let scrim = S::menu_scrim(format!("manage-menu-dismiss-{category}"), dismiss_menu)
            .a11y_hidden()
            .press_on_down()
            .on_secondary_press(|s: &mut S, _: rune::PointerPress, tx: &mut Tx| {
                <S as ManageHost>::with_pickers_mut(s, |pk| dismiss_menu(pk, tx));
            });
        let menu = provider_menu::<S>(s, p, category, active, keys)
            .escape_band(EscapeBand::POPOVER)
            .on_escape(|s: &mut S, tx: &mut Tx| {
                <S as ManageHost>::with_pickers_mut(s, |pk| {
                    let _ = ui::close_menu(pk, true, tx);
                });
            });
        more = more
            .portal(opencode_ui::portal::POPOVERS, scrim)
            .portal(opencode_ui::portal::POPOVERS, menu);
    }
    ui::header_row(trigger, more)
}

/// The provider header's `⋯` menu (`provider-group.tsx:251-269`): Enable all / Disable all models.
fn provider_menu<S: ManageHost>(
    s: &S,
    p: &Pal,
    provider: &str,
    active: Option<usize>,
    keys: Vec<String>,
) -> El {
    let Some(knobs) = <S as ManageHost>::knobs_ref(s) else {
        return rune::el();
    };
    let key_provider = provider.to_owned();
    let key_models = keys.clone();
    let option = |idx: usize, key: &str, label: &str, shown: bool| {
        let pick_provider = provider.to_owned();
        let pick_keys = keys.clone();
        pop::option_tx(
            p,
            MENU,
            Opt::new(key, label)
                .role("menuitem")
                .active(active == Some(idx)),
            move |s: &mut S, tx: &mut Tx| <S as ManageHost>::with_pickers_mut(s, |pk| ui::hover_menu(pk, idx, tx)),
            move |s: &mut S, tx: &mut Tx| {
                <S as ManageHost>::with_pickers_mut(s, |pk| {
                    ui::apply_menu_pick(pk, &pick_provider, &pick_keys, shown, tx);
                });
            },
        )
        .focusable(true)
        .focus_inset(p)
        .on_focus_change(move |s: &mut S, focused: bool, tx: &mut Tx| {
            if focused {
                <S as ManageHost>::with_pickers_mut(s, |pk| ui::sync_menu_active(pk, idx, tx));
            } else {
                tx.live_only();
            }
        })
    };
    let surface = pop::surface::<S>(
        p,
        MENU,
        ui::menu_surface_key(provider),
        opencode_i18n::t!("common.moreOptions"),
    )
    .on_key(move |s: &mut S, ev, tx: &mut Tx| {
        <S as ManageHost>::with_pickers_mut_or(s, false, |pk| ui::menu_key(pk, &key_provider, &key_models, ev, tx))
    });
    let opt0 = option(
        0,
        ui::MENU_KEYS[0],
        opencode_i18n::t!("settings.models.enableAll"),
        true,
    );
    let opt1 = option(
        1,
        ui::MENU_KEYS[1],
        opencode_i18n::t!("settings.models.disableAll"),
        false,
    );
    ui::finish_provider_menu(knobs, provider, surface, opt0, opt1)
}

/// A provider's models (`manage.tsx:74-99`, `manage.css:73-91`): 8 pt sides & bottom inset, a
/// 0.5 pt top rule, 4 pt gap, then 36 pt rows each flipping its switch. Offscreen rows collapse
/// into exact-height spacers while mounted rows memoize individually and keep `record_rect` live.
#[allow(clippy::too_many_arguments)]
fn rows<'a, S: ManageHost>(
    s: &S,
    p: &Pal,
    category: &str,
    models: &[&'a Model],
    rows_top: f32,
    window: pop::ViewportWindow,
    active_drag_key: Option<&str>,
    mounted_keys: &mut HashSet<&'a str>,
) -> El {
    let mut list = col().key("rows").w_full().pt(4.0);
    let Some(pk) = <S as ManageHost>::pickers_ref(s) else {
        return ui::rows_wrap(p, list);
    };
    let mut skipped: Option<(usize, usize)> = None;
    for (idx, m) in models.iter().enumerate() {
        let row_y = rows_top + idx as f32 * ui::MANAGE_ROW_H;
        if window.contains(row_y, ui::MANAGE_ROW_H) || active_drag_key == Some(m.key.as_ref()) {
            if let Some((first, count)) = skipped.take() {
                list = list.child(ui::gap_el(category, first, count));
            }
            mounted_keys.insert(m.key.as_ref());
            list = list.child(memo_manage_row::<S>(p, m, is_model_visible(pk, m)));
        } else {
            match &mut skipped {
                Some((_, count)) => *count += 1,
                None => skipped = Some((idx, 1)),
            }
        }
    }
    if let Some((first, count)) = skipped.take() {
        list = list.child(ui::gap_el(category, first, count));
    }
    ui::rows_wrap(p, list)
}

fn memo_manage_row<S: ManageHost>(p: &Pal, m: &Model, shown: bool) -> El {
    let hash = ui::row_hash(TypeId::of::<S>(), p, m.key.as_ref(), m.name.as_ref(), shown);
    // `rune::memo` assigns its ID as the root element's key, preserving `manage-*`.
    with_prefixed_key("manage-", m.key.as_ref(), |key| {
        rune::memo(key, hash, || build_manage_row::<S>(p, m, shown))
    })
}

#[inline(never)]
fn manage_row_shell(p: &Pal, name: &str) -> El {
    row()
        .role("switch")
        .label(name.to_owned())
        .w_full()
        .h(ui::MANAGE_ROW_H)
        .px(8.0)
        .gap(12.0)
        .center_y()
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .hover(p.hover)
        .press(p.pressed)
        .child(
            text(name.to_owned())
                .font(UI_MED)
                .color(p.text)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
}

fn build_manage_row<S: ManageHost>(p: &Pal, m: &Model, shown: bool) -> El {
    let key: Rc<str> = Rc::from(m.key.as_ref());
    let layout_key = key.clone();
    // Omit drag-to-paint under touch so diagonal swipes pan and fling-stop taps don't toggle;
    // lock to horizontal otherwise so the first vertical swipe on a hybrid screen still pans.
    let drag = if !opencode_ui::style::touch_controls() {
        let drag_key = key.clone();
        Some(DragHandler::new(move |s: &mut S, d, tx: &mut Tx| {
            <S as ManageHost>::with_pickers_mut(s, |pk| {
                ui::paint_drag(pk, &drag_key, shown, d, tx)
            });
        }))
    } else {
        None
    };
    let toggle = move |s: &mut S, tx: &mut Tx| {
        <S as ManageHost>::with_pickers_mut(s, |pk| {
            if tx.press_point().is_some()
                && !tx.touch_tap()
                && let Some(m) = pk.manage.as_mut()
                && m.paint.suppresses_click()
            {
                let _ = m.paint.step(PaintEvent::ClickConsumed);
                return;
            }
            tx.instant();
            pk.set_manage_shown(vec![key.to_string()], !shown);
        });
    };
    let mut item = manage_row_shell(p, m.name.as_ref())
        .checked(shown)
        .on_layout_tx(move |s: &mut S, rect, tx: &mut Tx| {
            if let Some(m) = <S as ManageHost>::pickers_ref(s).and_then(|pk| pk.manage.as_ref()) {
                m.paint.record_rect(&layout_key, rect);
            }
            tx.live_only();
        })
        .on_press(toggle.clone());
    let mut switch = rune_kit::Switch::new(shown)
        .web()
        .label(m.name.to_string())
        .hide_label()
        .on_toggle_tx(toggle)
        .build(&opencode_ui::palette::kit(p))
        .key("switch");
    if let Some(handler) = drag {
        item = item.on_drag_handler(handler.clone()).touch_drag_axis(true);
        switch = switch.on_drag_handler(handler).touch_drag_axis(true);
    }
    item.child(switch)
}

/// The header's `button-v2` neutral at size small with its plus (`manage.tsx:107-109`): it
/// closes Manage models and hands Connect to the host.
#[allow(deprecated)]
fn connect<S: ManageHost>(p: &Pal) -> El {
    rune_kit::Button::new(ModelAction::Connect.label())
        .size(rune_kit::ButtonSize::Small)
        .icon(&ic::PLUS)
        .on_press(|s: &mut S, tx: &mut Tx| {
            tx.instant();
            <S as ManageHost>::with_pickers_mut(s, Pickers::close_manage);
            <S as ManageHost>::run_model_action(s, ModelAction::Connect, tx);
        })
        .build(&opencode_ui::palette::kit(p))
        .key("manage-models-connect")
        .mr(-2.0)
}
