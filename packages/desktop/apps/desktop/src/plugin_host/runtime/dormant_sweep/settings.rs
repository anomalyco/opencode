//! Page-scoped Settings plugin wake, visibility checks, and watchdog retries.
//!
//! Dormant `Record`s already supply rail entries (`settings_page_ids`), search rows
//! (`contrib::settings_search`), and shortcuts (`commands::commands`), so opening or switching
//! Settings pages only wakes plugins contributing to the currently visible page.

use opencode_plugin_runtime::dormant::Record;

use super::source_active;
use super::super::plugin::Contribs;
use crate::App;
use crate::plugin_host::{Life, LifeEvent, Plugin, PluginHost, Tier, drive};
use crate::settings::pages::Page;

/// Maximum startup-watchdog retries per plugin per launch when Settings opens its page.
const MAX_WATCHDOG_RETRIES: u8 = 1;

/// Whether plugin `id`'s contributions (`c`, live or dormant) draw on Settings page `page`.
fn plugin_matches_settings_page(id: &str, c: &Contribs, page: &Page) -> bool {
    match page {
        Page::Plugin(key) => c
            .settings_pages
            .iter()
            .any(|s| s.spec.page.is_none() && (s.key == key.as_str() || s.spec.id == key.as_str())),
        Page::Servers => {
            c.settings_pages
                .iter()
                .any(|s| s.spec.page.map(|hp| hp.as_str()) == Some("servers"))
                || (!c.server_sources.is_empty() && source_active(id))
        }
        Page::Extensions => !c.settings.is_empty(),
        other => {
            let page_id = other.id();
            c.settings_pages
                .iter()
                .any(|s| s.spec.page.map(|hp| hp.as_str()) == Some(page_id))
        }
    }
}

/// Whether dormant `record` of plugin `id` draws on the active Settings page (when Settings is open).
pub(in super::super) fn record_matches_active_settings_page(app: &App, id: &str, record: &Record) -> bool {
    if !app.settings_open() {
        return false;
    }
    let Some(page) = app.kernel.slots.try_untracked(&crate::settings::SETTINGS_PAGES).map(|st| &st.page) else {
        return false;
    };
    let pages = record.window.get("settings_pages").map(Vec::as_slice).unwrap_or(&[]);
    match page {
        Page::Plugin(key) => pages.iter().any(|e| {
            e.spec.get("page").is_none_or(serde_json::Value::is_null)
                && (e.key == key.as_str()
                    || e.spec.get("id").and_then(serde_json::Value::as_str) == Some(key.as_str()))
        }),
        Page::Servers => {
            pages
                .iter()
                .any(|e| e.spec.get("page").and_then(serde_json::Value::as_str) == Some("servers"))
                || (record.window.get("server_sources").is_some_and(|es| !es.is_empty()) && source_active(id))
        }
        Page::Extensions => record.window.get("settings").is_some_and(|es| !es.is_empty()),
        other => {
            let page_id = other.id();
            pages
                .iter()
                .any(|e| e.spec.get("page").and_then(serde_json::Value::as_str) == Some(page_id))
        }
    }
}

/// Whether plugin `i` (`id`) is rendered by the currently visible Settings page.
pub(super) fn shown_on_active_settings_page(app: &App, i: usize, id: &str) -> bool {
    if !app.settings_open() {
        return false;
    }
    let Some(page) = app.kernel.slots.try_untracked(&crate::settings::SETTINGS_PAGES).map(|st| &st.page) else {
        return false;
    };
    let plugins = rune::Tracked::untracked(&app.plugins);
    let contribs = plugins.list[i].half.contribs.borrow();
    plugin_matches_settings_page(id, &contribs, page)
}

/// Contribution kinds adopted from `boot.later()` on first launches without cached records:
/// includes `Setting` and `SettingsPage` so rail entries and Settings search stay complete.
fn later_kinds_for_page(page: &Page) -> &'static [&'static str] {
    match page {
        Page::Shortcuts => &["Command", "Setting", "SettingsPage"],
        Page::Servers => &["Setting", "SettingsPage", "ServerSource"],
        _ => &["Setting", "SettingsPage"],
    }
}

