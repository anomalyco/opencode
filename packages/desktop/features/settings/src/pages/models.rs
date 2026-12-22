//! Settings › Models (`settings/models/models.tsx`): every model the server lists, by provider,
//! each with a switch that shows or hides it in the model list, a search over them, and each
//! provider folding shut.

mod cache;

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::time::Duration;

use opencode_i18n::t;
use opencode_ui::focus::FocusExt;
use opencode_ui::popup::{self, Item, Menu, PopupHost};
use opencode_ui::virtual_key::with_prefixed_key;
use opencode_ui::widgets::{self, badge};
use opencode_ui::model_paint::Event as PaintEvent;
use rune::{Align, Color, Cursor, Drag, DragHandler, El, Phase, PointerButton, Tx, WakeKey, col, el, icon, row, rule, text};
use rune_kit::Switch;
use rune_theme_opencode::icons as ic;
use serde_json::{Value, json};
use opencode_ui::palette::{Pal, kit};
use opencode_kit::model::Model;

use super::{NAME, NAME_REGULAR, catalog, filter_field, header_with, page, tab_no_results};
use crate::host::{ProviderRow, SettingsHost};
use crate::stored;

const CONSOLE_GROUP_KEY: &str = "console:opencode";
/// How long a Providers -> Models reveal waits for its provider to appear (`MODELS_REVEAL_TIMEOUT_MS`).
const REVEAL_TIMEOUT_MS: i64 = 5_000;
/// Keyed wake for Providers -> Models reveal timeouts (`0x0700_0E00_...`, even, disjoint).
const MODELS_REVEAL_WAKE_KEY: WakeKey = WakeKey::new(0x0700_0E00_0000_0000);

/// Pending provider reveal started from Settings › Providers (`settings/models/machine.ts`).
#[derive(Default)]
pub enum Reveal {
    #[default]
    Idle,
    Waiting { provider: String, server: Option<String>, deadline_ms: i64, expanded: bool, armed_clock: Cell<Option<f64>> },
    Scroll { provider: String, server: Option<String> },
    Cancelling, // Deferred `cancel_wake` after `cancel_reveal` ran without a `Tx`.
}

/// A signed-in OpenCode connection's providers, found by integration id. Provider names are
/// Console's display values: shown as sent, never read to decide anything.
pub(super) struct ConsoleGroup {
    /// The active Console connection's label.
    pub workspace: String,
    pub root_id: String,
    pub ids: HashSet<String>,
    pub providers: Vec<ProviderRow>,
}

/// Lightweight Console group view for Models (avoids cloning `ProviderRow`s or a `HashSet`).
struct ConsoleIds {
    workspace: String,
    ids: Vec<String>,
}

impl ConsoleIds {
    fn contains(&self, id: &str) -> bool {
        self.ids.iter().any(|x| x == id)
    }
}

fn console_workspace(s: &dyn SettingsHost) -> Option<String> {
    let integrations = s.integrations(None)?;
    Some(integrations.iter().find(|i| i.id == "opencode")?.accounts().first()?.label.clone())
}

fn console_ids(s: &dyn SettingsHost) -> Option<ConsoleIds> {
    // Check integrations first (same `CATALOGS` slot read) so signed-out hosts skip `provider_rows`.
    let workspace = console_workspace(s)?;
    let providers = s.provider_rows(None);
    if !providers.iter().any(|p| p.id == "opencode" && p.integration.as_deref() == Some("opencode")) {
        return None;
    }
    let ids = providers.into_iter().filter(|p| p.integration.as_deref() == Some("opencode")).map(|p| p.id).collect();
    Some(ConsoleIds { workspace, ids })
}

pub(super) fn console_group(s: &dyn SettingsHost) -> Option<ConsoleGroup> {
    let workspace = console_workspace(s)?;
    let providers = s.provider_rows(None);
    if !providers.iter().any(|p| p.id == "opencode" && p.integration.as_deref() == Some("opencode")) {
        return None;
    }
    let grouped: Vec<ProviderRow> = providers.into_iter().filter(|p| p.integration.as_deref() == Some("opencode")).collect();
    let ids = grouped.iter().map(|p| p.id.clone()).collect();
    Some(ConsoleGroup { workspace, root_id: "opencode".to_owned(), ids, providers: grouped })
}

