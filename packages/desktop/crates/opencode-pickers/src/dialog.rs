//! The model picker: Desktop's `DialogSelectModel` (`providers/models/select-dialog.tsx:629-1124`,
//! `select-dialog.css`), a dialog centred over the scrim rather than a popover on the composer.
//!
//! - **The dialog** (`select-dialog.css:40-45`, `shell/commands/dialog.css:6-12`): 480 wide
//!   and 480 tall, less 24 and 96 in a small window, 12 pt corners on `bg-base`, floating.
//! - **The search** (`select-dialog.css:49-96`): Search models, with Connect an integration and
//!   Manage models at its end, and a hairline under it.
//! - **The list** (`select-dialog.css:98-187`): Favorites, Recent, then each provider, under
//!   headers that stick for the whole list; 28 pt rows with the check before the name, and on
//!   the lit row its effort, "Default ›", whose flyout ([`super::flyout`]) opens beside it.

use std::any::TypeId;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use opencode_kit::model::{effort_label, is_default_effort};
use opencode_search::case_fold::{contains_fold, lower_query};
use opencode_ui::palette::{Elevate as _, Pal};
use opencode_ui::popover::{self as pop, LIST};
use opencode_ui::style::UI;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{ColorSpan, El, Icon, Span, Spring, Transition, Tx, col, el, icon, rich, row, text};
use rune_theme_opencode::icons as ic;
use rustc_hash::FxHasher;

use super::fold::{self, Fold};
use super::{FAVORITES, FREE, Item, Kind, ModelAction, PickerHost, Pickers, WorkspaceRole, flyout, hover, workspace};

/// `<Dialog size="large" fit>` (`select-dialog.tsx`): the large size, 32 short of a narrower window
/// and 96 short of a shorter one (the scrim's padding). It fits its rows up to the size's
/// height, its top edge where the full-height dialog's would be (`dialog.css:166-176`).
const SIZE: opencode_ui::dialog::DialogSize = opencode_ui::dialog::DialogSize::Large;
/// `search-list-empty`: "No model results" in the middle of 120 pt.
const EMPTY_H: f32 = 120.0;
/// `model-dialog-variant`: the lit row's effort is at most 120 wide.
const VARIANT_W: f32 = 120.0;
/// The favorite star after a model's name: smaller than the 16 pt slot, so it sits at the
/// name's cap height rather than over it.
const STAR: f32 = 12.0;

static STAR_FILLED: Icon = Icon {
    name: "star-filled",
    view: 16.0,
    body: r#"<path d="M8 2.25L9.85 6L13.98 6.6L10.99 9.52L11.69 13.63L8 11.69L4.31 13.63L5.01 9.52L2.02 6.6L6.15 6Z" fill="currentColor" stroke="currentColor" stroke-linejoin="round"/>"#,
};

/// A favorite model's star, where it isn't already under Favorites (a search lists each model
/// under its provider). Desktop's dialog shows no mark here, so a search can't tell which of a
/// model's providers is the favorite without opening its flyout; this mark is Rune's addition.
pub(super) fn favorite_star(p: &Pal) -> El {
    icon(&STAR_FILLED, STAR).key("favorite").color(p.icon_muted)
}

