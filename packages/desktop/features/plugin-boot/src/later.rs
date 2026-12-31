//! On-demand adoption of deferred plugins still queued in `boot.later()` (commands, panel
//! shortcuts, host signals, visible session tabs/launchers, narrow mobile views, and
//! view-requested `Wait::Next` wakes).

#![forbid(unsafe_code)]

use opencode_plugin_runtime::dormant::Wait;
use opencode_plugin_runtime::sources::{Found, Tier};
use rune::{KeyEvent, KeyPlatform, Tx};

use super::core::{adopt, doze_owed, ensure_records_known};
use super::host::{
    BoolAction, BootAction, HostQuery, PluginBootHost, PluginLifeKind, ReadMode, StringListQuery,
    TextQuery,
};
#[cfg(target_arch = "wasm32")]
use super::page_later;

/// Built-in plugins declaring a top-bar (`kind: "tab"`) mobile view.
const MOBILE_TAB_BUILTINS: &[&str] = &["review"];
/// Built-in plugins declaring a More-drawer (`kind: "menu" | "drawer"`) mobile view.
const MOBILE_MORE_BUILTINS: &[&str] = &["file", "terminal", "media", "context", "details"];
/// All built-in plugins declaring any `PanelSpec.mobile` view (`tab`, `menu`, or `drawer`).
const MOBILE_PANEL_BUILTINS: &[&str] = &["review", "file", "terminal", "media", "context", "details"];

fn is_deferred_untracked(host: &dyn PluginBootHost, id: &str) -> bool {
    host.boot(ReadMode::Untracked).later().iter().any(|f| f.manifest.id == id)
}

#[inline]
fn adopt_later_where(
    host: &mut dyn PluginBootHost,
    pred: impl Fn(&dyn PluginBootHost, &Found) -> bool,
) -> bool {
    adopt_later_where_dyn(host, &pred)
}

#[inline(never)]
fn adopt_later_where_dyn(
    host: &mut dyn PluginBootHost,
    pred: &dyn Fn(&dyn PluginBootHost, &Found) -> bool,
) -> bool {
    let has_match = {
        let ro: &dyn PluginBootHost = &*host;
        ro.boot(ReadMode::Tracked).later().iter().any(|f| pred(ro, f))
    };
    if !has_match || !ensure_records_known(host) {
        return false;
    }
    let queued = host.boot_mut().take_later();
    let (now, keep): (Vec<_>, Vec<_>) = {
        let ro: &dyn PluginBootHost = &*host;
        queued.into_iter().partition(|f| pred(ro, f))
    };
    host.boot_mut().set_later(keep);
    if now.is_empty() {
        return false;
    }
    #[cfg(target_arch = "wasm32")]
    let any_bundled = now.iter().any(|f| f.tier == Tier::Bundled);
    adopt(host, now);
    #[cfg(target_arch = "wasm32")]
    {
        if any_bundled {
            host.run(BootAction::SaveDormant);
        }
        if host.boot(ReadMode::Untracked).later().is_empty() {
            let _ = host.step_page_later(page_later::PageLaterEvent::Drained);
        }
    }
    true
}

/// Adopts, now, any queued plugins still in `later` whose static contribution kinds intersect
/// `kinds` (or non-bundled plugins, whose contributions aren't pre-scanned), so opening a surface
/// like the command palette, slash menu, Settings, or panel launchers on a first launch before
/// `start_one_later` reaches them lists their entries at once.
pub fn adopt_later_kinds(host: &mut dyn PluginBootHost, kinds: &[&str]) -> bool {
    adopt_later_where(host, |ro, f| {
        f.tier != Tier::Bundled
            || ro.query(HostQuery::BuiltinHasAnyContribution { id: &f.manifest.id, kinds })
    })
}

/// Adopts, now, any queued plugins still in `later` that connect to watched host signal `signal`
/// (or non-bundled plugins, whose signals aren't pre-scanned), so opening a host surface before
/// `start_one_later` reaches them delivers the event in that same turn.
pub fn adopt_later_signal(host: &mut dyn PluginBootHost, signal: &str) -> bool {
    adopt_later_where(host, |ro, f| {
        f.tier != Tier::Bundled
            || ro.query(HostQuery::BuiltinHasSignal { id: &f.manifest.id, signal })
    })
}