fn is_reveal_armed(reveal: &Reveal) -> bool {
    matches!(reveal, Reveal::Cancelling) || matches!(reveal, Reveal::Waiting { armed_clock, .. } if armed_clock.get().is_some())
}
fn arm_reveal_wake(armed: &Cell<Option<f64>>, now_ms: i64, deadline_ms: i64, tx: &mut Tx) {
    let clock = tx.clock();
    if clock.is_finite() {
        if armed.get().is_some_and(|due| due > clock) { return; }
        let due = clock + (deadline_ms.saturating_sub(now_ms).max(1) as f64 / 1000.0);
        if due.is_finite() { armed.set(Some(due)); tx.wake_at_key(MODELS_REVEAL_WAKE_KEY, due); return; }
    }
    if armed.take().is_some() { tx.cancel_wake(MODELS_REVEAL_WAKE_KEY); }
}
fn cancel_reveal_wake(reveal: &Reveal, tx: &mut Tx) {
    if is_reveal_armed(reveal) { tx.cancel_wake(MODELS_REVEAL_WAKE_KEY); }
}

/// Switches to Settings › Models, clears its filter, expands the path to `provider`, and scrolls
/// and focuses its section header (`models.tsx:124-198, 269-285`).
pub(super) fn open_for_provider(s: &mut dyn SettingsHost, provider: &str, tx: &mut Tx) {
    s.settings_pages_mut().search = rune::TextEdit::new("");
    super::open_page(s, super::Page::Models, tx);
    let (was_armed, deadline_ms, origin) = (is_reveal_armed(&s.settings_pages().models_reveal), s.now_ms() + REVEAL_TIMEOUT_MS, server(s));
    s.settings_pages_mut().models_reveal = Reveal::Waiting { provider: provider.to_owned(), server: origin, deadline_ms, expanded: false, armed_clock: Cell::new(None) };
    poll(s, tx);
    if was_armed && !is_reveal_armed(&s.settings_pages().models_reveal) { tx.cancel_wake(MODELS_REVEAL_WAKE_KEY); }
    if !matches!(s.settings_pages().models_reveal, Reveal::Idle) { tx.wake_after(Duration::ZERO); }
}

pub(crate) fn cancel_reveal(s: &mut dyn SettingsHost) {
    let cur = &s.settings_pages().models_reveal;
    if matches!(cur, Reveal::Idle | Reveal::Cancelling) { return; }
    let next = if is_reveal_armed(cur) { Reveal::Cancelling } else { Reveal::Idle };
    s.settings_pages_mut().models_reveal = next;
}

pub fn poll(s: &mut dyn SettingsHost, tx: &mut Tx) -> bool {
    let pages = s.settings_pages();
    let reveal_server = match &pages.models_reveal {
        Reveal::Idle => return false,
        Reveal::Cancelling => { s.settings_pages_mut().models_reveal = Reveal::Idle; tx.cancel_wake(MODELS_REVEAL_WAKE_KEY); return false; }
        Reveal::Waiting { server: reveal_server, .. } | Reveal::Scroll { server: reveal_server, .. } => reveal_server,
    };
    if !s.settings_open() || pages.page != super::Page::Models || server(s) != *reveal_server {
        cancel_reveal_wake(&pages.models_reveal, tx);
        s.settings_pages_mut().models_reveal = Reveal::Idle;
        return false;
    }
    if let Reveal::Waiting { provider, deadline_ms, armed_clock, .. } = &pages.models_reveal {
        let (deadline_ms, now_ms) = (*deadline_ms, s.now_ms());
        // Typing a search filter cancels the reveal so it never fights the user (`machine.ts:98`).
        if !pages.search.text.trim().is_empty() || now_ms >= deadline_ms {
            cancel_reveal_wake(&pages.models_reveal, tx);
            s.settings_pages_mut().models_reveal = Reveal::Idle;
            return false;
        }
        if !s.models().iter().any(|m| m.provider() == provider.as_str()) {
            arm_reveal_wake(armed_clock, now_ms, deadline_ms, tx);
            return false;
        }
    }
    let state = std::mem::take(&mut s.settings_pages_mut().models_reveal);
    cancel_reveal_wake(&state, tx);
    match state {
        Reveal::Idle | Reveal::Cancelling => false,
        Reveal::Waiting { provider, server: reveal_server, expanded, .. } => {
            if !expanded {
                let has_paid = s.models().iter().any(|m| m.provider() == provider && !m.free());
                let in_console = has_paid && console_ids(s).is_some_and(|cg| cg.contains(&provider));
                if in_console {
                    Folds::expand(s, &[CONSOLE_GROUP_KEY, provider.as_str()]);
                } else {
                    Folds::expand(s, &[provider.as_str()]);
                }
            }
            s.settings_pages_mut().models_reveal = Reveal::Scroll { provider, server: reveal_server };
            tx.instant();
            tx.wake_after(Duration::ZERO);
            true
        }
        Reveal::Scroll { provider, .. } => {
            tx.instant();
            tx.scroll_into_view(format!("settings-models-provider-{provider}"));
            tx.focus(format!("settings-models-trigger-{provider}"), true);
            true
        }
    }
}

