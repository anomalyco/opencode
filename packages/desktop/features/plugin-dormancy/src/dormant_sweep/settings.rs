//! Page-scoped Settings plugin wake, visibility checks, and watchdog retries.
//!
//! Dormant `Record`s already supply rail entries, search rows, and shortcuts, so opening or
//! switching Settings pages only wakes plugins contributing to the currently visible page.

#![forbid(unsafe_code)]

use opencode_plugin_runtime::contribs::Contribs;
use opencode_plugin_runtime::dormant::Record;
use opencode_plugin_runtime::machines::LifeEvent;
use opencode_plugin_runtime::sources::Tier;

use super::activity::source_active;
use super::super::dormant::core::{debug_held, wake_owners_with_id};
use super::super::dormant::host::{
    BoolAction, ContribsTarget, DormancyAction, HostQuery, HostU64, PluginDormancyHost, PluginLife,
    ReadMode, SettingsPage,
};

/// Maximum startup-watchdog retries per plugin per launch when Settings opens its page.
const MAX_WATCHDOG_RETRIES: u8 = 1;

/// Whether plugin `id`'s contributions (`c`, live or dormant) draw on Settings page `page`.
fn plugin_matches_settings_page(
    host: &dyn PluginDormancyHost,
    id: &str,
    c: &Contribs,
    page: SettingsPage<'_>,
) -> bool {
    match page {
        SettingsPage::Plugin(key) => {
            c.settings_pages.iter().any(|s| s.spec.page.is_none() && (s.key == key || s.spec.id == key))
        }
        SettingsPage::Servers => {
            c.settings_pages.iter().any(|s| s.spec.page.map(|hp| hp.as_str()) == Some("servers"))
                || (!c.server_sources.is_empty() && source_active(host, id))
        }
        SettingsPage::Extensions => !c.settings.is_empty(),
        other => {
            let page_id = other.id();
            c.settings_pages.iter().any(|s| s.spec.page.map(|hp| hp.as_str()) == Some(page_id))
        }
    }
}

/// Whether dormant `record` of plugin `id` draws on the active Settings page (when Settings is open).
pub fn record_matches_active_settings_page(
    host: &dyn PluginDormancyHost,
    id: &str,
    record: &Record,
) -> bool {
    if !host.query(HostQuery::SettingsOpen) {
        return false;
    }
    let Some(page) = host.active_settings_page() else { return false };
    let pages = record.window.get("settings_pages").map(Vec::as_slice).unwrap_or(&[]);
    match page {
        SettingsPage::Plugin(key) => pages.iter().any(|e| {
            e.spec.get("page").is_none_or(serde_json::Value::is_null)
                && (e.key == key
                    || e.spec.get("id").and_then(serde_json::Value::as_str) == Some(key))
        }),
        SettingsPage::Servers => {
            pages
                .iter()
                .any(|e| e.spec.get("page").and_then(serde_json::Value::as_str) == Some("servers"))
                || (record.window.get("server_sources").is_some_and(|es| !es.is_empty())
                    && source_active(host, id))
        }
        SettingsPage::Extensions => record.window.get("settings").is_some_and(|es| !es.is_empty()),
        other => {
            let page_id = other.id();
            pages
                .iter()
                .any(|e| e.spec.get("page").and_then(serde_json::Value::as_str) == Some(page_id))
        }
    }
}

/// Whether plugin `i` (`id`) is rendered by the currently visible Settings page.
pub(super) fn shown_on_active_settings_page(
    host: &dyn PluginDormancyHost,
    i: usize,
    id: &str,
) -> bool {
    if !host.query(HostQuery::SettingsOpen) {
        return false;
    }
    let Some(page) = host.active_settings_page() else { return false };
    host.with_contribs(ContribsTarget::At(i), ReadMode::Untracked, &mut |contribs| {
        plugin_matches_settings_page(host, id, contribs, page)
    })
}