/// The scrim, the dialog and the lit model's flyout, while the model picker is open.
pub fn layer<S: PickerHost>(s: &S, p: &Pal) -> Vec<El> {
    let flyout = flyout::view(s, p);
    let has_flyout = flyout.is_some();
    // A press on the scrim closes it and hands focus back to the composer, as Desktop's picker
    // does on an outside click.
    let scrim = col().key("picker-model-scrim").absolute(0.0, 0.0).w_full().h_full().px(16.0).py(48.0).center()
        .fill(p.scrim)
        .transition(Transition::none())
        // Omit the scrim's implicit modal `dialog` role (avoiding a nested dialog around
        // `picker-model`) while keeping `.modal_tx` here for outside-click dismissal and flyout
        // hover tracking.
        .role("none")
        .focusable(false)
        .on_press(|s: &mut S, tx: &mut Tx| {
            tx.instant();
            s.close_picker(true);
        })
        // Desktop's dialog: Tab cycles its search, Connect and Manage; Escape or a press outside
        // closes it and the composer takes the keys back. The modal is the scrim rather than the
        // dialog, as Desktop's overlay holds both, so the pointer over the scrim still reaches the
        // flyout's watch (`hover::watch`) and the flyout drawn after it.
        .escape_band(rune::EscapeBand::MODAL)
        .modal_tx(true, |s: &mut S, tx: &mut Tx| {
            tx.instant();
            if s.pickers().header_menu.is_open() {
                workspace::dispatch_header_menu(s, workspace::HeaderMenuEvent::Close, tx);
            } else {
                s.close_picker(true);
            }
        })
        // The size's box holds the fitting dialog at its top; the room under it is the scrim's.
        .child(col().key("picker-model-box").w_full().max_w(SIZE.width(f32::INFINITY)).h(SIZE.height(f32::INFINITY)).shrink().min_h(0.0).child(dialog(s, p, has_flyout)));
    let mut out = vec![hover::watch::<S>(scrim)];
    out.extend(flyout);
    out
}

mod dialog_ops {
    use opencode_ui::palette::Pal;
    use rune::{El, Tx};

    use super::super::{ModelAction, PickerHost, Pickers, flyout, hover, workspace};

    pub(super) trait DialogOps {
        fn pickers(&self) -> &Pickers;
        fn flyout_active(&self) -> bool;
        fn picker_active(&self) -> Option<String>;
        fn model_actions(&self) -> Vec<ModelAction>;
        fn model_action(&self, p: &Pal, action: ModelAction) -> El;
        fn wire_search_field(&self, field: El) -> El;
        fn wire_dialog(&self, dialog: El) -> El;
        fn list(&self, p: &Pal) -> El;
        fn wire_model_row(&self, row: El, key: &str) -> El;
    }

    const _: Option<&dyn DialogOps> = None;

    impl<S: PickerHost> DialogOps for S {
        fn pickers(&self) -> &Pickers { <S as PickerHost>::pickers(self) }
        fn flyout_active(&self) -> bool { flyout::active_option_key(self).is_some() }
        fn picker_active(&self) -> Option<String> { <S as PickerHost>::picker_active(self) }
        fn model_actions(&self) -> Vec<ModelAction> { self.picker_model_actions() }
        fn model_action(&self, p: &Pal, action: ModelAction) -> El { super::model_action::<S>(p, action) }
        fn wire_search_field(&self, field: El) -> El {
            field
                .on_edit(|s: &mut S| &mut s.pickers_mut().search)
                .on_input_change(|s: &mut S, _: &mut Tx| s.pickers_mut().query_changed())
                .on_input_key(|s: &mut S, ev, tx| s.picker_key(ev, tx) || s.picker_search_key(ev, tx))
                .on_focus_change(|s: &mut S, focused: bool, tx: &mut Tx| {
                    if focused && <S as PickerHost>::pickers(s).hover.is_composing() {
                        s.pickers_mut().hover.set_ime_preedit("");
                        tx.instant();
                    }
                })
        }
        fn wire_dialog(&self, dialog: El) -> El {
            dialog
                // Presses on its own space stay in it, off the scrim.
                .on_press(|_: &mut S| {})
                .on_key(workspace::header_menu_key::<S>)
        }
        fn list(&self, p: &Pal) -> El { super::list::<S>(self, p) }
        fn wire_model_row(&self, row: El, key: &str) -> El {
            let pick = key.to_owned();
            let row = row.on_press(move |s: &mut S, tx: &mut Tx| s.choose_picker_tx(&pick, tx));
            hover::row::<S>(row, key).children(flyout::anchor(self, key))
        }
    }
}