type FoldCache = Option<(Option<String>, HashSet<String>)>;

/// The providers folded shut, kept per server under Desktop's global
/// `settings-v2.models.providers` (`collapsed`, by provider): read the first time Models
/// draws for each server, written on each fold.
#[derive(Default)]
pub struct Folds {
    cache: RefCell<FoldCache>,
    last_mounted: Cell<Option<(usize, u64)>>,
}

impl Folds {
    fn load(srv: Option<&str>) -> HashSet<String> {
        srv.map(|base| {
            let all = read();
            all[base]["collapsed"]
                .as_object()
                .or_else(|| all["collapsed"].as_object())
                .into_iter()
                .flatten()
                .filter(|(_, shut)| shut.as_bool() == Some(true))
                .map(|(provider, _)| provider.clone())
                .collect()
        })
        .unwrap_or_default()
    }

    fn with<R>(&self, s: &dyn SettingsHost, f: impl FnOnce(&HashSet<String>) -> R) -> R {
        let srv = server(s);
        {
            let cache = self.cache.borrow();
            if let Some((cached, shut)) = cache.as_ref()
                && *cached == srv
            {
                return f(shut);
            }
        }
        let loaded = Self::load(srv.as_deref());
        let mut cache = self.cache.borrow_mut();
        let entry = cache.insert((srv, loaded));
        f(&entry.1)
    }

    /// Folds `provider` shut, or open again, and saves the folds.
    fn toggle(s: &mut dyn SettingsHost, provider: &str) {
        let mut shut = s.settings_pages().collapsed.with(s, Clone::clone);
        if !shut.remove(provider) {
            shut.insert(provider.to_owned());
        }
        Self::save(s, shut);
    }

    /// Expands only the specified keys so the saved layout of other providers is kept (`models.tsx:135`).
    fn expand(s: &mut dyn SettingsHost, providers: &[&str]) {
        let mut shut = s.settings_pages().collapsed.with(s, Clone::clone);
        let mut changed = false;
        for p in providers {
            changed |= shut.remove(*p);
        }
        if changed {
            Self::save(s, shut);
        }
    }

    fn save(s: &mut dyn SettingsHost, shut: HashSet<String>) {
        let srv = server(s);
        if let Some(base) = srv.as_deref() {
            let collapsed: serde_json::Map<String, Value> = shut.iter().map(|p| (p.clone(), Value::Bool(true))).collect();
            opencode_platform::storage::update_json(stored::GLOBAL, KEY, |all| {
                all.insert(base.to_owned(), json!({ "collapsed": collapsed }));
            });
        }
        s.settings_pages_mut().collapsed = Folds { cache: RefCell::new(Some((srv, shut))), last_mounted: Cell::new(None) };
    }
}

const KEY: &str = "settings-v2.models.providers";

fn read() -> Value {
    opencode_platform::storage::read_json(stored::GLOBAL, KEY).unwrap_or_else(|| json!({}))
}

/// The server the folds are kept for; none while nothing persists (headless, a fixture).
fn server(s: &dyn SettingsHost) -> Option<String> {
    s.persists().then(|| s.live_server_base()).flatten()
}

// `packages/app/src/providers/catalog/order.ts` (`opencode#66736`).
pub(super) const POPULAR: [&str; 10] = ["opencode-go", "opencode", "google-ai-plan", "openai", "anthropic", "claude-agent", "github-copilot", "google", "openrouter", "vercel"];

/// Groups non-speed models by provider in Desktop's order (popular providers first, then by
/// provider display name, then by model name), optionally filtered by `query`.
pub(super) fn group_models<'a>(models: &'a [Model], query: &str) -> Vec<(String, Vec<&'a Model>)> {
    if models.is_empty() {
        return Vec::new();
    }
    let query = opencode_search::model_search::Query::new(query);
    let order = cache::sorted_non_speed_order(models);
    let mut out: Vec<(String, Vec<&Model>)> = Vec::new();
    for &idx in order.iter() {
        let m = &models[idx];
        if query.score(&[m.group.as_ref(), m.name.as_ref(), m.id()]).is_none() {
            continue;
        }
        match out.last_mut() {
            Some((p, items)) if p.as_str() == m.provider() => items.push(m),
            _ => out.push((m.provider().to_owned(), vec![m])),
        }
    }
    out
}

