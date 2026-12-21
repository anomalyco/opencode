//! The lit model's flyout beside its row in the model dialog (`select-dialog.tsx:1057-1121`,
//! `select-dialog.css:226-245`): Default and each of its efforts, the one it would run with
//! checked, then Favorite (or Unfavorite) with its shortcut, then what the model is. Resting on
//! the row opens it ([`super::hover`]); picking an effort picks the model with it. It appears at
//! once, 160 pt wide, 6 pt past the dialog's edge (`LIST.inset + 6 pt` from the row's end) with its first option level with the row
//! (`placeFlyout`, `select-dialog-machine.ts:348-359`).

use opencode_kit::model::{effort_label, is_default_effort};
use opencode_ui::palette::Pal;
use opencode_ui::popover::{self as pop, MENU};
use opencode_ui::style::UI;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Align, Color, El, Key, KeyEvent, Side, TextStyle, Transition, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::hover::ModelHover;
use super::{Kind, PickerHost, Pickers};

/// `FLYOUT_WIDTH_PX` floor; expands up to `MAX_W` so longer localized labels fit cleanly.
const W: f32 = 160.0;
const MAX_W: f32 = 240.0;
/// Horizontal viewport margin kept on both sides when capping width or sliding inward.
const MARGIN: f32 = 8.0;
/// Distance from the row's end to the flyout's near edge: clears the dialog's `LIST.inset`
/// (6 pt) plus a 6 pt air gap so the two `0.5 pt` outer elevation rings never collide at
/// `dialog.right` (intentionally fixes official `select-dialog-machine.ts` `FLYOUT_GAP_PX = 6`).
const GAP: f32 = pop::LIST.inset + 6.0;
/// The model stats that close it: 11 on 16 (`select-dialog.css:238-244`).
const STATS: TextStyle = TextStyle::new(11.0, 440.0).lh(16.0);

/// The flyout's actions, for any [`PickerHost`].
pub trait EffortFlyout: PickerHost + Sized + 'static {
    /// Opens the model `key`'s flyout beside its row, or closes it when it's open.
    fn toggle_effort_flyout(&mut self, key: &str) {
        self.pin_effort_flyout(key, &mut Tx::default());
        self.pickers_mut().search.focused = true;
    }

    /// Picks the model `key` with `effort` ("" for its default).
    fn choose_effort(&mut self, key: &str, effort: &str, tx: &mut Tx) {
        self.pickers_mut().stage_effort(key, effort);
        self.choose_picker_tx(key, tx);
    }
}

impl<S: PickerHost + 'static> EffortFlyout for S {}

/// What the flyout hangs from, inside the model row `key` while its flyout is open: a line
/// across the row 2 pt above it, so the flyout's first option, 2 pt into it, lands level with
/// the row.
pub fn anchor<S: PickerHost>(s: &S, key: &str) -> Option<El> {
    (s.pickers().hover.flyout_model() == Some(key) && s.pickers().open() == Some(Kind::Model)).then_some(())?;
    Some(el().key("effort-anchor").pin(Some(0.0), Some(-MENU.inset), Some(0.0), None).h(0.0).transition(Transition::none()))
}

#[inline(never)]
fn active_option_key_in(pk: &Pickers) -> Option<String> {
    let flyout = pk.hover.flyout_model().filter(|_| pk.open() == Some(Kind::Model))?;
    let i = pk.hover.option()?;
    let model = pk.catalog.models.find_first_key(flyout)?;
    if i == 0 { return Some("effort-default".to_owned()); }
    model.effort_levels().nth(i - 1).map(|v| format!("effort-{v}"))
        .or_else(|| pk.embedded_scope().is_none().then(|| "effort-favorite".to_owned()))
}

/// Element key of the keyboard-highlighted option inside `#effort-flyout` (`effort-default`,
/// `effort-<variant>`, or `effort-favorite`), wired as `active_descendant` on `#effort-flyout`
/// while keyboard focus sits on the flyout `menu`.
#[inline]
pub fn active_option_key<S: PickerHost>(s: &S) -> Option<String> {
    active_option_key_in(s.pickers())
}

mod flyout_ops {
    use opencode_ui::palette::Pal;
    use opencode_ui::popover::{self as pop, MENU};
    use rune::{El, Tx};

    use super::super::hover::{self, ModelHover};
    use super::super::{PickerHost, PickerItems, Pickers};
    use super::EffortFlyout;