#[inline(never)]
fn dialog_inner(s: &dyn dialog_ops::DialogOps, p: &Pal, has_flyout: bool) -> El {
    let pk = s.pickers();
    // Keep `active_descendant` scoped to the controlled `picker-options` listbox; while navigating
    // `#effort-flyout`, focus and `active_descendant` live on the flyout `menu` itself.
    let flyout_active = has_flyout && s.flyout_active();
    let preedit = (flyout_active && !pk.search.focused).then(|| pk.hover.ime_preedit()).flatten();
    let active_desc = (!flyout_active)
        .then(|| s.picker_active().map(|k| ["option-", k.as_str()].concat()))
        .flatten();
    let placeholder = if preedit.is_some() { "" } else { opencode_i18n::t!("dialog.model.search.placeholder") };
    let mut field = pop::search_field(p, "picker-search", &pk.search, placeholder)
        .label_static(opencode_i18n::t!("dialog.model.search.placeholder"))
        .role("combobox")
        .has_popup(rune::HasPopup::Listbox)
        .auto_complete(rune::AutoComplete::List)
        .expanded(true)
        .controls("picker-options");
    if flyout_active {
        // Keep the OS/web IME active at `#picker-search` while `#effort-flyout` holds focus so
        // CJK/dead-key compositions route through `App::on_ime` -> `PickerHost::picker_ime`.
        field = field.ime_cursor();
    }
    if let Some(id) = active_desc {
        field = field.active_descendant(id);
    }
    let glass = opencode_ui::glass::is_active();
    let field = s.wire_search_field(field);
    let field = if glass && preedit.is_some() { field.opacity(0.0) } else { field };
    let mut search_slot = row().key("picker-search-slot").grow(1.0).shrink().min_w(0.0).h_full().center_y().child(field);
    if let Some(pre) = preedit {
        let (a, b) = pk.search.range();
        let mut shown = String::with_capacity(pk.search.text.len() - (b - a) + pre.len());
        shown.push_str(&pk.search.text[..a]);
        shown.push_str(pre);
        shown.push_str(&pk.search.text[b..]);
        search_slot = search_slot.child(
            row()
                .key("picker-search-preedit")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .center_y()
                .fill(if glass { rune::Color::TRANSPARENT } else { p.bg_base })
                .transition(Transition::none())
                .inert()
                .a11y_hidden()
                .child(
                    rich(shown, vec![Span::new(a, a + pre.len()).underline(p.text)])
                        .key("text")
                        .font(UI.lh(20.0))
                        .color(p.text)
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .truncate(),
                ),
        );
    }
    let trailing: Vec<El> = s.model_actions().into_iter().map(|a| s.model_action(p, a)).collect();
    let dlg = col()
        .key("picker-model")
        .role("dialog")
        .a11y_modal()
        .label_static(opencode_i18n::t!("dialog.model.select.title"))
        .w_full()
        .shrink()
        .min_h(0.0)
        .radius(LIST.radius());
    let dlg = if opencode_ui::glass::is_active() {
        opencode_ui::glass::apply_menu(dlg)
    } else {
        dlg.fill(p.bg_base).elevate(p.overlay)
    };
    s.wire_dialog(
        dlg.transition(Transition::none())
            .motion(Spring::NONE)
            .instant_changes(),
    )
    .child(
        col()
            .w_full()
            .shrink()
            .min_h(0.0)
            .clip_rounded(LIST.radius())
            .child(pop::search_row(p, "picker-search-row", search_slot, trailing))
            .child(s.list(p)),
    )
}

fn dialog<S: PickerHost>(s: &S, p: &Pal, has_flyout: bool) -> El {
    dialog_inner(s, p, has_flyout)
}

/// Exact total height of `items` under `stuck_headers`, used to clamp stale scroll windows when
/// filtering shrinks the list before the scroll reset commits.
fn exact_list_height(pk: &Pickers, items: &[Item], has_ws_header: bool) -> f32 {
    if items.is_empty() {
        return LIST.inset + EMPTY_H;
    }
    let mut h = LIST.inset;
    let mut count = 0usize;
    let mut group = "";
    let mut shut = false;
    for item in items {
        if item.group != group {
            let content_h = if has_ws_header && item.workspace == Some(WorkspaceRole::Lead) {
                workspace::lead_header_height(item)
            } else {
                pop::HEADER_H
            };
            h += LIST.head + content_h + if count == 0 { 0.0 } else { LIST.row_gap };
            count += 1;
            group = &item.group;
            shut = fold::of(pk, group) == Fold::Shut;
        }
        if shut {
            continue;
        }
        h += LIST.row_h + if count == 0 { 0.0 } else { LIST.row_gap };
        count += 1;
    }
    h
}

