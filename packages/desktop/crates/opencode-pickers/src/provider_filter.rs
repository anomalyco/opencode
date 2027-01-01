//! Multi-select provider filter for the model picker dialog: a dropdown above the model list
//! that narrows the list to the checked providers (empty selection lists every provider).

use std::collections::HashSet;
use std::sync::LazyLock;

use opencode_ui::focus::FocusExt as _;
use opencode_ui::palette::Pal;
use opencode_ui::popover::{self as pop, LIST};
use opencode_ui::style::UI;
use rune::{Color, El, Key, KeyEvent, Keybind, Transition, Tx, col, icon, row, text};
use rune_theme_opencode::icons as ic;

use crate::host::provider_label_cmp;
use crate::{Kind, Model, PickerHost, Pickers};

/// Maximum number of provider rows shown at once in the open dropdown.
const MAX_VISIBLE: usize = 6;

/// Opens and closes the provider dropdown while the model dialog is open.
static FILTER_KEY: LazyLock<Keybind> = LazyLock::new(|| Keybind::new("alt+p"));

/// Explicit state machine for the model dialog's provider dropdown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ProviderPanel {
    #[default]
    Closed,
    Open {
        active: usize,
    },
}

impl ProviderPanel {
    #[inline]
    pub fn is_open(self) -> bool {
        matches!(self, Self::Open { .. })
    }
}

/// One provider offered by the filter dropdown.
pub(super) struct ProviderChoice {
    pub id: String,
    pub label: String,
}