/// The models the search finds, each provider's together by name.
fn groups(s: &dyn SettingsHost) -> Vec<(String, Vec<&Model>)> {
    let query = s.settings_pages().search.text.trim();
    group_models(s.models(), query)
}

fn toggle_provider_fold(s: &mut dyn SettingsHost, provider: &str, tx: &mut Tx) {
    tx.instant();
    Folds::toggle(s, provider);
}

fn toggle_model_visibility(s: &mut dyn SettingsHost, key: &str, visible: bool, tx: &mut Tx) {
    // Only a pointer click can duplicate a painted press. A drag ending away from its
    // origin produces no click, so never consume the next keyboard or accessibility action.
    if tx.press_point().is_some() && !tx.touch_tap() && consume_paint_click(s) {
        return;
    }
    tx.instant();
    s.set_model_visibility(key, visible);
}

fn consume_paint_click(s: &mut dyn SettingsHost) -> bool {
    let paint = &mut s.settings_pages_mut().models_paint;
    if !paint.suppresses_click() {
        return false;
    }
    let _ = paint.step(PaintEvent::ClickConsumed);
    true
}

fn paint_model_drag(s: &mut dyn SettingsHost, key: &str, shown: bool, d: &mut Drag, tx: &mut Tx) {
    if d.touch() || tx.button() != PointerButton::Primary {
        return tx.live_only();
    }
    let point = d.window_point();
    let from = d.data_xy();
    d.set_data_xy(point);
    match d.phase {
        Phase::Down => {
            let paint = &mut s.settings_pages_mut().models_paint;
            if let Some(effect) = paint.step(PaintEvent::RowPressed { key, visible: shown }) {
                tx.instant();
                s.set_model_visibility(&effect.key, effect.visible);
            }
            return;
        }
        Phase::Up if d.cancelled() => {
            let _ = s.settings_pages_mut().models_paint.step(PaintEvent::PointerCancelled);
            return tx.live_only();
        }
        Phase::Move | Phase::Up => {}
    }

    // A release can carry the last bit of travel, even without a preceding Move.
    let effects = s.settings_pages().models_paint.sweep(from, point, &|key, visible| {
        s.models().iter().find(|m| m.key.as_ref() == key).is_some_and(|m| s.model_visible(m) != visible)
    });
    if d.phase == Phase::Up {
        let _ = s.settings_pages_mut().models_paint.step(PaintEvent::PointerReleased);
    }
    if effects.is_empty() {
        return tx.live_only();
    }
    tx.instant();
    for effect in effects {
        s.set_model_visibility(&effect.key, effect.visible);
    }
}

fn set_provider_visibility(s: &mut dyn SettingsHost, provider: &str, visible: bool, free: bool, tx: &mut Tx) {
    tx.instant();
    let keys: Vec<String> = s
        .models()
        .iter()
        .filter(|m| !m.is_speed() && m.provider() == provider && m.free() == free)
        .map(|m| m.key.to_string())
        .collect();
    for key in keys {
        s.set_model_visibility(&key, visible);
    }
}

#[inline(never)]
fn retain_mounted_models(s: &dyn SettingsHost, split: &opencode_kit::model::FreeSplit<'_>, managed: Option<&ConsoleIds>, searching: bool) -> bool {
    let pages = s.settings_pages();
    pages.collapsed.with(s, |collapsed| {
        let open = |key: &str| searching || !collapsed.contains(key);
        let console_open = open(CONSOLE_GROUP_KEY);
        let visible = |category: &str| open(category) && (console_open || !managed.is_some_and(|cg| cg.contains(category)));
        let mut h = DefaultHasher::new();
        let mut count = 0usize;
        for g in split.groups.iter().chain(&split.free) {
            if visible(&g.category) {
                for m in &g.items {
                    m.key.hash(&mut h);
                    count += 1;
                }
            }
        }
        let stamp = (count, h.finish());
        if pages.collapsed.last_mounted.get() != Some(stamp) {
            // A search or fold can put a new row at an unmounted row's old coordinates.
            if count == 0 {
                pages.models_paint.retain_keys(|_| false);
            } else {
                let mut mounted: HashSet<&str> = HashSet::with_capacity(count);
                for g in split.groups.iter().chain(&split.free) {
                    if visible(&g.category) {
                        mounted.extend(g.items.iter().map(|m| m.key.as_ref()));
                    }
                }
                pages.models_paint.retain_keys(|key| mounted.contains(key));
            }
            pages.collapsed.last_mounted.set(Some(stamp));
        }
        console_open
    })
}