/// The results under its search, as tall as their rows up to the dialog's height.
fn list<S: PickerHost>(s: &S, p: &Pal) -> El {
    let pk = s.pickers();
    let items = s.picker_items();
    let active = s.picker_active();
    let selected = pk.standard_key(&s.picker_current(Kind::Model));
    let ws_header = s.picker_workspace_header();
    let flyout_model = pk.hover.flyout_model();
    let max_vp_h = (SIZE.height(f32::INFINITY) - (pop::SEARCH_H + 2.0 * LIST.inset + 1.0)).max(240.0);
    let total_h = exact_list_height(pk, &items, ws_header.is_some());
    let mut list = pop::List::new("picker-options", LIST)
        .role("listbox")
        .label(opencode_i18n::t!("dialog.model.select.title"))
        .stuck_headers(p);
    if let Some(window) = pop::ViewportWindow::read_if_overflow("picker-scroll", "picker-options", total_h, max_vp_h) {
        list = list.windowed(window);
    }
    let mut group = "";
    let mut shut = false;
    for (at, item) in items.iter().enumerate() {
        let mut is_first_in_group = false;
        if item.group != group {
            let heading = if item.heading.is_empty() { item.group.as_str() } else { item.heading.as_str() };
            let key = ["group-", item.group.as_str()].concat();
            let state = fold::of(pk, &item.group);
            shut = state == Fold::Shut;
            let toggle = |name: &str| {
                let count = items[at..].iter().take_while(|i| i.group == item.group).count();
                let id = item.group.clone();
                fold::face(p, name, count, !shut, pop::HEADER, p.faint)
                    .on_press(move |s: &mut S, tx: &mut Tx| fold::toggle(s, &id, tx))
            };
            if item.workspace == Some(WorkspaceRole::Lead)
                && let Some(info) = ws_header.as_ref()
            {
                let first_row_key = Some(if shut { key.clone() } else { ["option-", item.key.as_str()].concat() });
                let title = (state != Fold::Fixed).then(|| toggle(workspace::lead_title(item)));
                let h = workspace::lead_header_height(item);
                list.custom_header(p, key, workspace::lead_header(s, p, info, item, title, first_row_key), h);
            } else if state == Fold::Fixed {
                list.header(p, key, heading);
            } else {
                list.custom_header(p, key, toggle(heading), pop::HEADER_H);
            }
            group = &item.group;
            is_first_in_group = true;
        }
        if shut {
            continue;
        }
        let lit = active.as_deref() == Some(item.key.as_str());
        let has_flyout = flyout_model == Some(item.key.as_str());
        let pin = has_flyout || (is_first_in_group && ws_header.is_some() && item.workspace == Some(WorkspaceRole::Lead));
        let is_selected = item.key == selected;
        let query = &pk.search.text;
        list.option_lazy(lit, pin, || memo_model_row(s, p, item, lit, is_selected, query, has_flyout));
    }
    if items.is_empty() {
        list.other(el().key("picker-empty").w_full().h(EMPTY_H).center().transition(Transition::none())
            .child(text(opencode_i18n::t!("dialog.model.empty")).font(UI).color(p.muted)), EMPTY_H);
    }
    list.slide(s.knobs(), p, &pk.search.text);
    list.on_scroll_offset(hover::watch_scroll(s));
    hover::scroll::<S>(list.build("picker-scroll", f32::MAX).shrink().min_h(0.0))
}

