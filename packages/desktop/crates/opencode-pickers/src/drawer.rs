//! The pickers in a narrow window (and the agent picker on touch composers): drawers from the
//! window's foot ([`opencode_ui::sheet`]) in place of the model dialog and the agent and effort menus.
//!
//! - **Models** (`ModelSelectorDrawer`, `select-dialog.tsx:309-471`, the narrow `ModelList`):
//!   Search models on the base surface, each provider's models as Settings › Models draws a
//!   provider (a header with its chevron, mark and name over a card of 48 pt rows, the picked
//!   one checked at its end), then Manage models and Connect an integration as 40 pt buttons.
//! - **Agent and effort** (`editor.tsx:1114-1180`, `mobileDrawer`): their choices as rows of a
//!   raised card, the picked one checked.

use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Elevate as _, Pal};
use opencode_ui::popover as pop;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, TextStyle, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::menu::CloseReason;
use super::overlay::Guard;
use super::{FAVORITES, FREE, Item, Kind, ModelAction, PickerHost, RECENT};

/// A row's name (`settings-row-title`): 13 / 16 at 440.
const ROW: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0);
/// A provider's name (`settings-models-group-title`): 13 / 16 at 530.
const GROUP: TextStyle = TextStyle::new(13.0, 530.0).lh(16.0);
/// `button-v2` normal: 13 / 20 at 530.
const BUTTON: TextStyle = TextStyle::new(13.0, 530.0).lh(20.0);
/// A menu drawer's rows (`text-[13px] font-[440] leading-[var(--line-height-base)]`).
const MENU: TextStyle = TextStyle::new(13.0, 440.0).lh(24.0);

pub const SHEET: &str = "picker-drawer";

/// The open picker's drawer, in a window `win_h` tall.
pub fn layer<S: PickerHost>(s: &S, p: &Pal, win_h: f32) -> Vec<El> {
    let Some(kind) = s.pickers().open() else { return Vec::new() };
    let content = if kind == Kind::Model { models(s, p) } else { menu(s, p, kind) };
    if s.pickers().embedded_scope().is_some() {
        // A touch that began on one drawer must not finish on another composer's scrim.
        let key = format!("{SHEET}-{}", s.pickers().menu.target().anchor(kind));
        opencode_ui::sheet::sheet(p, &key, false, win_h, win_h, content, dismiss::<S, true>)
    } else {
        opencode_ui::sheet::sheet(p, SHEET, false, win_h, win_h, content, dismiss::<S, false>)
    }
}

/// The sheet takes a function pointer. `EMBEDDED` identifies the composer type
/// that mounted it, `s` is the live host and `tx` carries the focus return.
fn dismiss<S: PickerHost, const EMBEDDED: bool>(s: &mut S, tx: &mut Tx) {
    if s.pickers().embedded_scope().is_some() == EMBEDDED
        && s.pickers().open().is_some_and(|kind| s.picker_uses_drawer(kind))
    {
        tx.instant();
        s.close_picker_with(CloseReason::Escape, tx);
    }
}

fn models<S: PickerHost>(s: &S, p: &Pal) -> El {
    let pk = s.pickers();
    let field = pop::search_field(p, "picker-search", &pk.search, opencode_i18n::t!("dialog.model.search.placeholder"))
        .label_static(opencode_i18n::t!("dialog.model.search.placeholder"))
        .on_edit_opt(pk.guard().search::<S>())
        .on_input_change(pk.guard().press(|s: &mut S, _| s.pickers_mut().query_changed()))
        .on_input_key(pk.guard().keys::<S>(true));
    // `text-input-v2` on the base surface: 28 tall, 6 pt corners, the query 8 in.
    let search = row()
        .key("picker-drawer-search")
        .w_full()
        .h(28.0)
        .pl(8.0)
        .pr(8.0)
        .center_y()
        .radius(6.0)
        .fill(p.bg_base)
        .elevate(p.raised)
        .child(field);
    let searching = !s.pickers().search.text.trim().is_empty();
    let selected = pk.standard_key(&s.picker_current(Kind::Model));
    // Favorites and recent entries have already been removed from the provider
    // groups. A side drawer still needs those rows to select the initial model.
    let items: Vec<Item> = s.picker_items().into_iter()
        .filter(|i| pk.embedded_scope().is_some() || (i.group != FAVORITES && i.group != RECENT))
        .collect();
    let mut groups = col().key("picker-drawer-groups").w_full().gap(12.0).pt(4.0).pb(16.0);
    let mut at = 0;
    while at < items.len() {
        let group = items[at].group.clone();
        let end = items[at..].iter().position(|i| i.group != group).map_or(items.len(), |n| at + n);
        groups = groups.child(provider(s, p, &items[at..end], &selected, searching));
        at = end;
    }
    if items.is_empty() {
        groups = groups.child(el().key("picker-empty").w_full().h(120.0).center().child(text(opencode_i18n::t!("dialog.model.empty")).font(opencode_ui::style::UI).color(p.muted)));
    }
    let actions = pk.embedded_scope().is_none().then(|| {
        s.picker_model_actions().into_iter().rev().fold(
            col().key("picker-drawer-actions").w_full().gap(8.0), |c, a| c.child(action::<S>(p, a)),
        )
    });
    col()
        .key("picker-drawer-models")
        .w_full()
        .shrink()
        .min_h(0.0)
        .gap(8.0)
        .child(
            col()
                .key("picker-drawer-list")
                .w_full()
                .shrink()
                .min_h(0.0)
                .child(col().w_full().pt(1.0).pb(12.0).child(search))
                // `settings-panel`: no bar, as Desktop hides it (`select-dialog.tsx:174-178`, `settings.css:593-607`).
                .child(opencode_ui::scroller::scroller("picker-drawer-scroll").hidden(col().w_full().shrink().min_h(0.0), groups)),
        )
        .children(actions)
}

