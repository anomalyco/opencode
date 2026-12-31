//! The pickers on screen: the toolbar's triggers, the open menu, and the layer a host mounts
//! over its window ([`layer`]). The model picker is a dialog of its own ([`super::dialog`]).

use std::borrow::Cow;
use std::rc::Rc;

use opencode_kit::model::{ModelRef, capitalize, effort_label, is_default_effort};
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::popover::{self as pop, MENU, Opt};
use opencode_ui::style::UI;
use opencode_ui::virtual_key::with_stack_key_parts;
use rune::{Align, Color, El, Side, Spring, Tx, col, el, icon, row, text};
use rune_theme_opencode::icons as ic;

use super::provider_box::Look;
use super::{ADD_PROJECT_KEY, Item, Kind, PickerHost, Pickers};

/// The open picker over everything: the model dialog, or a menu over a scrim that closes it.
pub fn layer<S: PickerHost>(s: &S, p: &Pal) -> Vec<El> {
    // Narrow viewports use drawers for composer pickers and touch composers open the agent
    // picker in a drawer (`composer.tsx:192`, `editor.tsx:1126`, `opencode#62332`); a project
    // keeps its menu.
    if s.pickers().open().is_some_and(|k| s.picker_uses_drawer(k)) {
        let win_h = rune::memo::layout_with("zoom", |r| r[3]).unwrap_or(800.0);
        return super::drawer::layer(s, p, win_h);
    }
    match s.pickers().open() {
        None => super::manage::layer(s, p),
        Some(Kind::Model) if s.picker_uses_presets() => super::presets::view::layer(s, p),
        Some(Kind::Model) => super::dialog::layer(s, p),
        // Kobalte's non-modal menu (`modal={false}`, `editor.tsx:1152`) dismisses on an outside
        // `pointerdown` and leaves focus where that press landed (`outside.interacted`).
        Some(_) => vec![
            pop::scrim_with::<S>("picker-dismiss", |s: &S| s.knobs(), |s: &mut S, tx| {
                s.close_picker_with(super::menu::CloseReason::Outside, tx)
            })
            .press_on_down()
            .press_focuses_below(),
            picker(s, p),
        ],
    }
}

/// A toolbar button's words: `button-v2` uses 13/20 (`packages/ui/src/actions/button/button.css:17-18`,
/// `packages/app/src/composer/editor/editor.tsx:1060` `leading-5`) with tabular figures
/// (`button.css:21`), which in Inter moves some letters too (`Simulated Model` 102.375 against
/// 102.469). The 20 pt line box keeps 13 pt Inter descenders (`g/y/p/q/j`, 15.73 pt natural height)
/// clear of `truncate_fade`'s vertical clip at fractional scales (`1.1×`, `1.25×`) while staying
/// centred inside the 28 pt button.
const BUTTON: rune::TextStyle = UI.lh(20.0).features("\"tnum\"");
/// The model button's names once ⌘⇧K › Composer chrome is tuned: [`BUTTON`] less `tnum`.
const NAME: rune::TextStyle = UI.lh(20.0);
/// Badge inside the model trigger (`packages/ui/src/data-display/badge/badge.css`, `opencode#66845`).
pub const TRIGGER_BADGE: rune::TextStyle = rune::TextStyle::new(11.0, 530.0)
    .lh(14.0)
    .tracking(0.05)
    .features("\"tnum\"");

/// Formats a remaining budget for the model trigger (`packages/app/src/usage/format.ts`,
/// `opencode#66845`): `auto` drops cents on whole amounts; a sliver below a cent reads `<$0.01`.
fn format_trigger_money(value: f64) -> String {
    if value > 0.0 && value < 0.01 {
        return format!("< {}", opencode_i18n::usd(0.01, 2)).replacen("< ", "<", 1);
    }
    let whole = (value - value.trunc()).abs() < 1e-9;
    opencode_i18n::usd(value, if whole { 0 } else { 2 })
}