/// Ensures plugin `id` is running now when it is an eligible dormant or deferred plugin (never
/// overriding user disable, refusal, or `--no-plugins`). Returns `true` if `id` is running.
pub fn ensure_plugin_running(host: &mut dyn PluginBootHost, id: &str) -> bool {
    if host.plugin_entry(id, ReadMode::Tracked).is_some_and(|e| e.running) {
        return true;
    }
    if !host.boot(ReadMode::Tracked).is_started() {
        return false;
    }
    doze_owed(host);
    if let Some(entry) = host.plugin_entry(id, ReadMode::Tracked) {
        #[cfg(target_arch = "wasm32")]
        host.run(BootAction::ClearSleepAfterRecord(id));
        if entry.running {
            return true;
        }
        if entry.kind == PluginLifeKind::Loading {
            host.run(BootAction::MarkEngineExplicit);
            return false;
        }
        if entry.kind == PluginLifeKind::Dormant {
            return host.run_bool(BoolAction::WakeUse(id));
        }
        if entry.kind == PluginLifeKind::ErroredNoScript {
            host.run(BootAction::MarkEngineExplicit);
            host.run(BootAction::DriveLoad(entry.index));
            return host.plugin_entry(id, ReadMode::Tracked).is_some_and(|e| e.running);
        }
        return false;
    }
    if !adopt_later_id(host, id) {
        return false;
    }
    let Some(entry) = host.plugin_entry(id, ReadMode::Tracked) else {
        return false;
    };
    if entry.kind == PluginLifeKind::Loading {
        host.run(BootAction::MarkEngineExplicit);
    }
    entry.running
}

/// Adopts queued plugin `id` from `later` immediately when its enabled records are known.
pub fn adopt_later_id(host: &mut dyn PluginBootHost, id: &str) -> bool {
    adopt_later_where(host, |_, f| f.manifest.id == id)
}

/// Adopts only queued plugins declaring a mobile (`PanelSpec.mobile`) view (or non-bundled
/// plugins) when the user explicitly opens the More drawer, skipping non-mobile panels (`btw`,
/// `debug`, `sources`).
pub fn adopt_later_mobile_panels(host: &mut dyn PluginBootHost) -> bool {
    adopt_later_where(host, |_, f| {
        f.tier != Tier::Bundled || MOBILE_PANEL_BUILTINS.contains(&f.manifest.id.as_str())
    })
}

/// Wakes only the top-bar narrow tab owner (`review`) and any active narrow panel owner when
/// crossing into narrow mode on a `Route::Session` (never waking More-drawer or non-mobile panels).
pub fn wake_narrow_tab_panels(host: &mut dyn PluginBootHost) {
    doze_owed(host);
    let _ = adopt_later_where(host, |_, f| {
        f.tier != Tier::Bundled || MOBILE_TAB_BUILTINS.contains(&f.manifest.id.as_str())
    });
    host.run(BootAction::WakeMobileTabOwners);
    let active_owner = host.text(TextQuery::ActiveNarrowPanelOwner).map(str::to_owned);
    if let Some(owner) = active_owner {
        let _ = ensure_plugin_running(host, &owner);
    }
}

/// Whether any listed (running or dormant) or non-disabled deferred plugin offers a More-drawer
/// (`menu` / `drawer`) narrow view, keeping the top bar's `More` tab visible without eager wakes.
pub fn has_more_mobile_views(host: &dyn PluginBootHost) -> bool {
    if host.query(HostQuery::HasListedMobileMore) {
        return true;
    }
    host.boot(ReadMode::Untracked).later().iter().any(|f| {
        (f.tier == Tier::Bundled || !host.query(HostQuery::IsDisabled { id: &f.manifest.id, mode: ReadMode::Untracked }))
            && f.error.is_none()
            && (f.tier != Tier::Bundled || MOBILE_MORE_BUILTINS.contains(&f.manifest.id.as_str()))
    })
}

