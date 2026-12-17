//! On-demand adoption of deferred plugins still queued in `boot.later()` (commands, panel
//! shortcuts, host signals, visible session tabs/launchers, narrow mobile views, and
//! view-requested `Wait::Next` wakes).

use opencode_plugin_spec::PanelMobileKind;
use rune::{KeyEvent, Tx};

use crate::App;
use crate::plugin_host::{Life, Tier};

use super::super::{dormant, event_wakes, first_screen, sources};
#[cfg(target_arch = "wasm32")]
use super::page_later;
use super::{adopt, doze_owed, ensure_records_known};

/// Built-in plugins declaring a top-bar (`kind: "tab"`) mobile view.
const MOBILE_TAB_BUILTINS: &[&str] = &["review"];
/// Built-in plugins declaring a More-drawer (`kind: "menu" | "drawer"`) mobile view.
const MOBILE_MORE_BUILTINS: &[&str] = &["file", "terminal", "media", "context", "details"];
/// All built-in plugins declaring any `PanelSpec.mobile` view (`tab`, `menu`, or `drawer`).
const MOBILE_PANEL_BUILTINS: &[&str] = &["review", "file", "terminal", "media", "context", "details"];

/// Narrow view for destination `session` (checking both `Active` and unexpired `Pending` before
/// `*app.route` commits, so `wake_for_route` never reads the previous session's view).
fn narrow_view_for_session<'a>(app: &'a App, session: &str) -> &'a str {
    use crate::narrow::machine::{CONVERSATION, View};
    let active = app.checkout.active_untracked();
    let same = |srv: &str| {
        srv == active.as_str()
            || crate::servers::runtime::same_peer_key(&opencode_kit::servers::ServerKey::new(srv), active)
    };
    match &app.layout.narrow.view {
        View::Active { server, session: s, view } if same(server) && s.as_str() == session => view.as_str(),
        View::Pending { server, session: s, view, due_at }
            if same(server) && s.as_str() == session && *app.clock < *due_at =>
        {
            view.as_str()
        }
        _ => CONVERSATION,
    }
}

/// Plugin ids owning tabs currently visible on `session` (the destination narrow-view tab on
/// narrow windows, or visible side/split/bottom pane tabs on desktop) plus matching `FileViewer`
/// plugins for visible `file://` tabs.
pub(super) fn visible_session_tab_plugins(app: &App, session: &str) -> Vec<String> {
    let mut tab_plugins: Vec<String> = Vec::new();
    let mut file_instances: Vec<String> = Vec::new();
    let mut push_tab = |owner: &str, inst: &str| {
        if !tab_plugins.iter().any(|p| p == owner) {
            tab_plugins.push(owner.to_owned());
        }
        if owner == "file" {
            file_instances.push(inst.to_owned());
        }
    };
    if app.narrow() {
        let view = narrow_view_for_session(app, session);
        if let Some((owner, inst)) = crate::panels::tabs::split_panel_key(view) {
            push_tab(owner, inst);
        }
    } else {
        for (owner, inst) in first_screen::shown_panel_tabs(app, session) {
            push_tab(owner, inst);
        }
    }
    if !file_instances.is_empty() {
        let refs: Vec<&str> = file_instances.iter().map(String::as_str).collect();
        event_wakes::collect_file_viewers(app, &refs, &mut tab_plugins);
    }
    tab_plugins
}

fn adopt_later_where(app: &mut App, pred: impl Fn(&sources::Found) -> bool) -> bool {
    if !app.plugins.boot.later().iter().any(&pred) || !ensure_records_known(app) {
        return false;
    }
    let (now, keep): (Vec<_>, Vec<_>) = app.plugins.boot.take_later().into_iter().partition(pred);
    app.plugins.boot.set_later(keep);
    if now.is_empty() {
        return false;
    }
    #[cfg(target_arch = "wasm32")]
    let any_bundled = now.iter().any(|f| f.tier == Tier::Bundled);
    adopt(app, now);
    #[cfg(target_arch = "wasm32")]
    {
        if any_bundled {
            dormant::save(app);
        }
        if rune::Tracked::untracked(&app.plugins).boot.later().is_empty() {
            let _ = rune::Tracked::untracked(&app.plugins)
                .page_later
                .step(page_later::PageLaterEvent::Drained);
        }
    }
    true
}

/// Adopts, now, any queued plugins still in `later` whose static contribution kinds intersect
/// `kinds` (or non-bundled plugins, whose contributions aren't pre-scanned), so opening a surface
/// like the command palette, slash menu, Settings, or panel launchers on a first launch before
/// `start_one_later` reaches them lists their entries at once.
pub(in crate::plugin_host) fn adopt_later_kinds(app: &mut App, kinds: &[&str]) -> bool {
    adopt_later_where(app, |f| {
        let contrib_kinds = sources::contributions(&f.manifest.id);
        f.tier != Tier::Bundled || kinds.iter().any(|k| contrib_kinds.contains(k))
    })
}