#[inline(never)]
fn model_trigger_badge_in(
    pk: &Pickers,
    model_key: &str,
    budget_left: &dyn Fn(&str) -> Option<f64>,
) -> Option<(String, bool)> {
    if pk.catalog.models.find_key(model_key)?.free() {
        return Some((opencode_i18n::t!("model.tag.free").into(), false));
    }
    let left = budget_left(model_key)?;
    if left <= 0.0 {
        return None;
    }
    let cat = &*pk.catalog;
    let context = cat.limits.get(model_key).copied().unwrap_or(0) as f64;
    let input_cost = cat.input_costs.get(model_key).copied().unwrap_or(0.0);
    let request = (context / 1_000_000.0) * input_cost;
    if left < request {
        Some((
            opencode_i18n::t!("usage.budget.left", amount = format_trigger_money(left)),
            true,
        ))
    } else if left < request * 3.0 {
        Some((
            opencode_i18n::t!("usage.budget.left", amount = format_trigger_money(left)),
            false,
        ))
    } else {
        None
    }
}

/// What the model trigger says about the selected model's limits (`packages/app/src/usage/limits.ts`
/// `modelBadge` / `usageLevel` and `packages/app/src/composer/composer.tsx:116-127`, `opencode#66845`):
/// `(label, danger)`. Free models always show `Free`; paid Console models show remaining budget
/// only when it covers fewer than 3 full-context requests (`danger` when fewer than 1); reached
/// budgets show no badge.
#[inline]
pub fn model_trigger_badge<S: PickerHost>(s: &S, model_key: &str) -> Option<(String, bool)> {
    let budget_left = |key: &str| s.model_budget_left(key);
    model_trigger_badge_in(s.pickers(), model_key, &budget_left)
}

#[inline(never)]
fn trigger_button(p: &Pal, kind: Kind, label: &str, color: Color, chevron: bool, open: bool) -> El {
    let label = text(label)
        .font(BUTTON)
        .color(if open { p.text } else { color })
        .truncate_fade();
    crate::chrome::ghost_with(p, kind.key(), label, chevron, open)
}

/// A toolbar button that opens the `kind` list, labelled with what's picked.
pub fn trigger<S: PickerHost>(
    s: &S,
    p: &Pal,
    kind: Kind,
    label: &str,
    color: Color,
    chevron: bool,
) -> El {
    let open = s.pickers().target.is_none() && s.pickers().open() == Some(kind);
    wrap(
        s,
        p,
        kind,
        label,
        trigger_button(p, kind, label, color, chevron, open),
    )
}

struct ModelTriggerParts<'a> {
    m: &'a ModelRef,
    provider: Option<&'a str>,
    model: &'a str,
    badge: Option<(&'a str, bool)>,
    chevron: bool,
}

#[inline(never)]
fn model_trigger_button(knobs: &rune_knobs::Knobs, p: &Pal, parts: ModelTriggerParts<'_>) -> El {
    let ModelTriggerParts {
        m,
        provider,
        model,
        badge,
        chevron,
    } = parts;
    let (look, path) = chrome(knobs);
    // Names drop `tnum` once the chrome is tuned: it widened the hyphen in names like `GPT-5`.
    let font = if look == Look::None && path == 0 {
        BUTTON
    } else {
        NAME
    };
    let label = model_words(p, provider.filter(|_| path == 0), model, font, p.muted);
    let label = match super::provider_box::glyph(
        p,
        look,
        &m.provider,
        &m.id,
        provider.map_or(model, maker_name),
    ) {
        Some(mark) => row()
            .key("model-mark")
            .shrink()
            .min_w(0.0)
            .center_y()
            .gap(if look.boxed() { 6.0 } else { 4.0 })
            .child(mark)
            .child(label),
        None => label,
    };
    let body = match badge {
        Some((words, danger)) => {
            let (fill, border, ink) = if danger {
                (p.danger_bg, p.danger_border, p.danger)
            } else {
                (p.layer2, p.border, p.muted)
            };
            let tag = row()
                .key("model-trigger-badge")
                .role("status")
                .label(words)
                .h(16.0)
                .px(4.0)
                .center()
                .radius(2.0)
                .fill(fill)
                .border(0.5, border)
                .child(
                    text(words)
                        .font(TRIGGER_BADGE)
                        .color(ink)
                        .a11y_hidden(),
                );
            row()
                .shrink()
                .min_w(0.0)
                .gap(4.0)
                .center_y()
                .child(label)
                .child(tag)
        }
        None => label,
    };
    let body = if go_badge(m) {
        row()
            .key("model-go")
            .shrink()
            .min_w(0.0)
            .center_y()
            .child(body)
            .child(super::go_badge::badge(p, chevron))
    } else {
        body
    };
    let button = crate::chrome::ghost_with(p, Kind::Model.key(), body, chevron, false);
    // A box sits 4 in, as far from the button's edge as a bare label's ink.
    if look.boxed() {
        button.pl(BOXED_IN)
    } else {
        button
    }
}

