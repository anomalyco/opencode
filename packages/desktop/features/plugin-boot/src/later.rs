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
#[cfg(all(target_arch = "wasm32", rune_wasm_split))] pub use split::{has_split_request, install_split_hooks, is_split_settled, mark_split_failed, register_split_wake, take_split_request};
#[cfg(all(target_arch = "wasm32", rune_wasm_split, feature = "perf-monitor"))] pub use split::split_pending_estimated_bytes;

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
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { if let Some(h) = split::hooks() { (h.adopt_later_kinds)(host, kinds) } else { split::queue_later(host, || split::Pending::Kinds(kinds.iter().map(|s| (*s).to_owned()).collect())) } }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { adopt_later_kinds_impl(host, kinds) }
}
fn adopt_later_kinds_impl(host: &mut dyn PluginBootHost, kinds: &[&str]) -> bool {
    adopt_later_where(host, |ro, f| {
        f.tier != Tier::Bundled
            || ro.query(HostQuery::BuiltinHasAnyContribution { id: &f.manifest.id, kinds })
    })
}

/// Adopts, now, any queued plugins still in `later` that connect to watched host signal `signal`
/// (or non-bundled plugins, whose signals aren't pre-scanned), so opening a host surface before
/// `start_one_later` reaches them delivers the event in that same turn.
pub fn adopt_later_signal(host: &mut dyn PluginBootHost, signal: &str) -> bool {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { if let Some(h) = split::hooks() { (h.adopt_later_signal)(host, signal) } else { split::queue_later(host, || split::Pending::Signal(signal.to_owned())) } }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { adopt_later_signal_impl(host, signal) }
}
fn adopt_later_signal_impl(host: &mut dyn PluginBootHost, signal: &str) -> bool {
    adopt_later_where(host, |ro, f| {
        f.tier != Tier::Bundled
            || ro.query(HostQuery::BuiltinHasSignal { id: &f.manifest.id, signal })
    })
}

/// Ensures plugin `id` is running now when it is an eligible dormant or deferred plugin (never
/// overriding user disable, trust refusal, or `--no-plugins`). Returns `true` if `id` is running.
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
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if !split::is_loaded() { if is_deferred_untracked(host, id) { split::enqueue(split::Pending::EnsureRunning(id.to_owned())); } return false; }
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

/// Adopts queued plugin `id` from `later` immediately when its enabled/trust records are known.
pub fn adopt_later_id(host: &mut dyn PluginBootHost, id: &str) -> bool {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { if let Some(h) = split::hooks() { (h.adopt_later_id)(host, id) } else { split::queue_later(host, || split::Pending::Id(id.to_owned())) } }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { adopt_later_id_impl(host, id) }
}
fn adopt_later_id_impl(host: &mut dyn PluginBootHost, id: &str) -> bool {
    adopt_later_where(host, |_, f| f.manifest.id == id)
}

/// Adopts only queued plugins declaring a mobile (`PanelSpec.mobile`) view (or non-bundled
/// plugins) when the user explicitly opens the More drawer, skipping non-mobile panels (`btw`,
/// `debug`, `sources`).
pub fn adopt_later_mobile_panels(host: &mut dyn PluginBootHost) -> bool {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { if let Some(h) = split::hooks() { (h.adopt_later_mobile_panels)(host) } else { split::queue_later(host, || split::Pending::MobilePanels) } }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { adopt_later_mobile_panels_impl(host) }
}
fn adopt_later_mobile_panels_impl(host: &mut dyn PluginBootHost) -> bool {
    adopt_later_where(host, |_, f| {
        f.tier != Tier::Bundled || MOBILE_PANEL_BUILTINS.contains(&f.manifest.id.as_str())
    })
}

/// Wakes only the top-bar narrow tab owner (`review`) and any active narrow panel owner when
/// crossing into narrow mode on a `Route::Session` (never waking More-drawer or non-mobile panels).
pub fn wake_narrow_tab_panels(host: &mut dyn PluginBootHost) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { split::wake_narrow_tab_panels(host) }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { wake_narrow_tab_panels_impl(host) }
}
fn wake_narrow_tab_panels_impl(host: &mut dyn PluginBootHost) {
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
        !host.query(HostQuery::IsDisabled { id: &f.manifest.id, mode: ReadMode::Untracked })
            && f.error.is_none()
            && (f.tier != Tier::Bundled || MOBILE_MORE_BUILTINS.contains(&f.manifest.id.as_str()))
    })
}