struct ModelRowInputs {
    lit: bool,
    selected: bool,
    starred: bool,
    mark: Option<Range<usize>>,
    budget: Option<(String, bool)>,
    effort: Option<String>,
}

fn memo_model_row<S: PickerHost>(
    s: &S,
    p: &Pal,
    item: &Item,
    lit: bool,
    selected: bool,
    query: &str,
    has_flyout: bool,
) -> El {
    let starred = item.group != FAVORITES && s.pickers().prefs.is_favorite(&item.key);
    let budget = s.model_budget(&item.key);
    let effort = lit.then(|| {
        let raw = s.model_effort(&item.key).unwrap_or_default();
        if is_default_effort(&raw) { opencode_i18n::t!("common.default").to_owned() } else { effort_label(&raw) }
    });
    let mark = search_match(&item.label, query);
    let mut h = FxHasher::default();
    (TypeId::of::<S>(), p.theme, p.generation, p.dark, p.forced, p.readable, opencode_ui::glass::stamp()).hash(&mut h);
    (opencode_i18n::locale().id(), opencode_i18n::direction() as u8).hash(&mut h);
    (item.key.as_str(), item.label.as_str(), item.group.as_str(), item.note.as_str(), item.free, item.latest).hash(&mut h);
    (lit, selected, starred, has_flyout).hash(&mut h);
    (
        mark.as_ref().map(|r| (r.start, r.end)),
        budget.as_ref().map(|(label, reached)| (label.as_str(), *reached)),
        effort.as_deref(),
    )
        .hash(&mut h);
    let inputs = ModelRowInputs { lit, selected, starred, mark, budget, effort };
    // `rune::memo` assigns its ID as the root element's key, preserving `option-*` lookups.
    with_prefixed_key("option-", item.key.as_str(), |key| {
        rune::memo(key, h.finish(), || model_row(s, p, item, inputs))
    })
}

#[inline(never)]
fn model_row_inner(s: &dyn dialog_ops::DialogOps, p: &Pal, item: &Item, inputs: ModelRowInputs) -> El {
    let ModelRowInputs { lit, selected, starred, mark, budget, effort } = inputs;
    let name = text(&item.label);
    let name = if let Some(r) = mark
        && r.start < r.end
        && let (Ok(start), Ok(end)) = (u32::try_from(r.start), u32::try_from(r.end))
    {
        name.color_spans_shared(Rc::from([ColorSpan::new(start, end, p.accent)]))
    } else {
        name
    };
    // The Free group's header already says so (`select-dialog.tsx:1136`).
    let show_free_badge = item.free && item.group != FREE;
    let words = row().key("name").grow(1.0).shrink().min_w(0.0).gap(6.0).center_y()
        .child(name.key("label").font(UI).color(p.text).shrink().truncate())
        .children(starred.then(|| favorite_star(p)))
        .children((!item.note.is_empty()).then(|| text(&item.note).key("note").font(UI).color(p.faint).shrink().truncate()))
        .children(show_free_badge.then(|| pop::badge(p, opencode_i18n::t!("model.tag.free"))))
        .children(item.latest.then(|| pop::badge(p, opencode_i18n::t!("model.tag.latest"))));
    let variant = effort.as_ref().map(|label| {
        row().key("variant").shrink().min_w(0.0).max_w(VARIANT_W).center_y()
            .child(text(label.as_str()).font(UI).color(p.muted).shrink().truncate())
            .child(icon(&ic::CHEVRON_RIGHT, pop::SLOT).mirror_in_rtl().color(p.icon_muted).offset(0.0, 0.5))
    });
    // `Role::ListBoxOption` is a leaf in Rune's accessibility tree, so include budget, provider
    // note, tags, and current effort in the row's accessible description.
    let mut desc_parts: Vec<&str> = Vec::new();
    if starred {
        desc_parts.push(opencode_i18n::t!("rune.model.favorited"));
    }
    if !item.note.is_empty() {
        desc_parts.push(&item.note);
    }
    if show_free_badge {
        desc_parts.push(opencode_i18n::t!("model.tag.free"));
    }
    if item.latest {
        desc_parts.push(opencode_i18n::t!("model.tag.latest"));
    }
    if let Some(label) = effort.as_deref() {
        desc_parts.push(label);
    }
    if let Some((label, _)) = budget.as_ref() {
        desc_parts.push(label.as_str());
    }
    let mut r = row()
        .role("option")
        .label(item.label.clone())
        .checked(selected)
        .transition(Transition::none())
        .h(LIST.row_h)
        .w_full()
        .pl(LIST.pad_l)
        .pr(LIST.pad_r)
        .gap(LIST.gap)
        .center_y()
        .radius(LIST.row_radius)
        .child(row().key("check").size(pop::SLOT, pop::SLOT).center().children(selected.then(|| icon(&ic::CHECK, pop::SLOT).color(p.icon))))
        .child(words)
        .children((!lit).then_some(budget.as_ref()).flatten().map(|(label, reached)|
            text(label.clone()).font(UI).color(if *reached { p.v2.danger.fg } else { p.faint })))
        .children(variant);
    if !desc_parts.is_empty() {
        r = r.description(desc_parts.join(", "));
    }
    // The pointer on it, and its hover change (not `on_hover`: its commit would animate the
    // highlight from row to row), are the flyout's (`hover::row`).
    s.wire_model_row(r, &item.key)
}