/// The model's button, as Desktop's chip (`composer.tsx:158-204`, `opencode#66845`): its provider
/// in `text-faint`, a slash, the model, an optional Free or low-budget badge, then the chevron.
/// It opens a dialog rather than a menu, so it never shows as pressed (`composer.tsx:106-111`).
/// ⌘⇧K › Composer chrome can lead it with the provider's glyph ([`provider_box`]) and name the
/// model another way; at their defaults it is Desktop's chip.
pub fn model_trigger<S: PickerHost>(
    s: &S,
    p: &Pal,
    m: &ModelRef,
    provider: Option<&str>,
    model: &str,
    badge: Option<(&str, bool)>,
    chevron: bool,
) -> El {
    let button = model_trigger_button(
        s.knobs(),
        p,
        ModelTriggerParts {
            m,
            provider,
            model,
            badge,
            chevron,
        },
    );
    let full = super::presets::view::full_provider(s.pickers(), m);
    let badge_word = badge.map(|(w, _)| w.trim()).filter(|w| !w.is_empty());
    match (full, badge_word) {
        (None, None) => wrap(s, p, Kind::Model, model, button),
        (Some(prov), None) => with_stack_key_parts(&[prov, " / ", model], |c| wrap(s, p, Kind::Model, c, button)),
        (None, Some(w)) => {
            let sep = if model.is_empty() { "" } else { " " };
            with_stack_key_parts(&[model, sep, w], |c| wrap(s, p, Kind::Model, c, button))
        }
        (Some(prov), Some(w)) => with_stack_key_parts(&[prov, " / ", model, " ", w], |c| wrap(s, p, Kind::Model, c, button)),
    }
}

pub(crate) fn model_words(p: &Pal, provider: Option<&str>, model: &str, font: rune::TextStyle, ink: Color) -> El {
    let mut label = row().key("model-label").shrink().min_w(0.0).center_y();
    if let Some(provider) = provider {
        label = label
            .child(text(provider).key("model-provider").font(font).color(p.faint).shrink().truncate_fade())
            .child(crate::chrome::slash(p, 6.0));
    }
    label.child(text(model).key("model-name").font(font).color(ink).shrink().truncate_fade())
}

pub(crate) fn model_path(provider: Option<&str>, model: &str) -> String {
    match provider {
        Some(provider) => format!("{provider} / {model}"),
        None => model.to_owned(),
    }
}

pub(crate) fn model_words_w(provider: Option<&str>, model: &str, measure: &dyn Fn(&str) -> f32) -> f32 {
    // The slash takes 6 pt either side, a little more than the spaces measured.
    match provider {
        Some(provider) => with_stack_key_parts(&[provider, " / ", model], measure) + 4.0,
        None => measure(model),
    }
}

pub(super) fn push_label_part(out: &mut String, part: &str) {
    let part = part.trim();
    if part.is_empty() {
        return;
    }
    if !out.is_empty() {
        out.push(' ');
    }
    out.push_str(part);
}