/// Adopts queued plugins still in `later` that the routed `session`'s currently visible panes,
/// launchers, or narrow top bar / destination view draw right now.
pub fn adopt_later_for_session(host: &mut dyn PluginBootHost, session: &str) {
    doze_owed(host);
    if host.boot(ReadMode::Untracked).later().is_empty() {
        return;
    }
    if host.query(HostQuery::Narrow) {
        let _ = adopt_later_where(host, |_, f| {
            f.tier != Tier::Bundled || MOBILE_TAB_BUILTINS.contains(&f.manifest.id.as_str())
        });
    } else if host.query(HostQuery::ShowsLaunchers(session)) {
        adopt_later_kinds(host, &["Panel", "MenuItem", "Slot"]);
    }
    if host.boot(ReadMode::Untracked).later().is_empty() {
        return;
    }
    for id in host.string_list(StringListQuery::VisibleTabPlugins(session)) {
        adopt_later_id(host, &id);
    }
}

fn has_listed_command(host: &dyn PluginBootHost, id: &str) -> bool {
    host.query(HostQuery::HasListedCommand(id))
}

/// Adopts only the deferred plugin owning command `id` (after `doze_owed`), falling back to
/// `Command` plugins only when `id` has no known owner in the window's plugin list.
pub fn adopt_later_for_command(host: &mut dyn PluginBootHost, id: &str) {
    doze_owed(host);
    if has_listed_command(host, id) || host.boot(ReadMode::Untracked).later().is_empty() {
        return;
    }
    let owner = id.split_once('.').map(|(o, _)| o);
    let targeted = owner.is_some_and(|o| adopt_later_id(host, o));
    if targeted && has_listed_command(host, id) {
        return;
    }
    let owner_known = owner.is_some_and(|o| host.plugin_entry(o, ReadMode::Untracked).is_some());
    if !owner_known {
        adopt_later_kinds(host, &["Command"]);
    }
}

/// Whether `ev` is a standard text-editing chord (`Cmd/Ctrl+A/C/V/X/Z`, `Cmd/Ctrl+Shift+Z`, and
/// `Ctrl+Y`, `Ctrl+Insert`, or `Shift+Insert` off macOS) with no `Hyper` or XKB `Meta` modifier
/// held. `adopt_later_for_key` only calls this when `!plain`, so `Shift+Insert` stays on the
/// plain-key override-only path.
///
/// Checked explicitly against `edit_command_on` because Rune's helper returns `Some(c)` for any
/// single-character primary-modifier chord (including `Ctrl`+backtick, `Mod+R`, `Mod+F`, `Mod+L`,
/// and so on). No `Tier::Bundled` plugin binds any of these edit chords by default.
fn is_standard_edit_chord(ev: &KeyEvent, tx: &Tx) -> bool {
    let ext = tx.key_modifier_state();
    if ext.hyper() || ext.xkb_meta() {
        return false;
    }
    let platform = tx.key_platform();
    match ev.edit_command_on(platform) {
        Some('a' | 'c' | 'v' | 'x' | 'z') => true,
        Some('y') => platform != KeyPlatform::Mac,
        _ => false,
    }
}