/// Every provider in the catalog, including providers without loaded models: `/api/provider`'s
/// ids joined with providers that appear in `/api/model`, ordered popular first then by name.
pub(super) fn options(pk: &Pickers) -> Vec<ProviderChoice> {
    let cat = &*pk.catalog;
    let mut seen: HashSet<&str> = HashSet::new();
    let mut ids: Vec<&str> = Vec::new();
    for id in cat.provider_order.iter() {
        if seen.insert(id.as_str()) {
            ids.push(id.as_str());
        }
    }
    for m in cat.models.iter() {
        let provider = m.provider();
        if seen.insert(provider) {
            ids.push(provider);
        }
    }
    let mut out: Vec<ProviderChoice> = ids
        .into_iter()
        .map(|id| ProviderChoice {
            id: id.to_owned(),
            label: cat.providers.get(id).cloned().unwrap_or_else(|| id.to_owned()),
        })
        .collect();
    out.sort_unstable_by(|a, b| {
        crate::host::provider_rank(&a.id)
            .cmp(&crate::host::provider_rank(&b.id))
            .then_with(|| provider_label_cmp(&a.label, &b.label))
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

fn summary(pk: &Pickers, choices: &[ProviderChoice]) -> String {
    if pk.provider_selection.is_empty() {
        return opencode_i18n::t!("rune.model.providers.all").to_owned();
    }
    let names: Vec<&str> = choices
        .iter()
        .filter(|c| pk.provider_selection.contains(&c.id))
        .map(|c| c.label.as_str())
        .collect();
    let count = if names.is_empty() { pk.provider_selection.len() } else { names.len() };
    if count <= 1 {
        return names
            .first()
            .map(|name| (*name).to_owned())
            .or_else(|| pk.provider_selection.iter().next().cloned())
            .unwrap_or_else(|| opencode_i18n::t!("rune.model.providers.all").to_owned());
    }
    opencode_i18n::plural!("rune.model.providers.count", count as u64)
}

/// Height the provider filter section takes above the model list, for the list viewport cap.
pub(super) fn section_height(pk: &Pickers) -> f32 {
    let closed_h = LIST.inset + pop::SEARCH_H;
    let ProviderPanel::Open { .. } = pk.provider_panel else {
        return closed_h;
    };
    let total_rows = options(pk).len() + 1;
    if total_rows <= 1 {
        return closed_h;
    }
    let rows = total_rows.min(MAX_VISIBLE) as f32;
    let panel_h = 2.0 * LIST.inset
        + rows * LIST.row_h_for_pointer()
        + (rows - 1.0).max(0.0) * LIST.row_gap;
    closed_h + LIST.inset + panel_h
}

impl crate::PickersState {
    /// True when the provider filter is idle and its selection storage has been released.
    #[inline]
    pub fn provider_filter_clean(&self) -> bool {
        self.provider_selection.is_empty()
            && self.provider_selection.capacity() == 0
            && matches!(self.provider_panel, ProviderPanel::Closed)
    }

    /// Clears the transient provider filter and selection storage on picker close.
    pub fn reset_provider_filter(&mut self) {
        self.provider_selection.clear();
        self.provider_selection.shrink_to(0);
        self.provider_panel = ProviderPanel::Closed;
    }
}

impl Pickers {
    /// Whether `m` passes the model picker's provider filter (empty selection lists all).
    #[inline]
    pub(crate) fn matches_provider_filter(&self, m: &Model) -> bool {
        self.provider_selection.is_empty() || self.provider_selection.contains(m.provider())
    }

    #[inline]
    pub fn provider_panel_open(&self) -> bool {
        self.provider_panel.is_open()
    }

    pub(crate) fn provider_panel_close(&mut self) {
        self.provider_panel = ProviderPanel::Closed;
    }

    /// Opens or closes the provider dropdown, seeding the active row on the first selected
    /// provider (or "All providers").
    pub(crate) fn provider_panel_toggle(&mut self) {
        match self.provider_panel {
            ProviderPanel::Open { .. } => self.provider_panel = ProviderPanel::Closed,
            ProviderPanel::Closed => {
                let active = options(self)
                    .iter()
                    .position(|choice| self.provider_selection.contains(&choice.id))
                    .map_or(0, |idx| idx + 1);
                self.provider_panel = ProviderPanel::Open { active };
                self.header_menu.close();
                self.hover = super::hover::Hover::fresh();
                self.close_preset_speed_menu();
            }
        }
    }

    /// Toggles one provider in the filter (`None` clears the filter back to every provider).
    pub(super) fn toggle_provider_selection(&mut self, provider: Option<&str>) {
        match provider {
            None => self.provider_selection.clear(),
            Some(id) => {
                if !self.provider_selection.remove(id) {
                    self.provider_selection.insert(id.to_owned());
                }
            }
        }
        self.clear_items_cache();
        self.hover = super::hover::Hover::fresh();
        self.preset_menu.active.clear();
        self.close_preset_speed_menu();
    }

    fn close_preset_speed_menu(&mut self) {
        self.preset_menu.close_speed_menu();
    }
}

fn move_active(pk: &mut Pickers, step: isize) {
    let count = options(pk).len() + 1;
    let ProviderPanel::Open { active } = pk.provider_panel else { return };
    let current = active.min(count.saturating_sub(1)) as isize;
    let next = (current + step).rem_euclid(count as isize) as usize;
    pk.provider_panel = ProviderPanel::Open { active: next };
}

fn toggle_active(pk: &mut Pickers) {
    let choices = options(pk);
    let ProviderPanel::Open { active } = pk.provider_panel else { return };
    let rows = choices.len() + 1;
    let idx = active.min(rows.saturating_sub(1));
    if idx == 0 {
        pk.toggle_provider_selection(None);
    } else if let Some(choice) = choices.get(idx - 1) {
        let id = choice.id.clone();
        pk.toggle_provider_selection(Some(&id));
    }
    pk.provider_panel = ProviderPanel::Open { active: idx };
}

fn scroll_active<S: PickerHost>(s: &S, tx: &mut Tx) {
    if let ProviderPanel::Open { active } = s.pickers().provider_panel {
        tx.scroll_into_view_in("picker-provider-scroll", format!("provider-option-{active}"));
    }
}

/// Keyboard handling for the provider filter: arrows, Space/Enter and Escape while open, and the
/// shortcut that opens/closes the dropdown while the model dialog is showing.
pub(super) fn key<S: PickerHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if s.pickers().open() != Some(Kind::Model) {
        return false;
    }
    if s.pickers().provider_panel_open() {
        let is_space = matches!(&ev.key, Key::Text(t) if t == " ") && ev.mods == Default::default();
        match &ev.key {
            Key::Escape if ev.mods == Default::default() => {
                s.pickers_mut().provider_panel_close();
                tx.instant();
                return true;
            }
            Key::Down | Key::Up if ev.mods == Default::default() => {
                let step = if ev.key == Key::Down { 1 } else { -1 };
                move_active(s.pickers_mut(), step);
                scroll_active(s, tx);
                tx.instant();
                return true;
            }
            Key::Enter if ev.mods == Default::default() => {
                toggle_active(s.pickers_mut());
                tx.instant();
                return true;
            }
            _ if is_space => {
                toggle_active(s.pickers_mut());
                tx.instant();
                return true;
            }
            // Leave the dropdown when Tab moves focus on; the picker handles the focus move.
            Key::Tab if ev.mods == Default::default() => {
                s.pickers_mut().provider_panel_close();
                tx.instant();
                // The preset menu would otherwise read Tab as "next provider" for the active row.
                return s.picker_uses_presets();
            }
            _ => {}
        }
    }
    if FILTER_KEY.matches_tx(ev, tx) {
        let focus_key = if s.picker_uses_presets() { "model-presets-search" } else { "picker-search" };
        s.pickers_mut().provider_panel_toggle();
        scroll_active(s, tx);
        s.pickers_mut().search.focused = true;
        tx.focus(focus_key, false);
        tx.instant();
        return true;
    }
    false
}

/// Keyboard activation of the focused provider summary row.
pub(super) fn trigger_key<S: PickerHost>(s: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if s.pickers().open() != Some(Kind::Model) {
        return false;
    }
    if s.pickers().provider_panel_open() {
        return key(s, ev, tx);
    }
    if ev.mods != Default::default() {
        return false;
    }
    let activate = ev.key == Key::Enter
        || matches!(ev.key, Key::Down | Key::Up)
        || matches!(&ev.key, Key::Text(t) if t == " ");
    if activate {
        s.pickers_mut().provider_panel_toggle();
        scroll_active(s, tx);
        tx.instant();
        return true;
    }
    false
}

/// The provider filter summary row and, when open, its dropdown panel, rendered between the
/// search row and the model list.
pub(super) fn view<S: PickerHost>(s: &S, p: &Pal) -> El {
    let pk = s.pickers();
    let choices = options(pk);
    let open = pk.provider_panel;
    let aria = opencode_i18n::t!("rune.model.providers.filter");
    let trigger = row()
        .key("picker-provider-trigger")
        .role("button")
        .label(aria.to_owned())
        .help(aria.to_owned())
        .h(pop::SEARCH_H)
        .w_full()
        .pl(LIST.pad_l)
        .pr(LIST.pad_r)
        .gap(LIST.gap)
        .center_y()
        .radius(LIST.row_radius)
        .focusable(true)
        .focus_inset(p)
        .fill(if open.is_open() { p.hover } else { Color::TRANSPARENT })
        .hover(p.hover)
        .press(p.pressed)
        .transition(Transition::none())
        .on_key(trigger_key::<S>)
        .on_press(|s: &mut S, tx: &mut Tx| {
            let focus_key = if s.picker_uses_presets() { "model-presets-search" } else { "picker-search" };
            s.pickers_mut().provider_panel_toggle();
            scroll_active(s, tx);
            s.pickers_mut().search.focused = true;
            tx.focus(focus_key, false);
            tx.instant();
        })
        .child(
            text(opencode_i18n::t!("rune.model.providers").to_owned())
                .font(UI)
                .color(p.muted)
                .shrink(),
        )
        .child(
            text(summary(pk, &choices))
                .font(UI)
                .color(p.text)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
        .child(icon(&ic::CHEVRON_DOWN, 14.0).color(p.icon_muted));
    let mut section = col()
        .key("picker-provider-filter")
        .w_full()
        .pt(LIST.inset)
        .gap(LIST.inset)
        .child(row().key("picker-provider-trigger-wrap").w_full().px(LIST.inset).child(trigger));
    let ProviderPanel::Open { active } = open else {
        return section;
    };
    let rows = choices.len() + 1;
    if rows <= 1 {
        return section;
    }
    let active = active.min(rows - 1);
    let mut body = col().key("picker-provider-options").w_full().gap(LIST.row_gap);
    for row_index in 0..rows {
        let (key, label, checked, provider_id) = if row_index == 0 {
            (
                format!("provider-option-{row_index}"),
                opencode_i18n::t!("rune.model.providers.all").to_owned(),
                pk.provider_selection.is_empty(),
                None,
            )
        } else {
            let choice = &choices[row_index - 1];
            (
                format!("provider-option-{row_index}"),
                choice.label.clone(),
                pk.provider_selection.contains(&choice.id),
                Some(choice.id.clone()),
            )
        };
        let opt = pop::Opt::new(key, label)
            .role("menuitemcheckbox")
            .checked(checked)
            .active(row_index == active);
        let id_for_pick = provider_id;
        body = body.child(pop::option::<S>(
            p,
            LIST,
            opt,
            move |s: &mut S| {
                let pk = s.pickers_mut();
                if pk.provider_panel_open() {
                    pk.provider_panel = ProviderPanel::Open { active: row_index };
                }
            },
            move |s: &mut S, tx: &mut Tx| {
                tx.instant();
                let pk = s.pickers_mut();
                pk.toggle_provider_selection(id_for_pick.as_deref());
                if pk.provider_panel_open() {
                    pk.provider_panel = ProviderPanel::Open { active: row_index };
                }
            },
        ));
    }
    let row_h = LIST.row_h_for_pointer();
    let content_h = rows as f32 * row_h + rows.saturating_sub(1) as f32 * LIST.row_gap;
    let max_h = MAX_VISIBLE as f32 * row_h + (MAX_VISIBLE - 1) as f32 * LIST.row_gap;
    let viewport = col()
        .key("picker-provider-viewport")
        .w_full()
        .h(content_h.min(max_h))
        .shrink()
        .min_h(0.0)
        .clip_soft(0.0);
    let scroll = opencode_ui::scroller::scroller("picker-provider-scroll")
        .bar(opencode_ui::scroller::Bar::MenuScroll)
        .always_visible()
        .build::<S>(p, viewport, body);
    let panel = col()
        .key("picker-provider-panel")
        .role("menu")
        .label(aria.to_owned())
        .w_full()
        .padding(LIST.inset)
        .radius(LIST.radius())
        .fill(p.layer1)
        .border(0.5, p.border)
        .transition(Transition::none())
        .child(scroll);
    section = section.child(
        col()
            .key("picker-provider-panel-wrap")
            .w_full()
            .child(panel),
    );
    section
}