mod provider_ops {
    use opencode_ui::palette::Pal;
    use rune::{El, Tx};

    use super::super::{PickerHost, Pickers};

    pub(super) trait ProviderOps {
        fn pickers(&self) -> &Pickers;
        fn provider_mark(&self, p: &Pal, provider: &str) -> Option<El>;
        fn wire_toggle(&self, header: El, fold: String) -> El;
        fn wire_pick(&self, opt: El, pick: String) -> El;
    }

    const _: Option<&dyn ProviderOps> = None;

    impl<S: PickerHost> ProviderOps for S {
        fn pickers(&self) -> &Pickers { <S as PickerHost>::pickers(self) }
        fn provider_mark(&self, p: &Pal, provider: &str) -> Option<El> { self.picker_provider_mark(p, provider) }
        fn wire_toggle(&self, header: El, fold: String) -> El {
            header.on_press(<S as PickerHost>::pickers(self).guard().press(move |s: &mut S, tx: &mut Tx| {
                tx.instant();
                super::toggle_collapsed(s.pickers_mut(), &fold);
            }))
        }
        fn wire_pick(&self, opt: El, pick: String) -> El {
            opt.on_press(<S as PickerHost>::pickers(self).guard().press(move |s: &mut S, tx| s.choose_picker_tx(&pick, tx)))
        }
    }
}

#[inline(never)]
fn toggle_collapsed(pk: &mut super::Pickers, fold: &str) {
    if !pk.collapsed_providers.remove(fold) {
        pk.collapsed_providers.insert(fold.to_owned());
        pk.hover = super::hover::Hover::fresh();
    }
}

#[inline(never)]
fn provider_inner(s: &dyn provider_ops::ProviderOps, p: &Pal, items: &[Item], selected: &str, searching: bool) -> El {
    let first = &items[0];
    let fold = first.group.clone();
    let open = searching || !s.pickers().collapsed_providers.contains(&fold);
    let mark_id = if first.group == FREE { "opencode" } else { first.group.as_str() };
    let mark = match mark_id {
        FAVORITES | RECENT => None,
        provider => s.provider_mark(p, provider),
    };
    let name = if first.group == FREE {
        opencode_i18n::t!("provider.connect.opencode.freeName").to_owned()
    } else if first.heading.is_empty() {
        first.group.clone()
    } else {
        first.heading.clone()
    };
    let chevron = opencode_ui::style::turn_icon(
        icon(&ic::CHEVRON_DOWN, 14.0).key("chevron").color(p.icon_muted),
        if open { 0.0 } else { -std::f32::consts::FRAC_PI_2 },
    )
    .mirror_in_rtl()
    .a11y_hidden();
    let button_label = (!searching).then(|| format!("{name} models"));
    let mut header = row()
        .key("header")
        .w_full()
        .h(28.0)
        .py(4.0)
        .pl(4.0)
        .pr(8.0)
        .gap(4.0)
        .center_y()
        .radius(6.0)
        .child(row().size(20.0, 20.0).center().child(chevron))
        .child(row().gap(8.0).center_y().children(mark).child(text(name).font(GROUP).color(p.text)));
    if let Some(label) = button_label {
        header = s.wire_toggle(
            header
                .role("button")
                .expanded(open)
                .label(label)
                .focus_default(p)
                .hover(p.hover)
                .press(p.pressed),
            fold,
        );
    }
    let n = items.len();
    let card = open.then(|| {
        items.iter().enumerate().fold(
            col().key("card").w_full().radius(8.0).fill(p.layer1).box_shadow(Pal::ring_in(p.border_muted)),
            |card, (i, item)| {
                let pick = item.key.clone();
                let starred = s.pickers().prefs.is_favorite(&item.key);
                let corners = [if i == 0 { 8.0 } else { 0.0 }, if i == 0 { 8.0 } else { 0.0 }, if i + 1 == n { 8.0 } else { 0.0 }, if i + 1 == n { 8.0 } else { 0.0 }];
                let opt = s.wire_pick(
                    with_prefixed_key("option-", item.key.as_str(), |k| row().key(k))
                        .role("option")
                        .label(item.label.clone())
                        .w_full()
                        .h(48.0)
                        .px(12.0)
                        .gap(16.0)
                        .center_y()
                        .corners(corners)
                        .hover(p.hover),
                    pick,
                );
                let mut opt = opt
                    .child(row().key("name").grow(1.0).shrink().min_w(0.0).gap(6.0).center_y()
                        .child(text(item.label.clone()).font(ROW).color(p.text).truncate().shrink().min_w(0.0))
                        // The drawer leaves Favorites out, so every favorite shows its star here.
                        .children(starred.then(|| super::dialog::favorite_star(p))))
                    .children((item.key == selected).then(|| icon(&ic::CHECK, 14.0).color(p.icon)));
                if starred {
                    opt = opt.description_static(opencode_i18n::t!("rune.model.favorited"));
                }
                card.child(opt).children((i + 1 < n).then(|| el().h(0.5).mx(12.0).fill(p.border)))
            },
        )
    });
    with_prefixed_key("provider-", first.group.as_str(), |k| col().key(k))
        .w_full()
        .gap(12.0)
        .pb(if open { 12.0 } else { 0.0 })
        .child(header)
        .children(card)
}

