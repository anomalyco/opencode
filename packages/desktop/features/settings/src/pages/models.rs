//! Settings › Models (`settings/models/models.tsx`): every model the server lists, by provider,
//! each with a switch that shows or hides it in the model list, a search over them, and each
//! provider folding shut.

mod cache;
#[cfg(target_arch = "wasm32")]
pub mod split_bridge;
mod view;

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::time::Duration;

use opencode_i18n::t;
use opencode_kit::model::Model;
use opencode_ui::palette::Pal;
use opencode_ui::popup::PopupHost;
use rune::{Cursor, El, TextEdit, Tx, WakeKey, row, text};
use serde_json::{Value, json};

use super::{NAME_REGULAR, filter_field};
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
pub(crate) struct ConsoleIds {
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

fn poll_ready_to_advance(
    s: &mut dyn SettingsHost,
    tx: &mut Tx,
    allow_advance: bool,
    chunk_failed: bool,
) -> bool {
    let pages = s.settings_pages();
    let reveal_server = match &pages.models_reveal {
        Reveal::Idle => return false,
        Reveal::Cancelling => { s.settings_pages_mut().models_reveal = Reveal::Idle; tx.cancel_wake(MODELS_REVEAL_WAKE_KEY); return false; }
        Reveal::Waiting { server: reveal_server, .. } | Reveal::Scroll { server: reveal_server, .. } => reveal_server,
    };
    if chunk_failed || !s.settings_open() || pages.page != super::Page::Models || server(s) != *reveal_server {
        cancel_reveal_wake(&pages.models_reveal, tx);
        s.settings_pages_mut().models_reveal = Reveal::Idle;
        return false;
    }
    if let Reveal::Waiting { provider, deadline_ms, armed_clock, .. } = &pages.models_reveal {
        let (deadline_ms, now_ms) = (*deadline_ms, s.now_ms());
        // Typing a search filter cancels the reveal so it never fights the user (`machine.ts:98`).
        if !pages.search.text.trim().is_empty() {
            cancel_reveal_wake(&pages.models_reveal, tx);
            s.settings_pages_mut().models_reveal = Reveal::Idle;
            return false;
        }
        // Check provider availability before expiring the deadline so a slow `settings_models`
        // chunk download never discards an already-available provider reveal.
        if s.models().iter().any(|m| m.provider() == provider.as_str()) {
            if !allow_advance {
                if armed_clock.take().is_some() {
                    tx.cancel_wake(MODELS_REVEAL_WAKE_KEY);
                }
                return false;
            }
        } else if now_ms >= deadline_ms {
            cancel_reveal_wake(&pages.models_reveal, tx);
            s.settings_pages_mut().models_reveal = Reveal::Idle;
            return false;
        } else {
            arm_reveal_wake(armed_clock, now_ms, deadline_ms, tx);
            return false;
        }
    } else if !allow_advance {
        return false;
    }
    cancel_reveal_wake(&pages.models_reveal, tx);
    true
}

/// Advances any pending Providers -> Models reveal (delegates reveal advancement through
/// `split_bridge` on `wasm32` so folds and `scroll_into_view` stay in `settings_models`).
pub fn poll(s: &mut dyn SettingsHost, tx: &mut Tx) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let ready = split_bridge::is_ready();
        let replayed = ready && split_bridge::replay_pending_title_model_highlight(s, tx);
        let failed = matches!(split_bridge::load_state(), split_bridge::LoadState::Failed { .. });
        if !poll_ready_to_advance(s, tx, ready, failed) {
            return replayed;
        }
        replayed | split_bridge::advance_poll(s, tx)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !poll_ready_to_advance(s, tx, true, false) {
            return false;
        }
        poll_impl(s, tx)
    }
}

#[inline(never)]
fn poll_impl(s: &mut dyn SettingsHost, tx: &mut Tx) -> bool {
    let state = std::mem::take(&mut s.settings_pages_mut().models_reveal);
    match state {
        Reveal::Idle | Reveal::Cancelling => false,
        Reveal::Waiting { provider, server: reveal_server, expanded, .. } => {
            if !expanded {
                let has_paid = s.models().iter().any(|m| m.provider() == provider && !m.free());
                let in_console = has_paid && console_ids_resolved(s).is_some_and(|cg| cg.contains(&provider));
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

#[inline]
fn console_ids_resolved(s: &dyn SettingsHost) -> Option<ConsoleIds> {
    #[cfg(target_arch = "wasm32")]
    {
        split_bridge::console_ids(s)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        console_ids(s)
    }
}

#[inline]
fn group_models_resolved<'a>(models: &'a [Model], query: &str) -> Vec<(String, Vec<&'a Model>)> {
    #[cfg(target_arch = "wasm32")]
    {
        split_bridge::group_models(models, query)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        group_models(models, query)
    }
}

fn search_filter_impl<H: SettingsHost + 'static>(p: &Pal, edit: &TextEdit) -> El {
    filter_field::<H>(p, "settings-models-search", t!("dialog.model.search.placeholder"), edit, |st| &mut st.search)
}

/// Settings › Models page (delegates through `split_bridge` on `wasm32`).
#[inline]
pub fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    #[cfg(target_arch = "wasm32")]
    {
        split_bridge::view(s, p)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        view::view_impl(s, p)
    }
}

// Kept in `models.rs` to match `scripts/cursor-allow.txt`; called only from `models::view` so it
// still links exclusively into `settings_models` on split web builds.
#[inline(never)]
fn model_row_frame(p: &Pal, name: &str, switch: El) -> El {
    row().w_full().py(16.0).gap(16.0).center_y().cursor(Cursor::Pointer)
        .child(text(name.to_owned()).font(NAME_REGULAR).color(p.text).grow(1.0).shrink().min_w(0.0).truncate().help_when_truncated(name.to_owned()).help_above())
        .child(switch)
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
#[inline]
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