pub(super) fn apply_trigger_label(button: El, base: &'static str, current: &str) -> El {
    let trimmed = current.trim();
    if trimmed.is_empty() || trimmed == base {
        button.label_static(base)
    } else {
        button.label(format!("{base}: {trimmed}"))
    }
}

/// A boxed glyph's inset in the model button, against the ghost's 11.
const BOXED_IN: f32 = 4.0;

/// The Provider icon and Model path choices.
fn chrome(k: &rune_knobs::Knobs) -> (Look, u8) {
    (
        Look::from_knob(k.get(&crate::knobs::PROVIDER_ICON)),
        k.get(&crate::knobs::MODEL_PATH).round() as u8,
    )
}

/// Whether the model's button ends in the GO nameplate: a Go model.
fn go_badge(m: &ModelRef) -> bool {
    super::go_badge::is_go(&m.provider)
}

/// The maker in a provider's label: `Google` from `Anomaly / Google`.
fn maker_name(provider: &str) -> &str {
    provider.rsplit(" / ").next().unwrap_or(provider)
}

/// How wide the model button's label is (`[no_chevron, chevron]`), from `measure` for words in its
/// font: the words, their slash or chevron, the glyph with its gap less the inset a box saves, and
/// the GO nameplate (`go_badge::room`).
pub fn model_label_w(
    k: &rune_knobs::Knobs,
    m: &ModelRef,
    provider: Option<&str>,
    model: &str,
    measure: impl Fn(&str) -> f32,
) -> [f32; 2] {
    let (look, path) = chrome(k);
    let words = model_words_w(provider.filter(|_| path == 0), model, &measure);
    let mark = match look {
        _ if !super::provider_box::shows(look, &m.provider, &m.id) => 0.0,
        Look::Bare => super::provider_box::BARE + 4.0,
        _ => super::provider_box::BOX + 6.0 - (11.0 - BOXED_IN),
    };
    let base = words + mark;
    let go = |chevron: bool| {
        if go_badge(m) {
            super::go_badge::room(chevron)
        } else {
            0.0
        }
    };
    [base + go(false), base + go(true)]
}

#[inline(never)]
fn wrap_button_face(
    p: &Pal,
    kind: Kind,
    current: &str,
    open_here: bool,
    uses_drawer: bool,
    button: El,
) -> El {
    // A new label resizes it and moves its neighbours in the choice, with no glide.
    let mut button = apply_trigger_label(button, kind.choose_label(), current)
        .has_popup(if kind == Kind::Model || uses_drawer {
            rune::HasPopup::Dialog
        } else {
            rune::HasPopup::Menu
        })
        .expanded(open_here)
        .motion(Spring::NONE);
    if open_here && kind != Kind::Model {
        button = button.fill(p.pressed).hover(Color::TRANSPARENT);
    }
    // Keep the shortcut keycaps on toolbar tooltips.
    // The model path is useful even in a narrow window with a pointer.
    if !open_here && (!uses_drawer || kind == Kind::Model) {
        let help = if kind == Kind::Model { current } else { kind.choose_label() };
        button = button.help(help).help_above();
        if let Some(bind) = match kind {
            Kind::Agent => Some(opencode_ui::keymap::Bind::Agent),
            Kind::Model => Some(opencode_ui::keymap::Bind::Model),
            Kind::Effort => Some(opencode_ui::keymap::Bind::Variant),
            Kind::Speed | Kind::Project => None,
        } {
            button = button.help_keys(bind.keycaps());
        }
    }
    button
}