/// Adopts deferred `Command` plugins needed for key event `ev` (after `doze_owed`).
///
/// Non-edit modified chords and function keys adopt all deferred `Command` plugins. Standard
/// text-editing chords while a text field holds focus (`tx.text_focused()`) first adopt strictly
/// the owning plugin for any matching Settings › Shortcuts override (falling back to all
/// `Command` plugins only when an override's owner is unknown), then adopt only non-bundled
/// deferred plugins (whose default keybinds are not pre-scanned), skipping eager adoption of
/// `Tier::Bundled` `Command` plugins. Plain keys only inspect matching overrides, skipping kernel
/// commands, already-listed commands, and already-loaded owners so typing never triggers fallback
/// `Command` adoption.
pub fn adopt_later_for_key(host: &mut dyn PluginBootHost, ev: &KeyEvent, tx: &Tx) {
    doze_owed(host);
    if host.boot(ReadMode::Untracked).later().is_empty() {
        return;
    }
    let plain = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt);
    if matches!(ev.key, rune::Key::Function(_)) {
        adopt_later_kinds(host, &["Command"]);
        return;
    }
    let edit_chord = !plain && tx.text_focused() && is_standard_edit_chord(ev, tx);
    if !plain && !edit_chord {
        adopt_later_kinds(host, &["Command"]);
        return;
    }
    let matching_ids = host.string_list(StringListQuery::MatchingCommandOverrides { ev, tx });
    for id in matching_ids {
        if host.query(HostQuery::HasKernelCommand(&id)) || has_listed_command(host, &id) {
            continue;
        }
        let owner = id.split_once('.').map(|(o, _)| o);
        let targeted = owner.is_some_and(|o| adopt_later_id(host, o));
        if targeted && has_listed_command(host, &id) {
            continue;
        }
        let owner_known =
            owner.is_some_and(|o| host.plugin_entry(o, ReadMode::Untracked).is_some());
        if !owner_known && !host.boot(ReadMode::Untracked).later().is_empty() {
            adopt_later_kinds(host, &["Command"]);
            return;
        }
    }
    if edit_chord && !host.boot(ReadMode::Untracked).later().is_empty() {
        let _ = adopt_later_where(host, |_, f| f.tier != Tier::Bundled);
    }
}

/// Prepares deferred panel-command plugins ahead of a focused panel (`commands::panel_key`).
///
/// Calls `doze_owed` on all platforms (keeping native desktop panel shortcuts 100% invariant with
/// zero unrelated wakes); on `wasm32`, when a pane is open and `boot.later()` is non-empty,
/// adopts strictly the matching deferred panel plugin for overrides or static default chords.
pub fn adopt_later_for_panel_key(host: &mut dyn PluginBootHost, ev: &KeyEvent, tx: &Tx) {
    doze_owed(host);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (ev, tx);
    }
    #[cfg(target_arch = "wasm32")]
    {
        if host.boot(ReadMode::Untracked).later().is_empty()
            || !host.query(HostQuery::AnyPaneOpen)
        {
            return;
        }
        let mut to_adopt: Vec<String> = Vec::new();
        {
            let ro: &dyn PluginBootHost = &*host;
            for id in ro.string_list(StringListQuery::MatchingCommandOverrides { ev, tx }) {
                if let Some((owner, _)) = id.split_once('.')
                    && is_deferred_untracked(ro, owner)
                    && ro.query(HostQuery::BuiltinHasAnyContribution {
                        id: owner,
                        kinds: &["Panel"],
                    })
                    && !to_adopt.iter().any(|p| p == owner)
                {
                    to_adopt.push(owner.to_owned());
                }
            }
            static DEFAULTS: std::sync::OnceLock<Vec<(&'static str, &'static str, rune::Keybind)>> =
                std::sync::OnceLock::new();
            let defaults = DEFAULTS.get_or_init(|| {
                [
                    ("terminal", "terminal.toggle", "ctrl+`"),
                    ("terminal", "terminal.new", "ctrl+alt+t"),
                    ("review", "review.open", "ctrl+mod+r"),
                    ("review", "review.open", "ctrl+alt+r"),
                    ("file", "file.browse", "ctrl+mod+p"),
                    ("file", "file.browse", "ctrl+alt+p"),
                ]
                .into_iter()
                .filter_map(|(owner, cmd, spec)| {
                    Some((owner, cmd, spec.parse::<rune::Keybind>().ok()?))
                })
                .collect()
            });
            for (owner, cmd, kb) in defaults {
                if ro.query(HostQuery::HasCommandOverride(cmd)) {
                    continue;
                }
                if kb.matches_tx(ev, tx)
                    && is_deferred_untracked(ro, owner)
                    && !to_adopt.iter().any(|p| p == owner)
                {
                    to_adopt.push((*owner).to_owned());
                }
            }
        }
        for owner in to_adopt {
            adopt_later_id(host, &owner);
        }
    }
}