/// Adopts queued plugins still in `later` that the routed `session`'s currently visible panes,
/// launchers, or narrow top bar / destination view draw right now.
pub fn adopt_later_for_session(host: &mut dyn PluginBootHost, session: &str) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { if let Some(h) = split::hooks() { (h.adopt_later_for_session)(host, session); } else { split::doze_queue_later(host, || split::Pending::ForSession(session.to_owned())); } }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { adopt_later_for_session_impl(host, session) }
}
fn adopt_later_for_session_impl(host: &mut dyn PluginBootHost, session: &str) {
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
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { if let Some(h) = split::hooks() { (h.adopt_later_for_command)(host, id); } else { split::doze_queue_later(host, || split::Pending::ForCommand(id.to_owned())); } }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { adopt_later_for_command_impl(host, id) }
}
fn adopt_later_for_command_impl(host: &mut dyn PluginBootHost, id: &str) {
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
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { if let Some(h) = split::hooks() { (h.adopt_later_for_key)(host, ev, tx); } else { split::doze_queue_later(host, || split::Pending::ForKey(Box::new(ev.clone()))); } }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { adopt_later_for_key_impl(host, ev, tx) }
}
fn adopt_later_for_key_impl(host: &mut dyn PluginBootHost, ev: &KeyEvent, tx: &Tx) {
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
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { if let Some(h) = split::hooks() { (h.adopt_later_for_panel_key)(host, ev, tx); } else { doze_owed(host); if !host.boot(ReadMode::Untracked).later().is_empty() && host.query(HostQuery::AnyPaneOpen) { split::enqueue(split::Pending::ForPanelKey(Box::new(ev.clone()))); } } }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { adopt_later_for_panel_key_impl(host, ev, tx) }
}
fn adopt_later_for_panel_key_impl(host: &mut dyn PluginBootHost, ev: &KeyEvent, tx: &Tx) {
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
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { if let Some(h) = split::hooks() { (h.adopt_later_for_menu)(host, key); } else { split::doze_queue_later(host, || split::Pending::ForMenu(key.to_owned())); } }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { adopt_later_for_menu_impl(host, key) }
}
fn adopt_later_for_menu_impl(host: &mut dyn PluginBootHost, key: &str) {
    doze_owed(host);
    if !host.query(HostQuery::HasListedMenuItem(key))
        && let Some((owner, _)) = key.split_once('.')
    {
        adopt_later_id(host, owner);
    }
}