/// A trigger's states: pressed while its list is open (the
/// ghost's `[data-expanded]`, `button.css:259-278`, which drops the hover), and opening its
/// list on a press.
fn wrap<S: PickerHost>(s: &S, p: &Pal, kind: Kind, current: &str, button: El) -> El {
    let disabled = matches!(kind, Kind::Model | Kind::Effort | Kind::Speed) && s.picker_model_disabled();
    let open_here = !disabled && s.pickers().target.is_none() && s.pickers().open() == Some(kind);
    let button = wrap_button_face(p, kind, current, open_here, s.picker_uses_drawer(kind), button);
    if disabled {
        return opencode_ui::widgets::not_allowed(
            button.disabled(true).opacity(0.45).hover(Color::TRANSPARENT).press(Color::TRANSPARENT),
            true,
        );
    }
    let button = button.on_press(move |s: &mut S, tx: &mut Tx| open::<S>(s, kind, tx));
    // A Kobalte `Menu.Trigger` (`editor.tsx:1153`) opens on the mouse's `pointerdown`; the model's
    // dialog opens on the click.
    if kind == Kind::Model {
        button
    } else {
        button.press_on_down()
    }
}

#[inline(never)]
fn agent_icon_face(p: &Pal, name: &str, open_here: bool, uses_drawer: bool) -> El {
    let choose = opencode_i18n::t!("ui.promptInput.chooseAgent");
    let b = apply_trigger_label(el().key(Kind::Agent.key()).role("button"), choose, name)
        .has_popup(if uses_drawer {
            rune::HasPopup::Dialog
        } else {
            rune::HasPopup::Menu
        })
        .expanded(open_here)
        .size(28.0, 28.0)
        .radius(6.0)
        .center()
        .motion(Spring::NONE)
        .focus_inset(p)
        .child(icon(&ic::BRAIN, 16.0).color(if open_here { p.icon } else { p.icon_muted }))
        .press_on_down();
    if open_here {
        b.fill(p.pressed)
    } else {
        b.help(format!("{choose} ({name})"))
        .help_above()
        .hover(p.hover)
        .press(p.pressed)
    }
}

/// The agent's picker folded to its mark; it still opens the agent list.
pub fn agent_icon<S: PickerHost>(s: &S, p: &Pal, name: &str) -> El {
    let open_here = s.pickers().open() == Some(Kind::Agent);
    agent_icon_face(p, name, open_here, s.picker_uses_drawer(Kind::Agent))
        .on_press(|s: &mut S, tx: &mut Tx| open::<S>(s, Kind::Agent, tx))
}

#[inline(never)]
fn open_gesture(kind: Kind, tx: &Tx) -> super::menu::Gesture {
    // Real mouse press queued `Action::FocusControl` right before `Action::Press`, so
    // `tx.focused() == Some(kind.key())` with `!tx.focus_visible()` and `!tx.by_keys()`.
    // Keyboard (`Enter` / `Space`) and assistive presses (`AXPress` / UIA `Invoke`) open with
    // keyboard modality and focus the first `menuitemradio` (`editor.tsx:1152-1183`).
    if !tx.by_keys() && !tx.focus_visible() && tx.focused() == Some(kind.key()) {
        super::menu::Gesture::Pointer
    } else {
        super::menu::Gesture::Keyboard(super::menu::EntryFocus::First)
    }
}

#[inline(never)]
fn finish_open(pk: &Pickers, presets: bool, tx: &mut Tx) -> bool {
    match pk.open() {
        // Desktop's dialog is whole in the frame it opens (`context/dialog.tsx`);
        // the preset popover plays `place_pinned`'s entrance animation.
        Some(Kind::Model) if !presets => tx.instant(),
        Some(_) => return true,
        None => {}
    }
    false
}

#[inline]
fn open<S: PickerHost>(s: &mut S, kind: Kind, tx: &mut Tx) {
    let gesture = open_gesture(kind, tx);
    s.open_picker_with(kind, gesture, tx);
    if finish_open(s.pickers(), s.picker_uses_presets(), tx) {
        pop::motion::opening(s.knobs(), tx);
    }
}