#[inline(never)]
fn models_empty_state(p: &Pal, searching: bool, query: &str) -> El {
    if searching {
        tab_no_results(p, "settings-models-empty", query)
    } else {
        row().key("settings-models-empty").w_full().py(48.0).center().child(text(t!("dialog.model.empty")).font(NAME_REGULAR).color(p.muted))
    }
}

#[inline(never)]
fn models_page_frame(p: &Pal, switcher: Option<El>, filter: El, sections: Vec<El>) -> El {
    let body = col().key("settings-models").w_full().gap(12.0).children(sections);
    let head = col().w_full().gap(24.0)
        .child(header_with(p, t!("settings.models.title"), t!("settings.models.description"), switcher))
        .child(filter);
    page(p, "settings-models-page", head, body)
}

#[inline(never)]
fn is_section_open(s: &dyn SettingsHost, key: &str, searching: bool) -> bool {
    searching || !s.settings_pages().collapsed.with(s, |collapsed| collapsed.contains(key))
}

#[inline(never)]
fn collect_console_nested<'a, 'm>(split: &'a opencode_kit::model::FreeSplit<'m>, cg: &ConsoleIds) -> Vec<(&'a String, &'a Vec<&'m Model>)> {
    split.groups.iter().filter(|x| cg.contains(&x.category)).map(|x| (&x.category, &x.items)).collect()
}

const PROVIDER_KEY_PREFIX: &str = "settings-models-provider-";
const GROUP_MENU_KEY_PREFIX: &str = "settings-models-group-menu-";

#[inline(never)]
fn provider_trigger_key(category: &str) -> String {
    format!("settings-models-trigger-{category}")
}

#[inline(never)]
fn console_provider_name(provider: &str, models: &[&Model]) -> String {
    models.first().map_or_else(|| provider.to_owned(), |m| m.group.to_string())
}

#[inline(never)]
fn apply_provider_visibility_pick(s: &mut dyn SettingsHost, pid: &str, free: bool, picked: Option<&str>, tx: &mut Tx) {
    match picked {
        Some("enable") => set_provider_visibility(s, pid, true, free, tx),
        Some("disable") => set_provider_visibility(s, pid, false, free, tx),
        _ => {}
    }
}

#[inline(never)]
fn record_model_rect(s: &dyn SettingsHost, key: &str, rect: [f32; 4], tx: &mut Tx) {
    s.settings_pages().models_paint.record_rect(key, rect);
    tx.live_only();
}

#[inline(never)]
pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    let searching = !s.settings_pages().search.text.trim().is_empty();
    let split = opencode_kit::model::split_free_models(groups(s));
    let managed = console_ids(s);
    let console_open = retain_mounted_models(s, &split, managed.as_ref(), searching);
    let mut sections = Vec::new();
    if !s.settings().model_roles() {
        sections.push(super::roles::title_model_section(s, p));
    }
    if split.groups.is_empty() && split.free.is_none() {
        sections.push(models_empty_state(p, searching, &s.settings_pages().search.text));
    } else {
        let mut emitted_console = false;
        for g in &split.groups {
            if let Some(cg) = &managed && cg.contains(&g.category) {
                if !emitted_console {
                    emitted_console = true;
                    let nested = collect_console_nested(&split, cg);
                    sections.push(console_section(s, p, cg, &nested, console_open, searching));
                }
                continue;
            }
            sections.push(group(s, p, &g.category, &g.items, false, is_section_open(s, &g.category, searching), searching));
        }
        if let Some(free) = &split.free {
            sections.push(group(s, p, &free.category, &free.items, true, is_section_open(s, &free.category, searching), searching));
        }
    }
    let filter = filter_field::<H>(p, "settings-models-search", t!("dialog.model.search.placeholder"), &s.settings_pages().search, |st| &mut st.search);
    models_page_frame(p, super::servers::switcher(s, p), filter, sections)
}