/// Adopts deferred `McpTool` plugins (after `doze_owed`) when `tool_name` is not yet listed.
pub fn adopt_later_for_mcp(host: &mut dyn PluginBootHost, tool_name: &str) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { if let Some(h) = split::hooks() { (h.adopt_later_for_mcp)(host, tool_name); } else { split::doze_queue_later(host, || split::Pending::ForMcp(tool_name.to_owned())); } }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { adopt_later_for_mcp_impl(host, tool_name) }
}
fn adopt_later_for_mcp_impl(host: &mut dyn PluginBootHost, tool_name: &str) {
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
pub fn adopt_asked_later(host: &mut dyn PluginBootHost, asked: Vec<(String, Wait)>, tx: &mut Tx) -> bool {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))] { split::adopt_asked_later(host, asked, tx) }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))] { adopt_asked_later_impl(host, asked, tx) }
}
fn adopt_asked_later_impl(host: &mut dyn PluginBootHost, mut asked: Vec<(String, Wait)>, tx: &mut Tx) -> bool {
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

/// Safe hook vtable and ordered FIFO replay bridge for `#[rune::split("plugin_boot")]`.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) mod split {
    use std::{cell::{Cell, RefCell}, sync::OnceLock, time::Duration};
    #[cfg(feature = "perf-monitor")] use std::mem::size_of;
    use opencode_plugin_runtime::{dormant::Wait, sources::Found};
    use rune::{KeyEvent, Tx};
    use crate::{core, deferred, host::{BootAction, PluginBootHost, ReadMode, TextQuery}};
    type HostFn = fn(&mut dyn PluginBootHost); type HostBoolFn = fn(&mut dyn PluginBootHost) -> bool;
    type StrFn = fn(&mut dyn PluginBootHost, &str); type StrBoolFn = fn(&mut dyn PluginBootHost, &str) -> bool;
    type KeyFn = fn(&mut dyn PluginBootHost, &KeyEvent, &Tx); type AskedFn = fn(&mut dyn PluginBootHost, Vec<(String, Wait)>, &mut Tx) -> bool;
    #[derive(Clone, Copy)]
    pub(crate) struct PluginBootHooks {
        pub(crate) boot_builtin: StrFn, pub(crate) first_frame: HostBoolFn, pub(crate) start_later: HostFn, pub(crate) folders_read: HostFn,
        pub(crate) finish_start_later: fn(&mut dyn PluginBootHost, &mut Tx), pub(crate) start_one_later: fn(&mut dyn PluginBootHost, &mut Tx, u64),
        pub(crate) finish_read_folders: fn(&mut dyn PluginBootHost, Vec<Found>, &mut Tx), pub(crate) adopt_later_kinds: fn(&mut dyn PluginBootHost, &[&str]) -> bool,
        pub(crate) adopt_later_signal: StrBoolFn, pub(crate) adopt_later_id: StrBoolFn, pub(crate) adopt_later_mobile_panels: HostBoolFn, pub(crate) wake_narrow_tab_panels: HostFn,
        pub(crate) adopt_later_for_session: StrFn, pub(crate) adopt_later_for_command: StrFn, pub(crate) adopt_later_for_key: KeyFn, pub(crate) adopt_later_for_panel_key: KeyFn,
        pub(crate) adopt_later_for_menu: StrFn, pub(crate) adopt_later_for_mcp: StrFn, pub(crate) adopt_asked_later: AskedFn,
    }
    pub(crate) enum Pending {
        BootBuiltin(String), FirstFrame, StartLater, FinishStartLater, FoldersRead, StartOneLater(u64), FinishReadFolders(Vec<Found>),
        Kinds(Vec<String>), Signal(String), Id(String), MobilePanels, EnsureRunning(String), WakeNarrow, ForSession(String),
        ForCommand(String), ForKey(Box<KeyEvent>), ForPanelKey(Box<KeyEvent>), ForMenu(String), ForMcp(String), Asked(Vec<(String, Wait)>),
    }
    #[cfg(feature = "perf-monitor")]
    pub fn split_pending_estimated_bytes() -> usize {
        let cap = |s: &Option<String>| s.as_ref().map_or(0, String::capacity);
        let item_bytes = |item: &Pending| match item {
            Pending::BootBuiltin(s) | Pending::Signal(s) | Pending::Id(s) | Pending::EnsureRunning(s) | Pending::ForSession(s) | Pending::ForCommand(s) | Pending::ForMenu(s) | Pending::ForMcp(s) => s.capacity(),
            Pending::Kinds(v) => v.capacity().saturating_mul(size_of::<String>()).saturating_add(v.iter().map(String::capacity).fold(0usize, usize::saturating_add)),
            Pending::Asked(v) => v.capacity().saturating_mul(size_of::<(String, Wait)>()).saturating_add(v.iter().map(|(s, _)| s.capacity()).fold(0usize, usize::saturating_add)),
            Pending::FinishReadFolders(v) => v.capacity().saturating_mul(size_of::<Found>()).saturating_add(v.iter().map(|f| f.manifest.id.capacity().saturating_add(cap(&f.error)).saturating_add(cap(&f.hash)).saturating_add(cap(&f.provenance)).saturating_add(cap(&f.server))).fold(0usize, usize::saturating_add)),
            Pending::ForKey(_) | Pending::ForPanelKey(_) => size_of::<KeyEvent>(),
            Pending::FirstFrame | Pending::StartLater | Pending::FinishStartLater | Pending::FoldersRead | Pending::StartOneLater(_) | Pending::MobilePanels | Pending::WakeNarrow => 0,
        };
        PENDING.with(|c| c.try_borrow().map_or(0, |q| q.capacity().saturating_mul(size_of::<Pending>()).saturating_add(q.iter().map(item_bytes).fold(0usize, usize::saturating_add))))
    }
    #[derive(Clone, Copy, Default, PartialEq, Eq)] enum Handshake { #[default] Idle, Requested, Claimed, Ready, Failed }
    #[derive(Clone, Copy)] enum Event { Request, Claim, Install, Fail } #[derive(Clone, Copy, PartialEq, Eq)] enum Effect { None, Wake, Claimed }
    static HOOKS: OnceLock<PluginBootHooks> = OnceLock::new(); static HOST_WAKE: OnceLock<fn()> = OnceLock::new();
    thread_local! {
        static HANDSHAKE: Cell<Handshake> = const { Cell::new(Handshake::Idle) };
        static PENDING: RefCell<Vec<Pending>> = const { RefCell::new(Vec::new()) };
    }
    fn apply(event: Event) -> Effect { HANDSHAKE.with(|c| {
            let (next, eff) = match (c.get(), event) {
                (Handshake::Idle, Event::Request) => (Handshake::Requested, Effect::Wake), (Handshake::Requested, Event::Claim) => (Handshake::Claimed, Effect::Claimed),
                (_, Event::Install) => (Handshake::Ready, Effect::None), (Handshake::Ready, Event::Fail) => (Handshake::Ready, Effect::None),
                (_, Event::Fail) => (Handshake::Failed, Effect::None), (state, _) => (state, Effect::None),
            };
            c.set(next); eff
    }) }
    fn later_len(host: &dyn PluginBootHost) -> usize { host.boot(ReadMode::Untracked).later().len() }
    #[inline] pub(crate) fn hooks() -> Option<&'static PluginBootHooks> { HOOKS.get() } #[inline] pub(crate) fn is_loaded() -> bool { HOOKS.get().is_some() }
    #[inline] pub fn is_split_settled() -> bool { HOOKS.get().is_some() || matches!(HANDSHAKE.with(Cell::get), Handshake::Ready | Handshake::Failed) }
    pub fn register_split_wake(wake: fn()) { let _stored = HOST_WAKE.set(wake); }
    #[inline] pub fn has_split_request() -> bool { HANDSHAKE.with(Cell::get) == Handshake::Requested } #[inline] pub fn take_split_request() -> bool { apply(Event::Claim) == Effect::Claimed }
    pub fn mark_split_failed() { if HOOKS.get().is_none() { let _eff = apply(Event::Fail); drop(PENDING.with(RefCell::take)); } }
    pub(crate) fn enqueue(item: Pending) {
        if is_split_settled() { return; }
        PENDING.with(|c| c.borrow_mut().push(item)); if apply(Event::Request) == Effect::Wake && let Some(w) = HOST_WAKE.get() { w(); }
    }
    pub(super) fn queue_later(host: &dyn PluginBootHost, make: impl FnOnce() -> Pending) -> bool { if !host.boot(ReadMode::Untracked).later().is_empty() { enqueue(make()); } false }
    pub(super) fn doze_queue_later(host: &mut dyn PluginBootHost, make: impl FnOnce() -> Pending) { core::doze_owed(host); if !host.boot(ReadMode::Untracked).later().is_empty() { enqueue(make()); } }
    pub(super) fn wake_narrow_tab_panels(host: &mut dyn PluginBootHost) {
        if let Some(h) = HOOKS.get() { (h.wake_narrow_tab_panels)(host); return; }
        core::doze_owed(host); if !host.boot(ReadMode::Untracked).later().is_empty() { enqueue(Pending::WakeNarrow); return; }
        host.run(BootAction::WakeMobileTabOwners);
        let active_owner = host.text(TextQuery::ActiveNarrowPanelOwner).map(str::to_owned); if let Some(owner) = active_owner { let _running = super::ensure_plugin_running(host, &owner); }
    }
    pub(super) fn adopt_asked_later(host: &mut dyn PluginBootHost, mut asked: Vec<(String, Wait)>, tx: &mut Tx) -> bool {
        if let Some(h) = HOOKS.get() { return (h.adopt_asked_later)(host, asked, tx); }
        let ro: &dyn PluginBootHost = &*host;
        if ro.boot(ReadMode::Untracked).later().is_empty() { return false; }
        asked.retain(|(id, to)| *to >= Wait::Next && super::is_deferred_untracked(ro, id)); if !asked.is_empty() { enqueue(Pending::Asked(asked)); } false
    }
    fn build_hooks() -> PluginBootHooks { PluginBootHooks {
            boot_builtin: core::boot_builtin_impl, first_frame: core::first_frame_impl, start_later: core::start_later_impl, folders_read: core::folders_read_impl,
            finish_start_later: core::finish_start_later_impl, start_one_later: deferred::start_one_later_impl, finish_read_folders: deferred::finish_read_folders_impl,
            adopt_later_kinds: super::adopt_later_kinds_impl, adopt_later_signal: super::adopt_later_signal_impl, adopt_later_id: super::adopt_later_id_impl,
            adopt_later_mobile_panels: super::adopt_later_mobile_panels_impl, wake_narrow_tab_panels: super::wake_narrow_tab_panels_impl,
            adopt_later_for_session: super::adopt_later_for_session_impl, adopt_later_for_command: super::adopt_later_for_command_impl,
            adopt_later_for_key: super::adopt_later_for_key_impl, adopt_later_for_panel_key: super::adopt_later_for_panel_key_impl,
            adopt_later_for_menu: super::adopt_later_for_menu_impl, adopt_later_for_mcp: super::adopt_later_for_mcp_impl, adopt_asked_later: super::adopt_asked_later_impl,
    } }
    /// Installs `PluginBootHooks` (idempotent) and drains `PENDING` before FIFO replay.
    pub fn install_split_hooks(host: &mut dyn PluginBootHost, tx: &mut Tx) -> bool {
        let (h, _eff, mut commit) = (*HOOKS.get_or_init(build_hooks), apply(Event::Install), false);
        for item in PENDING.with(RefCell::take) {
            let b = later_len(host); commit |= match item {
                Pending::BootBuiltin(id) => { (h.boot_builtin)(host, &id); true } Pending::FirstFrame => (h.first_frame)(host),
                Pending::StartLater => { (h.start_later)(host); false } Pending::FinishStartLater => { (h.finish_start_later)(host, tx); true }
                Pending::FoldersRead => { (h.folders_read)(host); false } Pending::StartOneLater(t) => { (h.start_one_later)(host, tx, t); false }
                Pending::FinishReadFolders(f) => { (h.finish_read_folders)(host, f, tx); false } Pending::MobilePanels => (h.adopt_later_mobile_panels)(host),
                Pending::Kinds(k) => { let r: Vec<&str> = k.iter().map(String::as_str).collect(); (h.adopt_later_kinds)(host, &r) }
                Pending::Signal(s) => (h.adopt_later_signal)(host, &s), Pending::Id(id) => (h.adopt_later_id)(host, &id),
                Pending::EnsureRunning(id) => super::ensure_plugin_running(host, &id) || later_len(host) != b, Pending::WakeNarrow => { (h.wake_narrow_tab_panels)(host); true }
                Pending::ForSession(s) => { (h.adopt_later_for_session)(host, &s); later_len(host) != b } Pending::ForCommand(id) => { (h.adopt_later_for_command)(host, &id); later_len(host) != b }
                Pending::ForKey(ev) => { (h.adopt_later_for_key)(host, &ev, tx); later_len(host) != b } Pending::ForPanelKey(ev) => { (h.adopt_later_for_panel_key)(host, &ev, tx); later_len(host) != b }
                Pending::ForMenu(k) => { (h.adopt_later_for_menu)(host, &k); later_len(host) != b } Pending::ForMcp(t) => { (h.adopt_later_for_mcp)(host, &t); later_len(host) != b }
                Pending::Asked(a) => { let ok = (h.adopt_asked_later)(host, a, tx); if ok { tx.wake_after(Duration::ZERO); host.run(BootAction::WakeWindow); } ok }
            };
        }
        commit }
}