/// The agent, model and effort triggers for a toolbar with room for all of them: the
/// agent's only when the host shows it, the effort's only for a model that has efforts.
pub fn triggers<S: PickerHost>(s: &S, p: &Pal) -> Vec<El> {
    let selected = s.selection();
    let model = selected.model;
    let mut out = Vec::new();
    if s.picker_show_agent() {
        out.push(trigger(
            s,
            p,
            Kind::Agent,
            &capitalize(&selected.agent),
            p.muted,
            true,
        ));
    }
    if s.picker_model_presets() {
        out.push(
            super::presets::view::trigger(s, p, true)
                .shrink()
                .min_w(0.0),
        );
    } else {
        let name = s.pickers().model_name(&model);
        let provider = super::presets::view::composer_provider(s.pickers(), &model);
        let badge = with_stack_key_parts(&[model.provider.as_str(), ":", model.id.as_str()], |k| model_trigger_badge(s, k));
        out.push(
            model_trigger(
                s,
                p,
                &model,
                provider,
                &name,
                badge.as_ref().map(|(l, d)| (l.as_str(), *d)),
                true,
            )
            .shrink()
            .min_w(0.0),
        );
        if s.has_effort() {
            out.push(effort_trigger(s, p, &model.variant, true));
        }
        if let Some(sp) = speed_trigger(s, p, true) {
            out.push(sp);
        }
    }
    out
}

mod embedded;
pub use embedded::embedded;

/// The speed's button when the preset menu is off and a non-standard speed is active
/// (`packages/app/src/composer/editor/editor.tsx:613-625`, `opencode#69456`).
pub fn speed_trigger<S: PickerHost>(s: &S, p: &Pal, chevron: bool) -> Option<El> {
    if !s.has_speeds() {
        return None;
    }
    let speed = s.current_speed()?;
    Some(trigger(s, p, Kind::Speed, &speed, p.muted, chevron))
}

#[inline(never)]
fn effort_trigger_wrap(button: El, shown: bool) -> El {
    let button = button.opacity_motion(rune::Anim::INSTANT);
    let button = if shown {
        button
    } else {
        button.group_opacity(0.0, 1.0)
    };
    // Plain wrapper so `button.group_opacity` inherits the composer's pointer-only hover group
    // (while still showing on its own keyboard focus) and `shell_hidden` keeps its own opacity
    // motion without overwriting `button`'s instant cut.
    el().key("effort-slot").child(button)
}

/// The effort's button. "Default", the absence of a choice, shows only while the pointer is
/// over the composer, keyboard focus is on the effort button itself, or its list is open
/// (`editor.css:87`); it keeps its room meanwhile without leaking on prompt keyboard focus.
pub fn effort_trigger<S: PickerHost>(s: &S, p: &Pal, variant: &str, chevron: bool) -> El {
    let default = is_default_effort(variant);
    let label = if default {
        Cow::Borrowed(opencode_i18n::t!("common.default"))
    } else {
        Cow::Owned(effort_label(variant))
    };
    let button = trigger(s, p, Kind::Effort, &label, p.muted, chevron);
    let shown = opencode_ui::style::hover_none()
        || !default
        || (s.pickers().target.is_none() && s.pickers().open() == Some(Kind::Effort));
    effort_trigger_wrap(button, shown)
}

/// Invalidation key for `picker_menu_width`. Pinned `rune` does not publicly expose
/// `TextSystem::text_epoch` on `Cx` or `rune::text`, so `font_epoch()` is paired with locale,
/// the system-fonts toggle, sanitized display scale, and readability stamp.
#[derive(Clone, Copy, PartialEq, Eq)]
struct PickerWidthKey {
    kind: u8,
    len: usize,
    labels_hash: u64,
    locale: &'static str,
    font_epoch: u64,
    system_fonts: bool,
    scale_bits: u32,
    readability: u16,
}