#[inline(never)]
fn section_header_trigger_face(p: &Pal, key: &str, icon_el: El, title: &str, badge_text: Option<&str>, open: bool) -> El {
    let mut label = row().gap(8.0).center_y().child(icon_el).child(text(title.to_owned()).font(NAME).color(p.text));
    if let Some(ws) = badge_text {
        label = label.child(badge(p, ws));
    }
    row().key(key.to_owned()).role("button").label(title.to_owned()).expanded(open)
        .shrink().min_w(0.0).h(28.0).pt(4.0).pr(8.0).pb(4.0).pl(4.0).gap(4.0).center_y().radius(4.0).focus_default(p)
        .child(
            el().size(20.0, 20.0).center()
                // `.settings-models-group-chevron` (`provider-group.tsx:100`): default 16 pt `<Icon name="chevron-down" />`.
                .child(opencode_ui::style::turn_icon(icon(&ic::CHEVRON_DOWN, 16.0).color(p.icon_muted), if open { 0.0 } else { -std::f32::consts::FRAC_PI_2 }).mirror_in_rtl()),
        )
        .child(label)
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn section_header_trigger<H: SettingsHost + 'static>(
    p: &Pal,
    key: &str,
    fold_key: String,
    icon_el: El,
    title: String,
    badge_text: Option<&str>,
    open: bool,
    searching: bool,
) -> El {
    let trigger = section_header_trigger_face(p, key, icon_el, &title, badge_text, open);
    if searching {
        trigger.disabled(true)
    } else {
        trigger.hover(p.layer2).on_press(move |s: &mut H, tx: &mut Tx| toggle_provider_fold(s, &fold_key, tx))
    }
}

#[inline(never)]
fn models_digest(s: &dyn SettingsHost, models: &[&Model]) -> u64 {
    let mut h = DefaultHasher::new();
    models.len().hash(&mut h);
    for m in models {
        (&*m.key, &*m.name, s.model_visible(m)).hash(&mut h);
    }
    h.finish()
}

#[inline(never)]
fn console_rail_face(p: &Pal) -> El {
    el().key("settings-models-console-rail").pin(Some(-4.0), Some(0.0), None, Some(0.0)).w(20.0).hover_group()
        .child(el().pin(Some(4.0), Some(0.0), None, Some(0.0)).w(1.0).fill(p.border).group_opacity(0.5, 1.0))
}

#[inline(never)]
fn console_section_frame(trigger: El, open: bool, rail_and_cards: Option<(El, Vec<El>)>) -> El {
    let mut section = col().key("settings-models-console").w_full().gap(12.0).pb(if open { 12.0 } else { 0.0 })
        .child(row().key("settings-models-group-header").w_full().h(28.0).center_y().child(trigger));
    if let Some((rail, cards)) = rail_and_cards {
        section = section.child(col().key("settings-models-console-groups").ml(14.0).pl(16.0).child(rail).child(col().w_full().gap(8.0).children(cards)));
    }
    section
}

/// OpenCode Console workspace section (`ProviderModelSections` managed branch, `provider-group.tsx:172-218`):
/// collapsible `OpenCode` + workspace badge over indented provider cards with a clickable collapse rail.
#[inline(never)]
fn console_section<H: SettingsHost + PopupHost + 'static>(
    s: &H,
    p: &Pal,
    cg: &ConsoleIds,
    nested: &[(&String, &Vec<&Model>)],
    open: bool,
    searching: bool,
) -> El {
    let trigger = section_header_trigger::<H>(
        p, "trigger", CONSOLE_GROUP_KEY.to_owned(), widgets::provider_mark("opencode", p.icon),
        t!("provider.connect.opencode.name").to_owned(), Some(&cg.workspace), open, searching,
    );
    let rail_and_cards = open.then(|| {
        let count = nested.len();
        let cards: Vec<El> = nested.iter().enumerate().map(|(idx, (provider, models))| {
            let expanded = is_section_open(s, provider, searching);
            console_provider_card(s, p, provider, models, expanded, searching, expanded && idx + 1 < count)
        }).collect();
        let mut rail = console_rail_face(p);
        if !searching {
            rail = rail.on_press(|s: &mut H, tx: &mut Tx| toggle_provider_fold(s, CONSOLE_GROUP_KEY, tx));
        }
        (rail, cards)
    });
    console_section_frame(trigger, open, rail_and_cards)
}

/// Nested card for a Console-managed provider (`ProviderModelGroup`, `provider-group.tsx:225-293`),
/// with its `⋯` menu offering Enable all / Disable all models.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn console_provider_card<H: SettingsHost + PopupHost + 'static>(
    s: &H,
    p: &Pal,
    provider: &str,
    models: &[&Model],
    open: bool,
    searching: bool,
    trailing_mb: bool,
) -> El {
    let menu_open = with_prefixed_key(GROUP_MENU_KEY_PREFIX, provider, |a| s.popup().open_at(a));
    let name = models.first().map(|m| m.group.as_str());
    let rows_hash = open.then(|| models_digest(s, models));
    let version = (
        provider,
        name,
        open,
        searching,
        trailing_mb,
        menu_open,
        rows_hash,
        super::pal_key(p),
        opencode_i18n::locale().id(),
        opencode_ui::style::settled_software(),
    );
    with_prefixed_key(PROVIDER_KEY_PREFIX, provider, |key| {
        rune::memo(key, version, || {
            let anchor = format!("{GROUP_MENU_KEY_PREFIX}{provider}");
            build_console_provider_card(s, p, provider, models, open, searching, trailing_mb, anchor, menu_open)
        })
    })
}