    pub(super) struct ItemSpec<'a> {
        pub(super) lit: Option<&'a str>,
        pub(super) id: &'a str,
        pub(super) role: &'static str,
        pub(super) checked: Option<bool>,
        pub(super) label: &'a str,
        pub(super) end: El,
    }

    pub(super) enum ItemAction {
        ChooseEffort { key: String, effort: String },
        ToggleFavorite { key: String },
    }

    pub(super) trait FlyoutOps {
        fn pickers(&self) -> &Pickers;
        fn picker_items(&self) -> PickerItems;
        fn model_effort(&self, key: &str) -> Option<String>;
        fn model_budget(&self, key: &str) -> Option<(String, bool)>;
        fn item(&self, p: &Pal, spec: ItemSpec<'_>, action: ItemAction) -> El;
        fn surface(&self, p: &Pal, label: &'static str) -> El;
        fn wire_menu(&self, menu: El) -> El;
        fn wrap_flyout(&self, menu: El) -> El;
    }

    const _: Option<&dyn FlyoutOps> = None;

    impl<S: PickerHost> FlyoutOps for S {
        fn pickers(&self) -> &Pickers { <S as PickerHost>::pickers(self) }
        fn picker_items(&self) -> PickerItems { <S as PickerHost>::picker_items(self) }
        fn model_effort(&self, key: &str) -> Option<String> { <S as PickerHost>::model_effort(self, key) }
        fn model_budget(&self, key: &str) -> Option<(String, bool)> { <S as PickerHost>::model_budget(self, key) }
        fn item(&self, p: &Pal, spec: ItemSpec<'_>, action: ItemAction) -> El {
            super::item::<S>(p, spec, <S as PickerHost>::pickers(self).guard(), move |s: &mut S, tx: &mut Tx| {
                match &action {
                    ItemAction::ChooseEffort { key, effort } => s.choose_effort(key, effort, tx),
                    ItemAction::ToggleFavorite { key } => {
                        tx.instant();
                        // The row moves between Favorites and its group, so the flyout would be left beside nothing.
                        s.toggle_favorite(key, true);
                        s.model_flyout_dismissed(tx);
                    }
                }
            })
        }
        fn surface(&self, p: &Pal, label: &'static str) -> El { pop::surface::<S>(p, MENU, "effort-flyout", label) }
        fn wire_menu(&self, menu: El) -> El {
            menu.on_focus_change(|s: &mut S, focused: bool, tx: &mut Tx| {
                if !focused && <S as PickerHost>::pickers(s).hover.option().is_some() {
                    s.pickers_mut().hover.clear_option();
                    tx.instant();
                }
            })
            .on_key(super::menu_key::<S>)
        }
        fn wrap_flyout(&self, menu: El) -> El { hover::flyout_for::<S>(<S as PickerHost>::pickers(self).guard(), menu) }
    }
}

#[inline(never)]
fn view_inner(s: &dyn flyout_ops::FlyoutOps, p: &Pal) -> Option<El> {
    let pk = s.pickers();
    let flyout = pk.hover.flyout_model().filter(|_| pk.open() == Some(Kind::Model))?;
    if !s.picker_items().iter().any(|it| it.key == flyout) {
        return None;
    }
    let model = pk.catalog.models.find_first_key(flyout)?;
    let keyed = active_option_key_in(pk);
    let lit = keyed.as_deref().or_else(|| pk.hover.lit());
    let now = s.model_effort(flyout).unwrap_or_default();
    let mut list = col().key("effort-options").w_full().py(MENU.inset);
    if let Some((label, reached)) = s.model_budget(flyout) {
        list = list.child(text(label).font(UI).color(if reached { p.v2.danger.fg } else { p.muted }).padding(8.0)).child(separator(p, "budget-rule"));
    }
    let measure = |text: &str, style| rune::text::measure(text, &[], style, None).0;
    let row_chrome = 2.0 * MENU.inset + MENU.pad_l + MENU.pad_r + 8.0;
    let mut flyout_w = W;
    // A model without efforts still lists Default, its only option.
    for effort in std::iter::once(String::new()).chain(model.variants.iter().filter(|v| !is_default_effort(v)).cloned()) {
        let default = is_default_effort(&effort);
        let label = if default { opencode_i18n::t!("common.default").to_owned() } else { effort_label(&effort) };
        flyout_w = flyout_w.max(row_chrome + measure(&label, UI) + pop::SLOT);
        let id = format!("effort-{}", if default { "default" } else { effort.as_str() });
        let is_checked = if default { is_default_effort(&now) } else { effort == now };
        let check = icon(&ic::CHECK, pop::SLOT).color(p.icon);
        let indicator = row().key("indicator").size(pop::SLOT, pop::SLOT).center().children(is_checked.then_some(check));
        let key = flyout.to_owned();
        let spec = flyout_ops::ItemSpec { lit, id: &id, role: "menuitemradio", checked: Some(is_checked), label: &label, end: indicator };
        list = list.child(s.item(p, spec, flyout_ops::ItemAction::ChooseEffort { key, effort }));
    }
    if pk.embedded_scope().is_none() {
        list = list.child(separator(p, "effort-separator"));
        let favorite = if pk.prefs.is_favorite(flyout) { opencode_i18n::t!("dialog.model.unfavorite") } else { opencode_i18n::t!("dialog.model.favorite") };
        let fav_caps = opencode_ui::keymap::base::Bind::Favorite.keycaps();
        flyout_w = flyout_w.max(row_chrome + measure(favorite, UI) + opencode_ui::keycap::chord_width(&fav_caps, opencode_ui::keycap::Size::Sm));
        let key = flyout.to_owned();
        let fav_lit = lit == Some("effort-favorite");
        let fav_spec = flyout_ops::ItemSpec { lit, id: "effort-favorite", role: "menuitem", checked: None, label: favorite, end: keycaps(p, fav_caps, fav_lit) };
        list = list.child(s.item(p, fav_spec, flyout_ops::ItemAction::ToggleFavorite { key }));
    }
    list = list.child(separator(p, "details-separator"));
    let context = pk.catalog.limits.get(&model.key).copied().unwrap_or(0);
    let summary = opencode_i18n::t!("model.details.summary", provider = &*model.group, context = compact(context));
    flyout_w = flyout_w.max(2.0 * (12.0 + MENU.inset) + measure(&summary, STATS));
    let max_w = rune::memo::layout("picker-model-scrim")
        .filter(|r| r[2] > 0.0)
        .map_or(MAX_W, |r| MAX_W.min((r[2] - 2.0 * MARGIN).max(0.0)));
    let flyout_w = flyout_w.ceil().clamp(W.min(max_w), max_w);
    list = list.child(details(p, model, summary));
    let mut menu = s.wire_menu(
        s.surface(p, opencode_i18n::t!("ui.promptInput.chooseVariant"))
            .w(flyout_w)
            .focusable(true)
            .tab_index(-1)
            .no_focus_ring()
            .focus_return("picker-search"),
    );
    if let Some(id) = keyed {
        menu = menu.active_descendant(id);
    }
    let menu = s.wrap_flyout(menu.child(list));
    let mut placed = menu.anchored("effort-anchor", Side::Right, Align::Start, GAP).anchored_round();
    // Match Official `placeFlyout` (`select-dialog-machine.ts:554-572`): keep full flyout width
    // and slide inward over the dialog layer when neither side has room (instead of shrinking
    // `max_width` via `anchored_fit`).
    if let Some(dx) = slide_inward_dx(flyout_w) {
        placed = placed.offset(dx, 0.0).offset_motion(rune::Anim::INSTANT);
    }
    Some(placed)
}

/// The flyout, when one is open.
pub fn view<S: PickerHost>(s: &S, p: &Pal) -> Option<El> {
    view_inner(s, p)
}

/// Routes keys while `#effort-flyout` holds focus: picker/flyout navigation runs first, and plain
/// typing or Backspace/Delete returns focus to `#picker-search` so filtering works identically.
fn menu_key<S: PickerHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let ext = tx.key_modifier_state();
    let plain = !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && !ev.mods.logo && !ext.hyper() && !ext.xkb_meta();
    if s.pickers().hover.is_composing() {
        return plain;
    }
    if s.picker_key(ev, tx) {
        return true;
    }
    let typing = plain
        && match &ev.key {
            Key::Text(t) => !t.is_empty() && !t.chars().any(char::is_control),
            Key::Backspace | Key::Delete => true,
            _ => false,
        };
    if typing {
        if s.pickers().hover.option().is_some() {
            s.flyout_event(super::hover::machine::Event::Keyboard { id: None }, tx);
            s.pickers_mut().hover.suppress_reopen();
        }
        let pk = s.pickers_mut();
        pk.search.focused = true;
        pk.search.key(ev, None);
        pk.query_changed();
        tx.focus("picker-search", false);
        tx.instant();
        return true;
    }
    s.picker_search_key(ev, tx)
}

/// Horizontal slide needed when neither side of `"effort-anchor"` fits `w` inside the dialog
/// layer (`select-dialog-machine.ts:560-564`). Returns `None` when Rune's default `anchored`
/// placement already matches `placeFlyout`.
fn slide_inward_dx(w: f32) -> Option<f32> {
    let row = rune::memo::layout("effort-anchor")?;
    let layer = rune::memo::layout("picker-model-scrim")?;
    let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
    let (l_left, l_right) = (layer[0], layer[0] + layer[2]);
    let end = if rtl { row[0] - GAP - w } else { row[0] + row[2] + GAP };
    let start = if rtl { row[0] + row[2] + GAP } else { row[0] - GAP - w };
    let fits = |x: f32| x >= l_left + MARGIN && x + w <= l_right - MARGIN;
    let over = end.clamp(l_left + MARGIN, (l_right - MARGIN - w).max(l_left + MARGIN));
    let target_x = if fits(end) { end } else if fits(start) { start } else { over };
    let placed_x = if rtl {
        if end < MARGIN && start + w <= l_right - MARGIN { start } else { end.max(MARGIN) }
    } else if end + w > l_right - MARGIN && start >= MARGIN {
        start
    } else {
        end.max(MARGIN)
    };
    let dx = (target_x + 0.5).floor() - (placed_x + 0.5).floor();
    (dx.abs() >= 0.5).then_some(dx)
}

/// A `menu-v2-item` (`menu.css:35-161`): 28 pt, 12 pt before its words and 6 after, 4 pt
/// corners, on the hover overlay while the pointer is on it, inside the flyout's 2 pt inset.
fn item<S: PickerHost>(
    p: &Pal,
    spec: flyout_ops::ItemSpec<'_>,
    guard: super::overlay::Guard,
    press: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let flyout_ops::ItemSpec { lit, id, role, checked, label, end } = spec;
    let press = guard.clone().press(press);
    let option = id.to_owned();
    let lit = lit == Some(id);
    let mut r = row().key(id.to_owned()).role(role).label(label.to_owned()).h(MENU.row_h).w_full().pl(MENU.pad_l).pr(MENU.pad_r).gap(8.0).center_y().radius(MENU.row_radius)
        .fill(if lit { p.hover } else { Color::TRANSPARENT })
        .transition(Transition::none())
        .on_hover_change(move |s: &mut S, inside, tx: &mut Tx| {
            tx.instant();
            if guard.current(s.pickers()) { super::hover::option_hovered(s, &option, inside); }
        })
        .on_press(press)
        .child(text(label.to_owned()).key("label").font(UI).color(p.text).grow(1.0).shrink().min_w(0.0).truncate())
        .child(end);
    if let Some(c) = checked {
        r = r.checked(c);
    }
    with_prefixed_key(id, "-inset", |k| row().key(k)).w_full().px(MENU.inset).child(r)
}

/// Full-width single-device-pixel hairline with 4 pt breathing room above and below so an
/// adjacent hovered row's pill never visually doubles against a thick 1 pt bar.
fn separator(p: &Pal, key: &str) -> El {
    rune::hairline(p.border_muted).key(key.to_owned()).w_full().my(4.0)
}

/// Favorite's shortcut as Compact Square keycap chips.
fn keycaps(p: &Pal, caps: Vec<String>, lit: bool) -> El {
    let tone = if lit { opencode_ui::keycap::Tone::Selected } else { opencode_ui::keycap::Tone::Row };
    opencode_ui::keycap::chord(p, caps, opencode_ui::keycap::Size::Sm, tone)
}

/// `ModelDetails` compact and standalone (`details.tsx:150-172`): its provider and context
/// window, then what it reads and whether it calls tools, 12 pt in, 8 above and below.
fn details(p: &Pal, model: &super::Model, summary: String) -> El {
    let abilities: Vec<&str> = model.inputs.iter().map(|i| match i {
        "text" => opencode_i18n::t!("model.details.input.text"),
        "image" => opencode_i18n::t!("model.details.input.image"),
        "pdf" => opencode_i18n::t!("model.details.input.pdf"),
        "audio" => opencode_i18n::t!("model.details.input.audio"),
        _ => opencode_i18n::t!("model.details.input.video"),
    }).chain(model.tools().then(|| opencode_i18n::t!("model.details.tools"))).collect();
    // `select-dialog.css:229-231` (`padding: 2px` on `[data-scrollable]`) + `details.tsx:151` (`px-3 py-2`).
    col().key("effort-details").w_full().px(12.0 + MENU.inset).py(8.0)
        .child(text(summary).key("summary").font(STATS).color(p.muted).wrap())
        .children((!abilities.is_empty()).then(|| text(abilities.join(", ")).key("abilities").font(STATS).color(p.muted).wrap()))
}

/// A token count as `Intl.NumberFormat`'s compact notation with no fractions, truncated:
/// 200K, 1M.
fn compact(n: u64) -> String {
    [(1_000_000_000_000, "T"), (1_000_000_000, "B"), (1_000_000, "M"), (1_000, "K")]
        .into_iter()
        .find(|(at, _)| n >= *at)
        .map_or_else(|| n.to_string(), |(at, unit)| format!("{}{unit}", n / at))
}