/// Contribution kinds adopted from `boot.later()` on first launches without cached records:
/// includes `Setting` and `SettingsPage` so rail entries and Settings search stay complete.
fn later_kinds_for_page(page: SettingsPage<'_>) -> &'static [&'static str] {
    match page {
        SettingsPage::Shortcuts => &["Command", "Setting", "SettingsPage"],
        SettingsPage::Servers => &["Setting", "SettingsPage", "ServerSource"],
        _ => &["Setting", "SettingsPage"],
    }
}

fn errored_matches_page(host: &dyn PluginDormancyHost, id: &str, page: SettingsPage<'_>) -> bool {
    let contribs = host.source_contributions(id);
    match page {
        SettingsPage::General => id == "updater",
        SettingsPage::Extensions => contribs.contains(&"Setting"),
        SettingsPage::Servers => contribs.contains(&"ServerSource") && source_active(host, id),
        SettingsPage::Plugin(key) => {
            contribs.contains(&"SettingsPage")
                && (key == id || key.split('.').next() == Some(id))
        }
        _ => false,
    }
}

fn is_retryable_watchdog_plugin(
    host: &dyn PluginDormancyHost,
    index: usize,
    page: SettingsPage<'_>,
) -> bool {
    let slot = host.plugin_slot(index, ReadMode::Untracked);
    slot.tier == Tier::Bundled
        && !host.query(HostQuery::IsDisabled(slot.id))
        && slot.life == PluginLife::ErroredWatchdog
        && errored_matches_page(host, slot.id, page)
        && host.scalar(HostU64::WatchdogRetries(slot.id)) < u64::from(MAX_WATCHDOG_RETRIES)
}

/// Fast untracked check for whether the currently visible Settings page needs a dormant,
/// queued, or watchdog-retryable built-in plugin woken before it can draw.
pub(in super::super) fn has_shown_dormant_settings(host: &dyn PluginDormancyHost) -> bool {
    if !host.query(HostQuery::SettingsOpen) || host.query(HostQuery::EngineFailed) {
        return false;
    }
    let Some(page) = host.active_settings_page() else { return false };
    if host.asleep(ReadMode::Untracked).keys().any(|id| {
        !debug_held(id)
            && host.with_contribs(ContribsTarget::ById(id), ReadMode::Untracked, &mut |c| {
                plugin_matches_settings_page(host, id, c, page)
            })
    }) {
        return true;
    }
    let count = host.scalar(HostU64::PluginCount(ReadMode::Untracked)) as usize;
    if (0..count).any(|i| is_retryable_watchdog_plugin(host, i, page)) {
        return true;
    }
    if host.query(HostQuery::StorageReady)
        && host.scalar(HostU64::DeferredLen(ReadMode::Untracked)) > 0
    {
        let kinds = later_kinds_for_page(page);
        if host.any_deferred(ReadMode::Untracked, &mut |f| {
            let contrib_kinds = host.source_contributions(f.id);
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
pub fn wake_settings(host: &mut dyn PluginDormancyHost) -> bool {
    host.run(DormancyAction::DozeOwed);
    let Some(active_page) = host.active_settings_page().map(SettingsPage::into_owned) else {
        return false;
    };
    wake_settings_for_page(host, active_page.as_ref())
}

fn wake_settings_for_page(host: &mut dyn PluginDormancyHost, page: SettingsPage<'_>) -> bool {
    let adopted = host.run_bool(BoolAction::AdoptLaterKinds(later_kinds_for_page(page)));
    let woke = wake_owners_with_id(host, &|ro, id, c| plugin_matches_settings_page(ro, id, c, page));
    let retried = retry_timed_out_settings(host, page);
    adopted || woke || retried
}

/// Retries bundled settings plugins relevant to `page` that hit a transient startup watchdog
/// timeout (at most once per launch), so a CPU burst during boot never permanently drops a
/// built-in Settings section.
fn retry_timed_out_settings(host: &mut dyn PluginDormancyHost, page: SettingsPage<'_>) -> bool {
    let count = host.scalar(HostU64::PluginCount(ReadMode::Untracked)) as usize;
    let ids: Vec<(usize, String)> = (0..count)
        .filter(|&i| is_retryable_watchdog_plugin(host, i, page))
        .map(|i| (i, host.plugin_slot(i, ReadMode::Untracked).id.to_owned()))
        .collect();
    let mut any = false;
    for (i, id) in ids {
        let n = host.watchdog_retries_mut().entry(id.clone()).or_insert(0);
        *n += 1;
        #[cfg(not(target_arch = "wasm32"))]
        {
            use std::io::Write as _;
            writeln!(
                std::io::stderr(),
                "plugins: retrying {id} on Settings open after startup watchdog (attempt {n}/{MAX_WATCHDOG_RETRIES})"
            )
            .ok();
        }
        host.run(DormancyAction::Drive { index: i, event: LifeEvent::Load });
        any = true;
    }
    any
}