#[inline(never)]
fn console_provider_trigger_face(p: &Pal, provider: &str, name: &str, open: bool) -> El {
    with_prefixed_key("settings-models-trigger-", provider, |k| row().key(k)).role("button").label(name.to_owned()).expanded(open)
        .grow(1.0).shrink().min_w(0.0).min_h(48.0).px(16.0).py(12.0).gap(8.0).center_y().radius(8.0).focus_inset(p)
        .child(widgets::provider_mark(provider, p.icon))
        .child(text(name.to_owned()).font(NAME).color(p.text).truncate().shrink().min_w(0.0))
        .child(opencode_ui::style::turn_icon(icon(&ic::CHEVRON_DOWN, 14.0).color(p.icon_muted), if open { 0.0 } else { -std::f32::consts::FRAC_PI_2 }).mirror_in_rtl())
}

#[inline(never)]
fn console_provider_card_frame(p: &Pal, trigger: El, dots: El, menu_open: bool, rows: Option<Vec<El>>, trailing_mb: bool) -> El {
    let header = row().key("header").w_full().center_y().radius(8.0)
        .fill(if menu_open { p.layer2 } else { Color::TRANSPARENT }).hover(p.layer2)
        .child(trigger).child(row().pr(12.0).center_y().child(dots));
    let mut card = col().w_full().radius(8.0).fill(p.layer1).box_shadow(Pal::ring_in(p.border_muted)).clip_rounded(8.0).child(header);
    if let Some(rows) = rows {
        let n = rows.len();
        let mut inner = col().w_full().px(16.0).child(rule(0.5, p.border));
        for (at, row_el) in rows.into_iter().enumerate() {
            inner = inner.child(row_el);
            if at + 1 < n {
                inner = inner.child(rule(0.5, p.border));
            }
        }
        card = card.child(inner);
    }
    if trailing_mb { card.mb(4.0) } else { card }
}

#[inline(never)]
fn build_provider_visibility_menu() -> Menu {
    Menu::new(t!("common.moreOptions")).align(Align::End).gap(4.0)
        .item(Item::new("enable", t!("settings.models.enableAll")))
        .item(Item::new("disable", t!("settings.models.disableAll")))
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn build_console_provider_card<H: SettingsHost + PopupHost + 'static>(
    s: &H, p: &Pal, provider: &str, models: &[&Model], open: bool, searching: bool, trailing_mb: bool, anchor: String, menu_open: bool,
) -> El {
    let name = console_provider_name(provider, models);
    let fold = provider.to_owned();
    let trigger = console_provider_trigger_face(p, provider, &name, open);
    let trigger = if searching { trigger.disabled(true) } else { trigger.on_press(move |s: &mut H, tx: &mut Tx| toggle_provider_fold(s, &fold, tx)) };
    let dots = provider_visibility_menu::<H>(p, anchor, provider, false, menu_open);
    let rows = open.then(|| models.iter().map(|m| model_row(s, p, m)).collect());
    console_provider_card_frame(p, trigger, dots, menu_open, rows, trailing_mb)
}

/// Provider header `⋯` menu offering bulk Enable all / Disable all models
/// (`ProviderVisibilityMenu`, `provider-group.tsx:250-271`, `opencode#67756`).
#[inline(never)]
fn provider_visibility_menu<H: SettingsHost + PopupHost + 'static>(p: &Pal, anchor: String, provider: &str, free: bool, menu_open: bool) -> El {
    let (provider_for_menu, anchor_click) = (provider.to_owned(), anchor.clone());
    popup::dots_menu_button::<H>(p, anchor, t!("common.moreOptions"), 24.0, menu_open, move |s: &mut H, tx: &mut Tx| {
        let pid = provider_for_menu.clone();
        popup::open(s, build_provider_visibility_menu(), anchor_click.clone(), tx, move |s: &mut H, picked, tx| {
            apply_provider_visibility_pick(s, &pid, free, picked, tx);
        });
    })
}