/// Adopts the deferred plugin owning menu item `key` (after `doze_owed`) when not yet listed.
pub fn adopt_later_for_menu(host: &mut dyn PluginBootHost, key: &str) {
    doze_owed(host);
    if !host.query(HostQuery::HasListedMenuItem(key))
        && let Some((owner, _)) = key.split_once('.')
    {
        adopt_later_id(host, owner);
    }
}

/// Adopts deferred `McpTool` plugins (after `doze_owed`) when `tool_name` is not yet listed.
pub fn adopt_later_for_mcp(host: &mut dyn PluginBootHost, tool_name: &str) {
    doze_owed(host);
    if !host.query(HostQuery::HasListedMcpTool(tool_name)) {
        adopt_later_kinds(host, &["McpTool"]);
    }
}

/// Whether `dormant.asked` has at least one request actionable on this tick (deferred `boot.later()`
/// entries wait quietly until `storage::is_ready()` so pre-Stage-B ticks never spin).
pub fn has_ready_asked(host: &dyn PluginBootHost) -> bool {
    let asked = host.asked_untracked().borrow();
    if asked.is_empty() {
        return false;
    }
    if host.query(HostQuery::StorageReady) || host.boot(ReadMode::Untracked).later().is_empty() {
        return true;
    }
    asked.iter().any(|(id, _)| !is_deferred_untracked(host, id))
}

fn requeue_asked(host: &dyn PluginBootHost, items: Vec<(String, Wait)>) {
    let mut q = host.asked_untracked().borrow_mut();
    for (rid, to) in items {
        match q.iter_mut().find(|(x, _)| *x == rid) {
            Some((_, w)) => *w = (*w).max(to),
            None => q.push((rid, to)),
        }
    }
}

/// Adopts at most one `Wait::Next` view request in `asked` whose plugin is still queued in
/// `boot.later()` (e.g. a streaming `ui` code block, file viewer, or live non-null `/goal` event).
/// Defers cleanly while `tx.input_waiting()` is true, and preserves all deferred entries if
/// plugin records are not yet known (`!ensure_records_known`).
pub fn adopt_asked_later(
    host: &mut dyn PluginBootHost,
    mut asked: Vec<(String, Wait)>,
    tx: &mut Tx,
) -> bool {
    {
        let ro: &dyn PluginBootHost = &*host;
        if ro.boot(ReadMode::Untracked).later().is_empty() {
            return false;
        }
        asked.retain(|(id, to)| *to >= Wait::Next && is_deferred_untracked(ro, id));
    }
    if asked.is_empty() {
        return false;
    }
    if tx.input_waiting() {
        requeue_asked(host, asked);
        tx.wake_after(std::time::Duration::ZERO);
        return false;
    }
    doze_owed(host);
    for (id, to) in &asked {
        host.run(BootAction::BumpAsleepWait { id, wait: *to });
    }
    {
        let ro: &dyn PluginBootHost = &*host;
        asked.retain(|(id, _)| is_deferred_untracked(ro, id));
    }
    if asked.is_empty() {
        return false;
    }
    if !ensure_records_known(host) {
        requeue_asked(host, asked);
        return false;
    }
    let (id, to) = asked.swap_remove(0);
    let adopted = adopt_later_id(host, &id);
    if !adopted && is_deferred_untracked(host, &id) {
        asked.push((id, to));
    }
    if !asked.is_empty() {
        requeue_asked(host, asked);
        if adopted {
            tx.wake_after(std::time::Duration::ZERO);
            host.run(BootAction::WakeWindow);
        }
    }
    adopted
}

/// Before writing incremental dormant records on `wasm32`, merges any plugin records persisted
/// into `localStorage` by sibling browser tabs that aren't in this tab's local map.
#[cfg(target_arch = "wasm32")]
pub fn merge_fresh_dormant_records(host: &mut dyn PluginBootHost) {
    let Some(existing) = host.read_fresh_dormant_records() else {
        return;
    };
    let parsed = opencode_plugin_runtime::dormant::parse_records(&existing);
    if !parsed.is_empty() {
        host.run(BootAction::MergeDormantRecords(parsed));
    }
}