/// Adopts, now, any queued plugins still in `later` that connect to watched host signal `signal`
/// (or non-bundled plugins, whose signals aren't pre-scanned), so opening a host surface before
/// `start_one_later` reaches them delivers the event in that same turn.
pub(in crate::plugin_host) fn adopt_later_signal(app: &mut App, signal: &str) -> bool {
    adopt_later_where(app, |f| {
        f.tier != Tier::Bundled || sources::signals(&f.manifest.id).contains(&signal)
    })
}

/// Ensures plugin `id` is running now when it is an eligible dormant or deferred plugin (never
/// overriding user disable, trust refusal, or `--no-plugins`). Returns `true` if `id` is running.
pub fn ensure_plugin_running(app: &mut App, id: &str) -> bool {
    if app.plugins.find(id).is_some_and(|i| app.plugins.list[i].running()) {
        return true;
    }
    if !app.plugins.boot.is_started() {
        return false;
    }
    doze_owed(app);
    if let Some(i) = app.plugins.find(id) {
        #[cfg(target_arch = "wasm32")]
        app.plugins.sleep_after_record.remove(id);
        if app.plugins.list[i].running() {
            return true;
        }
        if matches!(app.plugins.list[i].life, Life::Loading) {
            super::super::engine::mark_explicit(app);
            return false;
        }
        if matches!(app.plugins.list[i].life, Life::Dormant) {
            return dormant::wake(app, id, dormant::Why::Use);
        }
        if matches!(app.plugins.list[i].life, Life::Errored { script: None, .. }) {
            super::super::engine::mark_explicit(app);
            crate::plugin_host::drive(app, i, crate::plugin_host::LifeEvent::Load);
            return app.plugins.list[i].running();
        }
        return false;
    }
    if !adopt_later_id(app, id) {
        return false;
    }
    let Some(i) = app.plugins.find(id) else {
        return false;
    };
    if matches!(app.plugins.list[i].life, Life::Loading) {
        super::super::engine::mark_explicit(app);
    }
    app.plugins.list[i].running()
}

/// Adopts queued plugin `id` from `later` immediately when its enabled/trust records are known.
pub(in crate::plugin_host) fn adopt_later_id(app: &mut App, id: &str) -> bool {
    adopt_later_where(app, |f| f.manifest.id == id)
}

/// Adopts only queued plugins declaring a mobile (`PanelSpec.mobile`) view (or non-bundled
/// plugins) when the user explicitly opens the More drawer, skipping non-mobile panels (`btw`,
/// `debug`, `sources`).
pub(in crate::plugin_host) fn adopt_later_mobile_panels(app: &mut App) -> bool {
    adopt_later_where(app, |f| {
        f.tier != Tier::Bundled || MOBILE_PANEL_BUILTINS.contains(&f.manifest.id.as_str())
    })
}

/// Wakes only the top-bar narrow tab owner (`review`) and any active narrow panel owner when
/// crossing into narrow mode on a `Route::Session` (never waking More-drawer or non-mobile panels).
pub fn wake_narrow_tab_panels(app: &mut App) {
    doze_owed(app);
    let _ = adopt_later_where(app, |f| {
        f.tier != Tier::Bundled || MOBILE_TAB_BUILTINS.contains(&f.manifest.id.as_str())
    });
    let _ = dormant::wake_owners(app, |c| {
        c.panels.iter().any(|p| p.spec.mobile.as_ref().is_some_and(|m| m.kind == PanelMobileKind::Tab))
    });
    let active_owner = crate::panels::tabs::split_panel_key(app.narrow_view())
        .map(|(plugin, _)| plugin.to_owned());
    if let Some(owner) = active_owner {
        let _ = ensure_plugin_running(app, &owner);
    }
}

/// Whether any listed (running or dormant) or non-disabled deferred plugin offers a More-drawer
/// (`menu` / `drawer`) narrow view, keeping the top bar's `More` tab visible without eager wakes.
pub fn has_more_mobile_views(app: &App) -> bool {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let listed = plugins.listed().any(|(_, p)| {
        p.half.contribs.borrow().panels.iter().any(|c| {
            c.spec.mobile.as_ref().is_some_and(|m| m.kind != PanelMobileKind::Tab)
        })
    });
    if listed {
        return true;
    }
    plugins.boot.later().iter().any(|f| {
        !plugins.is_disabled(&f.manifest.id)
            && f.error.is_none()
            && (f.tier != Tier::Bundled || MOBILE_MORE_BUILTINS.contains(&f.manifest.id.as_str()))
    })
}