/// A direct provider's section: its header folds it and offers the bulk visibility menu; its models
/// sit in a catalog list with their switches (`provider-group.tsx`, `opencode#67756`).
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn group<H: SettingsHost + PopupHost + 'static>(
    s: &H,
    p: &Pal,
    category: &str,
    models: &[&Model],
    free: bool,
    open: bool,
    searching: bool,
) -> El {
    let menu_open = with_prefixed_key(GROUP_MENU_KEY_PREFIX, category, |a| s.popup().open_at(a));
    let provider_id = models.first().map_or(category, |m| m.provider());
    let group_name = (!free).then(|| models.first().map(|m| m.group.as_str()));
    let rows_hash = open.then(|| models_digest(s, models));
    let version = (
        category,
        provider_id,
        free,
        group_name,
        open,
        searching,
        menu_open,
        rows_hash,
        super::pal_key(p),
        opencode_i18n::locale().id(),
        opencode_ui::style::settled_software(),
    );
    with_prefixed_key(PROVIDER_KEY_PREFIX, category, |key| {
        rune::memo(key, version, || {
            let anchor = format!("{GROUP_MENU_KEY_PREFIX}{category}");
            build_group(s, p, category, models, free, open, searching, anchor, menu_open)
        })
    })
}

#[inline(never)]
fn group_display_name(category: &str, models: &[&Model], free: bool) -> String {
    // Free models sit in their own section labeled "OpenCode Free"; paid providers keep their own name (`provider-group.tsx:106-107`).
    if free {
        t!("provider.connect.opencode.freeName").to_owned()
    } else {
        models.first().map_or_else(|| category.to_owned(), |m| m.group.to_string())
    }
}

#[inline(never)]
fn group_frame(p: &Pal, trigger: El, dots: El, rows: Option<Vec<El>>) -> El {
    let mut section = col().w_full().gap(12.0).pb(if rows.is_some() { 12.0 } else { 0.0 })
        .child(row().key("settings-models-group-header").w_full().h(28.0).gap(8.0).center_y().justify_between().child(trigger).child(dots));
    if let Some(rows) = rows {
        section = section.child(catalog(p, "settings-models-list", rows));
    }
    section
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn build_group<H: SettingsHost + PopupHost + 'static>(
    s: &H, p: &Pal, category: &str, models: &[&Model], free: bool, open: bool, searching: bool, anchor: String, menu_open: bool,
) -> El {
    let provider_id = models.first().map_or(category, |m| m.provider());
    let name = group_display_name(category, models, free);
    let trigger = section_header_trigger::<H>(p, &provider_trigger_key(category), category.to_owned(), widgets::provider_mark(provider_id, p.icon), name, None, open, searching);
    let dots = provider_visibility_menu::<H>(p, anchor, provider_id, free, menu_open);
    let rows = open.then(|| models.iter().map(|m| model_row(s, p, m)).collect());
    group_frame(p, trigger, dots, rows)
}

#[inline(never)]
fn model_row<H: SettingsHost + 'static>(s: &H, p: &Pal, m: &Model) -> El {
    let shown = s.model_visible(m);
    let version = (&*m.key, &*m.name, shown, super::pal_key(p), opencode_i18n::locale().id());
    with_prefixed_key("settings-model-", &m.key, |key| {
        rune::memo(key, version, || build_model_row::<H>(p, m, shown))
    })
}

#[inline(never)]
fn model_row_frame(p: &Pal, name: &str, switch: El) -> El {
    row().w_full().py(16.0).gap(16.0).center_y().cursor(Cursor::Pointer)
        .child(text(name.to_owned()).font(NAME_REGULAR).color(p.text).grow(1.0).shrink().min_w(0.0).truncate().help_when_truncated(name.to_owned()).help_above())
        .child(switch)
}

#[inline(never)]
fn build_model_row<H: SettingsHost + 'static>(p: &Pal, m: &Model, shown: bool) -> El {
    let key: Rc<str> = Rc::from(m.key.as_ref());
    let (press_key, layout_key, drag_key) = (key.clone(), key.clone(), key.clone());
    // Rune delivers the drag to the innermost press target. Cover the switch itself as
    // well as its row, like the delegated pointerdown in packages/app/src/providers/models/paint.ts.
    let drag = DragHandler::new(move |s: &mut H, d, tx| paint_model_drag(s, &drag_key, shown, d, tx));
    let switch = Switch::new(shown).web().label(m.name.to_string()).hide_label()
        .on_toggle_tx(move |s: &mut H, tx: &mut Tx| toggle_model_visibility(s, &key, !shown, tx))
        .build(&kit(p))
        .on_drag_handler(drag.clone());
    model_row_frame(p, &m.name, switch)
        .on_layout_tx(move |s: &mut H, rect, tx: &mut Tx| record_model_rect(s, &layout_key, rect, tx))
        .on_drag_handler(drag)
        .on_press(move |s: &mut H, tx: &mut Tx| toggle_model_visibility(s, &press_key, !shown, tx))
}