/// A provider's section (`settings-models-provider`): its collapsible header over a `catalog` card.
/// Active searches keep matching sections expanded without altering `collapsed_providers`.
fn provider<S: PickerHost>(s: &S, p: &Pal, items: &[Item], selected: &str, searching: bool) -> El {
    provider_inner(s, p, items, selected, searching)
}

/// Manage models or Connect an integration: `Button` ghost, 40 tall, its icon then its words.
fn action<S: PickerHost>(p: &Pal, a: ModelAction) -> El {
    let glyph = match a {
        ModelAction::Connect => &ic::PLUS,
        ModelAction::Manage => &ic::OUTLINE_SLIDERS,
    };
    row()
        .key(match a {
            ModelAction::Connect => "picker-drawer-connect",
            ModelAction::Manage => "picker-drawer-manage",
        })
        .role("button")
        .label(a.label())
        .w_full()
        .h(40.0)
        .px(11.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .hover(p.hover)
        .on_press(move |s: &mut S, tx: &mut Tx| {
            if !Guard::MAIN_MODEL.current(s.pickers()) { return; }
            tx.instant();
            s.close_picker(false);
            match a {
                ModelAction::Manage => s.pickers_mut().open_manage(),
                ModelAction::Connect => s.picker_model_action(a, tx),
            }
        })
        .child(icon(glyph, 16.0).color(p.icon))
        .child(text(a.label()).font(BUTTON).color(p.text))
}

/// Scroll viewport key for a picker rendered in the bottom-sheet drawer.
pub(crate) const fn menu_scroll_key(kind: Kind) -> &'static str {
    match kind {
        Kind::Agent => "picker-drawer-agent-scroll",
        Kind::Effort => "picker-drawer-effort-scroll",
        Kind::Speed => "picker-drawer-speed-scroll",
        Kind::Model => "picker-drawer-scroll",
        Kind::Project => "picker-scroll",
    }
}

/// The agent's, effort's, or speed's choices as a drawer's card (`session-mobile-view-options`' look).
fn menu<S: PickerHost>(s: &S, p: &Pal, kind: Kind) -> El {
    let selected = s.picker_current(kind);
    let pk = s.pickers();
    let options = col().key("picker-drawer-options").w_full().gap(2.0).padding(2.0);
    let options = if pk.embedded_scope().is_some() {
        options.key(format!("picker-{}", pk.menu.target().anchor(kind)))
            .focusable(true).tab_index(-1).no_focus_ring().on_key(pk.guard().keys::<S>(false))
    } else { options };
    let list = s.picker_items().into_iter().fold(
        options,
        |list, item| {
            let pick = item.key.clone();
            let on = item.key == selected;
            list.child(
                with_prefixed_key("option-", item.key.as_str(), |k| row().key(k))
                    .role("option")
                    .label(item.label.clone())
                    .w_full()
                    .min_h(44.0)
                    .py(4.0)
                    .pl(12.0)
                    .pr(8.0)
                    .gap(8.0)
                    .center_y()
                    .radius(4.0)
                    .focusable(true)
                    .focus_inset(p)
                    .fill(if on { p.pressed } else { rune::Color::TRANSPARENT })
                    .hover(if on { rune::Color::TRANSPARENT } else { p.hover })
                    .on_press(pk.guard().press(move |s: &mut S, tx| s.choose_picker_tx(&pick, tx)))
                    .child(text(item.label.clone()).font(MENU).color(p.text).truncate().grow(1.0).shrink().min_w(0.0))
                    .children(on.then(|| icon(&ic::CHECK, 16.0).color(p.icon_muted).ml(4.0))),
            )
        },
    );
    // Keep the rounded clip on the inner scroll viewport: on the card it would clip `p.raised`'s
    // outer shadow and ring. No bar, matching `models()` and `narrow-more-options`.
    let viewport = col().w_full().shrink().min_h(0.0).clip_rounded(6.0);
    col()
        .key("picker-drawer-menu")
        .w_full()
        .shrink()
        .min_h(0.0)
        .radius(6.0)
        .fill(if p.dark { p.layer1 } else { p.bg_base })
        .elevate(p.raised)
        .child(opencode_ui::scroller::scroller(menu_scroll_key(kind)).hidden(viewport, list))
}