/// Adopts queued plugins still in `later` that the routed `session`'s currently visible panes,
/// launchers, or narrow top bar / destination view draw right now.
pub(in crate::plugin_host::runtime) fn adopt_later_for_session(app: &mut App, session: &str) {
    doze_owed(app);
    if rune::Tracked::untracked(&app.plugins).boot.later().is_empty() {
        return;
    }
    if app.narrow() {
        let _ = adopt_later_where(app, |f| {
            f.tier != Tier::Bundled || MOBILE_TAB_BUILTINS.contains(&f.manifest.id.as_str())
        });
    } else if dormant::shows_launchers(app, session) {
        adopt_later_kinds(app, &["Panel", "MenuItem", "Slot"]);
    }
    if rune::Tracked::untracked(&app.plugins).boot.later().is_empty() {
        return;
    }
    for id in visible_session_tab_plugins(app, session) {
        adopt_later_id(app, &id);
    }
}

fn has_listed_command(app: &App, id: &str) -> bool {
    rune::Tracked::untracked(&app.plugins)
        .listed()
        .any(|(_, p)| p.half.contribs.borrow().commands.iter().any(|c| c.key == id))
}

/// Adopts only the deferred plugin owning command `id` (after `doze_owed`), falling back to
/// `Command` plugins only when `id` has no known owner in `app.plugins.list`.
pub(in crate::plugin_host) fn adopt_later_for_command(app: &mut App, id: &str) {
    doze_owed(app);
    if has_listed_command(app, id)
        || rune::Tracked::untracked(&app.plugins).boot.later().is_empty()
    {
        return;
    }
    let owner = id.split_once('.').map(|(o, _)| o);
    let targeted = owner.is_some_and(|o| adopt_later_id(app, o));
    if targeted && has_listed_command(app, id) {
        return;
    }
    let owner_known = owner.is_some_and(|o| rune::Tracked::untracked(&app.plugins).find(o).is_some());
    if !owner_known {
        adopt_later_kinds(app, &["Command"]);
    }
}

/// Adopts deferred `Command` plugins needed for key event `ev` (after `doze_owed`).
///
/// Modified chords and function keys adopt deferred `Command` plugins; plain keys only inspect
/// matching Settings › Shortcuts overrides, skipping kernel commands, already-listed commands,
/// and already-loaded owners so typing never triggers fallback `Command` adoption.
pub(in crate::plugin_host) fn adopt_later_for_key(app: &mut App, ev: &KeyEvent, tx: &Tx) {
    doze_owed(app);
    if rune::Tracked::untracked(&app.plugins).boot.later().is_empty() {
        return;
    }
    let plain = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt);
    if !plain || matches!(ev.key, rune::Key::Function(_)) {
        adopt_later_kinds(app, &["Command"]);
        return;
    }
    let matching_ids: Vec<String> = crate::keymap::overrides::commands()
        .into_iter()
        .filter(|(_, k)| k.matches_tx(ev, tx))
        .map(|(id, _)| id)
        .collect();
    if matching_ids.is_empty() {
        return;
    }
    for id in matching_ids {
        if app.kernel.commands.get(&id).is_some() || has_listed_command(app, &id) {
            continue;
        }
        let owner = id.split_once('.').map(|(o, _)| o);
        let targeted = owner.is_some_and(|o| adopt_later_id(app, o));
        if targeted && has_listed_command(app, &id) {
            continue;
        }
        let owner_known =
            owner.is_some_and(|o| rune::Tracked::untracked(&app.plugins).find(o).is_some());
        if !owner_known && !rune::Tracked::untracked(&app.plugins).boot.later().is_empty() {
            adopt_later_kinds(app, &["Command"]);
            break;
        }
    }
}

/// Prepares deferred panel-command plugins ahead of a focused panel (`commands::panel_key`).
///
/// Calls `doze_owed` on all platforms (keeping native desktop panel shortcuts 100% invariant with
/// zero unrelated wakes); on `wasm32`, when a pane is open and `boot.later()` is non-empty,
/// adopts strictly the matching deferred panel plugin for overrides or static default chords.
pub(in crate::plugin_host) fn adopt_later_for_panel_key(app: &mut App, ev: &KeyEvent, tx: &Tx) {
    doze_owed(app);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (ev, tx);
    }
    #[cfg(target_arch = "wasm32")]
    {
        if rune::Tracked::untracked(&app.plugins).boot.later().is_empty()
            || !(app.side_open() || app.bottom_open())
        {
            return;
        }
        let mut to_adopt: Vec<String> = Vec::new();
        for (id, kb) in crate::keymap::overrides::commands() {
            if !kb.matches_tx(ev, tx) {
                continue;
            }
            if let Some((owner, _)) = id.split_once('.')
                && rune::Tracked::untracked(&app.plugins).is_deferred(owner)
                && sources::contributions(owner).contains(&"Panel")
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
            .filter_map(|(owner, cmd, spec)| Some((owner, cmd, spec.parse::<rune::Keybind>().ok()?)))
            .collect()
        });
        for (owner, cmd, kb) in defaults {
            if crate::keymap::overrides::command(cmd).is_some() {
                continue;
            }
            if kb.matches_tx(ev, tx)
                && rune::Tracked::untracked(&app.plugins).is_deferred(owner)
                && !to_adopt.iter().any(|p| p == owner)
            {
                to_adopt.push((*owner).to_owned());
            }
        }
        for owner in to_adopt {
            adopt_later_id(app, &owner);
        }
    }
}