/// A model's row (`select-dialog.tsx:911-979`, `select-dialog.css:177-218`): its check slot, its
/// name with the query marked, its provider after it in Favorites and Recent, Free and Latest,
/// and on the lit row the effort it would run with and a chevron. A press picks it.
fn model_row<S: PickerHost>(s: &S, p: &Pal, item: &Item, inputs: ModelRowInputs) -> El {
    model_row_inner(s, p, item, inputs)
}

/// Where the query first shows in a model's name, ignoring case: the one stretch Desktop's
/// `SearchHighlight` marks (`search-list.tsx:385-411`). None when it isn't there as typed, or
/// when lowercasing moves the name's offsets.
fn search_match(name: &str, query: &str) -> Option<std::ops::Range<usize>> {
    let query = query.trim();
    // All-ASCII fast path: `to_lowercase` is `to_ascii_lowercase` there, so an in-place ASCII
    // case-insensitive scan finds the same first stretch without lowercasing two `String`s per row.
    if name.is_ascii() && query.is_ascii() {
        let (hay, needle) = (name.as_bytes(), query.as_bytes());
        if needle.is_empty() {
            return None;
        }
        return hay.windows(needle.len()).position(|w| w.eq_ignore_ascii_case(needle)).map(|at| at..at + needle.len());
    }
    let needle = lower_query(query);
    if needle.is_empty() {
        return None;
    }
    let needle: &str = &needle;
    // Skip `name.to_lowercase()` allocation on unmatched rows while keeping exact Unicode
    // byte-length parity (including `İ`, `K`, and contextual `Σ`) on hits.
    if !contains_fold(name, needle) {
        return None;
    }
    let hay = name.to_lowercase();
    if hay.len() != name.len() {
        return None;
    }
    hay.find(needle).map(|at| at..at + needle.len())
}

/// A `ghost-muted` button at the search's end (`select-dialog.tsx:1010-1034`): it closes the
/// dialog and opens Manage models, or hands Connect to the host. Its tooltip sits above it
/// (`Tooltip placement="top" gutter={4}`).
fn model_action<S: PickerHost>(p: &Pal, action: ModelAction) -> El {
    let (key, glyph) = match action {
        ModelAction::Connect => ("picker-connect", &ic::PLUS),
        ModelAction::Manage => ("picker-manage", &ic::OUTLINE_SLIDERS),
    };
    pop::search_button::<S>(p, key, glyph, action.label(), move |s: &mut S, tx: &mut Tx| {
        tx.instant();
        s.close_picker(false);
        match action {
            ModelAction::Manage => s.pickers_mut().open_manage(),
            ModelAction::Connect => s.picker_model_action(action, tx),
        }
    })
    .help_above()
}