#[inline(never)]
fn picker_menu_width(kind: Kind, items: &[Item]) -> f32 {
    if kind == Kind::Project {
        return 240.0;
    }
    use std::cell::Cell;
    use std::hash::{DefaultHasher, Hash, Hasher};
    thread_local! {
        static CACHE: Cell<Option<(PickerWidthKey, f32)>> = const { Cell::new(None) };
    }
    let mut h = DefaultHasher::new();
    for item in items {
        item.label.hash(&mut h);
    }
    let scale = opencode_ui::scroller::device_scale();
    let key = PickerWidthKey {
        kind: kind as u8,
        len: items.len(),
        labels_hash: h.finish(),
        locale: opencode_i18n::locale().id(),
        font_epoch: rune::text::font_epoch(),
        system_fonts: rune::text::system_fonts_enabled(),
        scale_bits: if scale.is_finite() && scale > 0.0 { scale.to_bits() } else { 0 },
        readability: opencode_ui::readability::stamp(),
    };
    if let Some((cached_key, width)) = CACHE.get()
        && cached_key == key
    {
        return width;
    }
    // The widest option with `gap` before its check, the row's padding and the surface's inset.
    let hug = |gap: f32| {
        let label = items
            .iter()
            .map(|i| rune::text::measure(&i.label, &[], opencode_ui::style::UI, None).0)
            .fold(0.0, f32::max);
        label + gap + pop::SLOT + MENU.pad_l + MENU.pad_r + 2.0 * MENU.inset
    };
    let width = match kind {
        Kind::Project => 240.0,
        // `fitMenuToOptions` (`packages/app/src/composer/editor/editor.tsx`, opencode#60026): the
        // agent menu is as wide as its longest option, with 24 pt before the check.
        Kind::Agent => hug(24.0),
        // `min-width: 160px` (`packages/ui/src/navigation/menu/menu.css`), wider for a longer option.
        Kind::Effort | Kind::Speed | Kind::Model => hug(MENU.gap).max(160.0),
    };
    CACHE.set(Some((key, width)));
    width
}

#[inline(never)]
fn picker_item_opt(
    p: &Pal,
    is_add: bool,
    item: &Item,
    is_active: bool,
    selected: &str,
    lead: Option<El>,
) -> Opt {
    let mut o = Opt::new(["option-", item.key.as_str()].concat(), item.label.clone())
        .active(is_active)
        .checked(!is_add && item.key == selected);
    if is_add {
        let tone = if is_active {
            opencode_ui::keycap::Tone::Selected
        } else {
            opencode_ui::keycap::Tone::Row
        };
        o = o
            .role("menuitem")
            .lead(icon(&ic::PLUS, 16.0).color(p.icon_muted))
            .trailing(
                opencode_ui::keycap::chord(
                    p,
                    opencode_ui::keymap::base::Bind::OpenProject.keycaps(),
                    opencode_ui::keycap::Size::Md,
                    tone,
                )
                .key("hint"),
            );
    } else {
        o = o.slides();
        if let Some(lead) = lead {
            o = o.lead(lead);
        }
    }
    o
}

#[inline(never)]
fn finish_picker_menu(
    knobs: &rune_knobs::Knobs,
    p: &Pal,
    anchor: &str,
    search: &str,
    mut menu: El,
    mut list: pop::List,
    footer: Option<El>,
) -> El {
    list.slide(knobs, p, search);
    let listed = !list.is_empty();
    if listed {
        menu = menu.child(list.build("picker-scroll", 240.0));
    }
    if let Some(add_row) = footer {
        if listed {
            menu = menu.child(pop::divider(p, "picker-add-divider").my(2.0));
        }
        menu = menu.child(
            col()
                .key("picker-footer")
                .w_full()
                .padding(MENU.inset)
                .child(add_row),
        );
    }
    pop::place(knobs, menu, anchor, Side::Top, Align::Start, 6.0)
}

mod picker_ops {
    use std::rc::Rc;

    use opencode_ui::palette::Pal;
    use opencode_ui::popover::{self as pop, MENU, Opt};
    use rune::{El, Tx};
    use rune_knobs::Knobs;
    use super::super::{Kind, PickerHost, PickerItems, Pickers};