/// Adopts the deferred plugin owning menu item `key` (after `doze_owed`) when not yet listed.
pub(in crate::plugin_host) fn adopt_later_for_menu(app: &mut App, key: &str) {
    doze_owed(app);
    if !rune::Tracked::untracked(&app.plugins)
        .listed()
        .any(|(_, p)| p.half.contribs.borrow().menu_items.iter().any(|c| c.key == key))
        && let Some((owner, _)) = key.split_once('.')
    {
        adopt_later_id(app, owner);
    }
}

/// Adopts deferred `McpTool` plugins (after `doze_owed`) when `tool_name` is not yet listed.
pub(in crate::plugin_host) fn adopt_later_for_mcp(app: &mut App, tool_name: &str) {
    doze_owed(app);
    if !rune::Tracked::untracked(&app.plugins)
        .listed()
        .any(|(_, p)| p.half.contribs.borrow().mcp_tools.iter().any(|t| t.spec.name == tool_name))
    {
        adopt_later_kinds(app, &["McpTool"]);
    }
}

/// Whether `dormant.asked` has at least one request actionable on this tick (deferred `boot.later()`
/// entries wait quietly until `storage::is_ready()` so pre-Stage-B ticks never spin).
pub(in crate::plugin_host::runtime) fn has_ready_asked(app: &App) -> bool {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let asked = plugins.dormant.asked.borrow();
    if asked.is_empty() {
        return false;
    }
    if crate::storage::is_ready() || plugins.boot.later().is_empty() {
        return true;
    }
    asked.iter().any(|(id, _)| !plugins.is_deferred(id))
}

fn requeue_asked(app: &App, items: Vec<(String, dormant::Wait)>) {
    let mut q = rune::Tracked::untracked(&app.plugins).dormant.asked.borrow_mut();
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
pub(in crate::plugin_host::runtime) fn adopt_asked_later(
    app: &mut App,
    mut asked: Vec<(String, dormant::Wait)>,
    tx: &mut Tx,
) -> bool {
    {
        let plugins = rune::Tracked::untracked(&app.plugins);
        if plugins.boot.later().is_empty() {
            return false;
        }
        asked.retain(|(id, to)| *to >= dormant::Wait::Next && plugins.is_deferred(id));
    }
    if asked.is_empty() {
        return false;
    }
    if tx.input_waiting() {
        requeue_asked(app, asked);
        tx.wake_after(std::time::Duration::ZERO);
        return false;
    }
    doze_owed(app);
    for (id, to) in &asked {
        let should_bump = rune::Tracked::untracked(&app.plugins)
            .dormant
            .asleep
            .get(id)
            .is_some_and(|a| a.wait < *to);
        if should_bump && let Some(a) = app.plugins.dormant.asleep.get_mut(id) {
            a.wait = *to;
        }
    }
    {
        let plugins = rune::Tracked::untracked(&app.plugins);
        asked.retain(|(id, _)| plugins.is_deferred(id));
    }
    if asked.is_empty() {
        return false;
    }
    if !ensure_records_known(app) {
        requeue_asked(app, asked);
        return false;
    }
    let (id, to) = asked.swap_remove(0);
    let adopted = adopt_later_id(app, &id);
    if !adopted && rune::Tracked::untracked(&app.plugins).is_deferred(&id) {
        asked.push((id, to));
    }
    if !asked.is_empty() {
        requeue_asked(app, asked);
        if adopted {
            tx.wake_after(std::time::Duration::ZERO);
            if let Some(wake) = &*app.waker {
                wake();
            }
        }
    }
    adopted
}

/// Before writing incremental dormant records on `wasm32`, merges any plugin records persisted
/// into `localStorage` by sibling browser tabs that aren't in this tab's local map.
#[cfg(target_arch = "wasm32")]
pub(in crate::plugin_host::runtime) fn merge_fresh_dormant_records(app: &mut App) {
    let Some(existing) = crate::storage::text_fresh(dormant::RECORDS.0, dormant::RECORDS.1) else {
        return;
    };
    let parsed = opencode_plugin_runtime::dormant::parse_records(&existing);
    if !parsed.is_empty() {
        app.plugins
            .dormant
            .records
            .step(opencode_plugin_runtime::dormant::RecordsEvent::MergeMissing(parsed));
    }
}