fn errored_matches_page(id: &str, page: &Page) -> bool {
    let contribs = super::super::sources::contributions(id);
    match page {
        Page::General => id == "updater",
        Page::Extensions => contribs.contains(&"Setting"),
        Page::Servers => contribs.contains(&"ServerSource") && source_active(id),
        Page::Plugin(key) => {
            contribs.contains(&"SettingsPage")
                && (key == id || key.split('.').next() == Some(id))
        }
        _ => false,
    }
}

fn is_retryable_watchdog_plugin(plugins: &PluginHost, p: &Plugin, page: &Page) -> bool {
    p.tier == Tier::Bundled
        && !plugins.disabled.contains(&p.manifest.id)
        && matches!(&p.life, Life::Errored { error, .. } if error.contains("watchdog"))
        && errored_matches_page(&p.manifest.id, page)
        && plugins.dormant.watchdog_retries.get(&p.manifest.id).copied().unwrap_or(0)
            < MAX_WATCHDOG_RETRIES
}

/// Fast untracked check for whether the currently visible Settings page needs a dormant,
/// queued, or watchdog-retryable built-in plugin woken before it can draw.
pub(in super::super) fn has_shown_dormant_settings(app: &App) -> bool {
    if !app.settings_open() || super::super::engine::is_failed(app) {
        return false;
    }
    let Some(page) = app.kernel.slots.try_untracked(&crate::settings::SETTINGS_PAGES).map(|st| &st.page) else {
        return false;
    };
    let plugins = rune::Tracked::untracked(&app.plugins);
    if plugins.dormant.asleep.keys().any(|id| {
        !super::super::dormant::debug_held(id)
            && plugins
                .half(id)
                .is_some_and(|h| plugin_matches_settings_page(id, &h.contribs.borrow(), page))
    }) {
        return true;
    }
    if plugins.list.iter().any(|p| is_retryable_watchdog_plugin(plugins, p, page)) {
        return true;
    }
    if crate::storage::is_ready() && !plugins.boot.later().is_empty() {
        let kinds = later_kinds_for_page(page);
        if plugins.boot.later().iter().any(|f| {
            let contrib_kinds = super::super::sources::contributions(&f.manifest.id);
            f.tier != Tier::Bundled || kinds.iter().any(|k| contrib_kinds.contains(k))
        }) {
            return true;
        }
    }
    false
}

/// Settings is opening or switching pages: adopts only queued built-ins relevant to the active
/// Settings page (warm launches already have dormant records from `doze_owed`), wakes only
/// dormant plugins contributing to the active page, and retries any matching bundled settings
/// plugin killed by a startup watchdog.
pub fn wake_settings(app: &mut App) -> bool {
    super::super::boot::doze_owed(app);
    let Some(active_page) = app
        .kernel
        .slots
        .try_untracked(&crate::settings::SETTINGS_PAGES)
        .map(|st| st.page.clone())
    else {
        return false;
    };
    wake_settings_for_page(app, &active_page)
}

fn wake_settings_for_page(app: &mut App, page: &Page) -> bool {
    let adopted = super::super::boot::adopt_later_kinds(app, later_kinds_for_page(page));
    let woke = super::super::dormant::wake_owners_with_id(app, |id, c| {
        plugin_matches_settings_page(id, c, page)
    });
    let retried = retry_timed_out_settings(app, page);
    adopted || woke || retried
}

/// Retries bundled settings plugins relevant to `page` that hit a transient startup watchdog
/// timeout (at most once per launch), so a CPU burst during boot never permanently drops a
/// built-in Settings section.
fn retry_timed_out_settings(app: &mut App, page: &Page) -> bool {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let ids: Vec<(usize, String)> = plugins
        .list
        .iter()
        .enumerate()
        .filter(|(_, p)| is_retryable_watchdog_plugin(plugins, p, page))
        .map(|(i, p)| (i, p.manifest.id.clone()))
        .collect();
    let mut any = false;
    for (i, id) in ids {
        let n = app.plugins.dormant.watchdog_retries.entry(id.clone()).or_insert(0);
        *n += 1;
        eprintln!(
            "plugins: retrying {id} on Settings open after startup watchdog (attempt {n}/{MAX_WATCHDOG_RETRIES})"
        );
        drive(app, i, LifeEvent::Load);
        any = true;
    }
    any
}