    pub(super) trait PickerOps {
        fn pickers(&self) -> &Pickers;
        fn knobs(&self) -> &Knobs;
        fn picker_active(&self) -> Option<String>;
        fn picker_current(&self, kind: Kind) -> String;
        fn picker_anchor(&self, kind: Kind) -> std::borrow::Cow<'static, str>;
        fn picker_items(&self) -> PickerItems;
        fn project_lead(&self, p: &Pal, key: &str, label: &str) -> Option<El>;
        fn surface(&self, p: &Pal, kind: Kind) -> El;
        fn option(&self, p: &Pal, opt: Opt, key: Rc<str>) -> El;
    }

    const _: Option<&dyn PickerOps> = None;

    impl<S: PickerHost> PickerOps for S {
        fn pickers(&self) -> &Pickers { <S as PickerHost>::pickers(self) }
        fn knobs(&self) -> &Knobs { <S as PickerHost>::knobs(self) }
        fn picker_active(&self) -> Option<String> { <S as PickerHost>::picker_active(self) }
        fn picker_current(&self, kind: Kind) -> String { <S as PickerHost>::picker_current(self, kind) }
        fn picker_anchor(&self, kind: Kind) -> std::borrow::Cow<'static, str> { <S as PickerHost>::picker_anchor(self, kind) }
        fn picker_items(&self) -> PickerItems { <S as PickerHost>::picker_items(self) }
        fn project_lead(&self, p: &Pal, key: &str, label: &str) -> Option<El> { self.picker_project_lead(p, key, label) }
        fn surface(&self, p: &Pal, kind: Kind) -> El {
            pop::surface::<S>(p, MENU, ["picker-", kind.key()].concat(), kind.choose_label())
                .on_key(|s: &mut S, ev, tx| s.picker_key(ev, tx))
        }
        fn option(&self, p: &Pal, opt: Opt, key: Rc<str>) -> El {
            let hover_key = Rc::clone(&key);
            pop::option_tx(p, MENU, opt, move |s: &mut S, tx: &mut Tx| s.hover_picker_option(String::from(&*hover_key), tx), move |s: &mut S, tx: &mut Tx| s.choose_picker_tx(&key, tx))
        }
    }
}

#[inline(never)]
fn picker_inner(s: &dyn picker_ops::PickerOps, p: &Pal) -> El {
    let Some(kind) = s.pickers().open() else { return el(); };
    let (active, selected, items) = (s.picker_active(), s.picker_current(kind), s.picker_items());
    let menu = s.surface(p, kind).w(picker_menu_width(kind, &items)).focusable(true).tab_index(-1).no_focus_ring();
    let (mut list, mut footer, mut group) = (pop::List::new("picker-options", MENU), None, "");
    for item in &items {
        let is_add = kind == Kind::Project && item.key == ADD_PROJECT_KEY;
        if !is_add && !item.group.is_empty() && item.group != group {
            let heading = if item.heading.is_empty() { item.group.as_str() } else { item.heading.as_str() };
            list.header(p, ["group-", item.group.as_str()].concat(), heading);
            group = &item.group;
        }
        let is_active = active.as_deref() == Some(item.key.as_str());
        let lead = (!is_add && kind == Kind::Project).then(|| s.project_lead(p, &item.key, &item.label)).flatten();
        let o = picker_item_opt(p, is_add, item, is_active, &selected, lead);
        let row = s.option(p, o, Rc::from(item.key.as_str())).focusable(true).tab_index(-1).no_focus_ring();
        if is_add { footer = Some(row); } else { list.option(row, is_active); }
    }
    finish_picker_menu(s.knobs(), p, &s.picker_anchor(kind), &s.pickers().search.text, menu, list, footer)
}

/// The open menu (agent, effort or project), above its trigger.
pub fn picker<S: PickerHost>(s: &S, p: &Pal) -> El {
    picker_inner(s, p)
}
