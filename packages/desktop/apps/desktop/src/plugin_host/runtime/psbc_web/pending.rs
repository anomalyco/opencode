//! Per-plugin bounded FIFO wake queues keyed by activation generation, originating
//! server/session/tab context validation, cold MCP and `opencode-sources:` link retention,
//! and bounded server-event buffering while a plugin stays in `Life::Loading`.

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::Arc;

use opencode_kit::client_mcp::{McpCall, McpResult};
use opencode_kit::servers::ServerKey;
use opencode_plugin_runtime::dormant::Entry;
use opencode_plugin_spec::CommandSpec;
use rune::{Keybind, Tx};
use serde::Deserialize;
use serde_json::Value;

use crate::App;
use crate::plugin_host::commands::{Cmd, SlashRun};
use crate::plugin_host::{Life, Tier};
use crate::servers::runtime::same_peer_key;

/// Hard bound on queued cold-wake actions per plugin to prevent unbounded growth.
const MAX_PENDING_PER_PLUGIN: usize = 16;
/// Hard bound on server events buffered per `Life::Loading` plugin (matches `dormant::KEPT_EVENTS`).
const MAX_LOADING_EVENTS: usize = 256;
/// Link scheme handled exclusively by the bundled `sources` plugin.
const SOURCES_LINK_PREFIX: &str = "opencode-sources:";

/// Snapshot of the originating UI location when a cold-wake action was triggered, used to ensure
/// session-scoped actions never replay into a different server, session, or tab after navigation.
#[derive(Clone, Debug)]
pub(super) struct OriginContext {
    server: ServerKey,
    session: Option<String>,
    tab: Option<String>,
}

impl OriginContext {
    fn capture(app: &App) -> Self {
        Self {
            server: crate::servers::runtime::active(app).clone(),
            session: app.active_session_id().map(str::to_owned),
            tab: app.current_tab(),
        }
    }

    fn matches(&self, app: &App) -> bool {
        let active_server = crate::servers::runtime::active(app);
        same_peer_key(&self.server, active_server)
            && self.session.as_deref() == app.active_session_id()
            && self.tab.as_deref() == app.current_tab_str()
    }
}

pub(super) enum PendingAction {
    Command {
        id: String,
        input: Option<String>,
        restore_input: Option<String>,
        slash_raw: Option<String>,
        session_scoped: bool,
        origin: OriginContext,
        on_ran: Option<Box<dyn FnOnce(&mut App) + 'static>>,
    },
    MenuItem {
        key: String,
        target: String,
        session_scoped: bool,
        origin: OriginContext,
    },
    Link {
        href: String,
        origin: OriginContext,
    },
    Mcp {
        call: McpCall,
        server: ServerKey,
        token: std::sync::Weak<()>,
        session: String,
        directory: String,
    },
    Callback {
        origin: OriginContext,
        run: Box<dyn FnOnce(&mut App, &mut Tx)>,
    },
}

pub(super) struct LoadingCommand {
    key: &'static str,
    spec: CommandSpec,
    has_enabled_fn: bool,
    has_hidden_fn: bool,
}

struct PluginQueue {
    generation: u64,
    actions: Vec<PendingAction>,
    /// Recorded command entries kept visible while this plugin is `Life::Loading` so repeated
    /// slash commands (e.g. a second `/btw`) route into the queue instead of falling through to
    /// ordinary prompt submission.
    commands: Vec<LoadingCommand>,
}

type BufferedEvent = (String, String, Arc<Value>);

struct LoadingSub {
    prefixes: Vec<String>,
    events: Vec<BufferedEvent>,
}

fn lookup_index<V>(entries: &[(String, V)], id: &str) -> Result<usize, usize> {
    entries.binary_search_by(|(k, _)| k.as_str().cmp(id))
}
fn upsert_entry<V>(entries: &mut Vec<(String, V)>, id: &str, value: V) -> Option<V> {
    match lookup_index(entries, id) {
        Ok(i) => Some(std::mem::replace(&mut entries[i].1, value)),
        Err(i) => { entries.insert(i, (id.to_owned(), value)); None }
    }
}
fn remove_entry<V>(entries: &mut Vec<(String, V)>, id: &str) -> Option<V> { lookup_index(entries, id).ok().map(|i| entries.remove(i).1) }

/// Per-window coordinator for `Life::Loading` plugins' queued wake actions and buffered server
/// events. Both tables stay sorted by plugin ID to preserve deterministic lookup/iteration order.
#[derive(Default)]
pub(crate) struct PendingQueues {
    queues: Vec<(String, PluginQueue)>,
    next_gen: u64,
    /// Stored behind `RefCell` so `listens_loading` and `buffer_loading_event` work via `&App`
    /// without marking `Tracked<PluginHost>` dirty on unrelated events.
    loading_events: RefCell<Vec<(String, LoadingSub)>>,
}

impl PendingQueues {
    pub(super) fn begin(
        &mut self,
        id: &str,
        prefixes: Vec<String>,
        commands: Vec<LoadingCommand>,
    ) -> (u64, Vec<PendingAction>) {
        self.next_gen = self.next_gen.wrapping_add(1).max(1);
        let generation = self.next_gen;
        let next = PluginQueue { generation, actions: Vec::new(), commands };
        let abandoned = upsert_entry(&mut self.queues, id, next).map_or_else(Vec::new, |q| q.actions);
        let mut subs = self.loading_events.borrow_mut();
        let old = if prefixes.is_empty() { remove_entry(&mut *subs, id) } else {
            upsert_entry(&mut *subs, id, LoadingSub { prefixes, events: Vec::new() })
        };
        if let Some(old) = old { drop_buffered_events(old.events); }
        (generation, abandoned)
    }

    pub(super) fn generation_of(&self, id: &str) -> Option<u64> { lookup_index(&self.queues, id).ok().map(|i| self.queues[i].1.generation) }
    pub(super) fn matches_generation(&self, id: &str, generation: u64) -> bool { self.generation_of(id) == Some(generation) }

    pub(super) fn take_actions_if_gen(&mut self, id: &str, generation: u64) -> Vec<PendingAction> {
        match lookup_index(&self.queues, id) {
            Ok(i) if self.queues[i].1.generation == generation => self.queues.remove(i).1.actions,
            _ => Vec::new(),
        }
    }

    fn push(&mut self, id: &str, action: PendingAction) -> Result<Option<PendingAction>, PendingAction> {
        let Ok(i) = lookup_index(&self.queues, id) else { return Err(action) };
        let actions = &mut self.queues[i].1.actions;
        let evicted = (actions.len() >= MAX_PENDING_PER_PLUGIN).then(|| actions.remove(0));
        actions.push(action);
        Ok(evicted)
    }
}

fn drop_buffered_events(events: Vec<BufferedEvent>) {
    for (_, _, data) in events {
        crate::plugin_host::drop_arc_value_off_ui(data);
    }
}

fn is_loading_plugin(app: &App, id: &str) -> bool {
    let plugins = rune::Tracked::untracked(&app.plugins);
    plugins.find(id).is_some_and(|i| matches!(plugins.list[i].life, Life::Loading))
}

fn enqueue_for_loading(app: &mut App, plugin: &str, action: PendingAction) -> Option<PendingAction> {
    if !is_loading_plugin(app, plugin) {
        return Some(action);
    }
    let user_action = !matches!(action, PendingAction::Mcp { .. });
    match app.plugins.pending_wakes.push(plugin, action) {
        Ok(evicted) => {
            app.plugins.sleep_after_record.remove(plugin);
            if user_action {
                super::super::engine::mark_explicit(app);
            }
            if let Some(evicted) = evicted {
                cancel_single_action(app, evicted, "too many pending plugin actions");
            }
            None
        }
        Err(action) => Some(action),
    }
}

pub(super) fn cancel_actions(app: &mut App, actions: Vec<PendingAction>, reason: &str) {
    for action in actions {
        cancel_single_action(app, action, reason);
    }
}

fn cancel_single_action(app: &mut App, action: PendingAction, reason: &str) {
    match action {
        PendingAction::Mcp { call, .. } => call.respond(McpResult::error(reason.to_owned())),
        PendingAction::Command { id, slash_raw: Some(raw), origin, .. } => {
            restore_or_notify_slash(app, &id, &raw, &origin, reason);
        }
        PendingAction::Command { .. }
        | PendingAction::MenuItem { .. }
        | PendingAction::Link { .. }
        | PendingAction::Callback { .. } => {}
    }
}

/// Clears pending wake actions, buffered loading events, catch-up events, and `sleep_after_record`
/// for `plugin`, responding with `reason` to any queued MCP calls and restoring/notifying queued
/// slash-command text.
pub(crate) fn cancel_loading(app: &mut App, plugin: &str, reason: &str) {
    app.plugins.sleep_after_record.remove(plugin);
    let actions = remove_entry(&mut app.plugins.pending_wakes.queues, plugin).map(|q| q.actions);
    let loading = remove_entry(&mut *app.plugins.pending_wakes.loading_events.borrow_mut(), plugin);
    if let Some(sub) = loading { drop_buffered_events(sub.events); }
    if let Some(caught) = app.plugins.dormant.catch_up.remove(plugin) { drop_buffered_events(caught); }
    if let Some(actions) = actions { cancel_actions(app, actions, reason); }
}

/// Whether any `Life::Loading` plugin has a recorded server-event subscription matching `ty`.
pub(crate) fn listens_loading(app: &App, ty: &str) -> bool {
    let subs = rune::Tracked::untracked(&app.plugins).pending_wakes.loading_events.borrow();
    subs.iter().any(|(_, sub)| sub.prefixes.iter().any(|p| ty.starts_with(p.as_str())))
}

/// Buffers server event `(server_id, ty, data)` for every `Life::Loading` plugin subscribed to
/// `ty`, bounded to [`MAX_LOADING_EVENTS`] per plugin.
pub(crate) fn buffer_loading_event(app: &App, server_id: &str, ty: &str, data: &Arc<Value>) {
    let mut subs = rune::Tracked::untracked(&app.plugins).pending_wakes.loading_events.borrow_mut();
    for (_, sub) in subs.iter_mut() {
        if !sub.prefixes.iter().any(|p| ty.starts_with(p.as_str())) {
            continue;
        }
        if sub.events.len() >= MAX_LOADING_EVENTS {
            crate::plugin_host::drop_arc_value_off_ui(sub.events.remove(0).2);
        }
        sub.events.push((server_id.to_owned(), ty.to_owned(), Arc::clone(data)));
    }
}

/// Moves any server events buffered while `id` was `Life::Loading` into `dormant.catch_up[id]`
/// (deduplicating against `app.plugins.events`) so the next poll delivers them in order.
pub(super) fn drain_loading_events_to_catch_up(app: &mut App, id: &str) {
    let Some(sub) = remove_entry(&mut *app.plugins.pending_wakes.loading_events.borrow_mut(), id) else { return };
    if sub.events.is_empty() {
        return;
    }
    let kept: Vec<BufferedEvent> = {
        let pending = app.plugins.events.borrow();
        sub.events
            .into_iter()
            .filter(|e| {
                !pending.iter().any(|p| {
                    p.0 == e.0 && p.1 == e.1 && (Arc::ptr_eq(&p.2, &e.2) || p.2 == e.2)
                })
            })
            .collect()
    };
    if !kept.is_empty() {
        app.plugins.dormant.catch_up.entry(id.to_owned()).or_default().extend(kept);
    }
}

/// Captured command owner and scope metadata read before `wake_owners` clears dormant contribs.
pub(crate) struct CommandWakeMeta {
    owner: String,
    session_scoped: bool,
    slash_name: Option<String>,
}

/// Parses recorded `commands` entries from a plugin's dormant `Record` so they stay listed
/// while the plugin's `.psbcpack` or store is loading.
pub(super) fn loading_commands_from_record(entries: &[Entry]) -> Vec<LoadingCommand> {
    entries
        .iter()
        .filter_map(|e| {
            let spec = CommandSpec::deserialize(&e.spec).ok()?;
            Some(LoadingCommand {
                key: crate::plugin_host::icons::intern(&e.key),
                spec,
                has_enabled_fn: e.fns.iter().any(|f| f == "enabled"),
                has_hidden_fn: e.fns.iter().any(|f| f == "hidden"),
            })
        })
        .collect()
}

/// Returns `(order, default_first_chord)` for the first recorded command matching `id` across
/// currently `Life::Loading` plugins, matching [`extend_loading_commands`] without building `Cmd`
/// entries or interning strings; parsing the single matched keybind string still allocates a short
/// chord `Vec` inside Rune.
pub(crate) fn loading_command_chord(app: &App, id: &str) -> Option<(i64, Option<rune::Chord>)> {
    let plugins = rune::Tracked::untracked(&app.plugins);
    for (plugin_id, queue) in &plugins.pending_wakes.queues {
        if queue.commands.is_empty() {
            continue;
        }
        let Some(p) = plugins.find(plugin_id).map(|i| &plugins.list[i]) else { continue };
        if !matches!(p.life, Life::Loading) {
            continue;
        }
        if let Some(cmd) = queue.commands.iter().find(|cmd| cmd.key == id) {
            let order = cmd.spec.order.unwrap_or(i64::MAX);
            let chord = cmd
                .spec
                .bind
                .as_deref()
                .and_then(|b| b.parse::<Keybind>().ok())
                .and_then(|k| k.chords().first().copied());
            return Some((order, chord));
        }
    }
    None
}

/// Appends recorded commands belonging to currently `Life::Loading` plugins to `out`, using the
/// same native bundled flag predicates as `bridge::commands::flag`.
pub(crate) fn extend_loading_commands(app: &App, out: &mut Vec<Cmd>) {
    use crate::plugin_host::bridge::command_flags;
    use crate::plugin_host::icons::intern;
    let plugins = rune::Tracked::untracked(&app.plugins);
    let mut seen_ids: Option<HashSet<&'static str>> = None;
    for (plugin_id, queue) in &plugins.pending_wakes.queues {
        if queue.commands.is_empty() {
            continue;
        }
        let Some(p) = plugins.find(plugin_id).map(|i| &plugins.list[i]) else { continue };
        if !matches!(p.life, Life::Loading) {
            continue;
        }
        let bundled = p.tier == Tier::Bundled;
        for cmd in &queue.commands {
            let duplicate = match &mut seen_ids {
                Some(set) => !set.insert(cmd.key),
                None if out.len() > 8 => {
                    let mut set: HashSet<&'static str> = out.iter().map(|existing| existing.id).collect();
                    let inserted = set.insert(cmd.key);
                    seen_ids = Some(set);
                    !inserted
                }
                None => out.iter().any(|existing| existing.id == cmd.key),
            };
            if duplicate {
                continue;
            }
            let s = &cmd.spec;
            let eval_flag = |name: &str, has_fn: bool, value: Option<bool>, default: bool| {
                if bundled && has_fn {
                    command_flags::evaluate(app, plugin_id, cmd.key, name)
                        .unwrap_or_else(|| value.unwrap_or(default))
                } else {
                    value.unwrap_or(default)
                }
            };
            out.push(Cmd {
                id: cmd.key,
                title: intern(&s.title),
                description: intern(s.description.as_deref().unwrap_or_default()),
                slash: s.slash.as_ref().map(|sl| intern(sl.name.trim_start_matches('/'))),
                slash_args: s.slash.as_ref().is_some_and(|sl| sl.arguments == Some(true)),
                keybind: s
                    .bind
                    .as_deref()
                    .and_then(|b| b.parse::<Keybind>().ok())
                    .filter(|k| !k.chords().is_empty()),
                order: s.order,
                section: s.section.map(command_flags::section),
                hidden: eval_flag("hidden", cmd.has_hidden_fn, s.hidden, false),
                slash_only: crate::plugin_host::commands::is_slash_only_spec(s, cmd.has_hidden_fn),
                follows: s.follows.as_deref().map(intern),
                featured: s.featured == Some(true),
                editable: s.editable == Some(true),
                needs_session: s.requires_session == Some(true),
                enabled: eval_flag("enabled", cmd.has_enabled_fn, s.enabled, true),
            });
        }
    }
}

/// Resolves command `id`'s owner and session/slash metadata before `wake_owners` clears contribs.
pub(crate) fn command_owner_before_wake(app: &App, id: &str) -> Option<CommandWakeMeta> {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let listed = plugins.listed().find_map(|(_, p)| {
        let contribs = p.half.contribs.borrow();
        let cmd = contribs.commands.iter().find(|c| c.key == id)?;
        Some(CommandWakeMeta {
            owner: p.manifest.id.clone(),
            session_scoped: cmd.spec.requires_session == Some(true),
            slash_name: cmd.spec.slash.as_ref().map(|s| s.name.trim_start_matches('/').to_owned()),
        })
    });
    if listed.is_some() {
        return listed;
    }
    plugins.pending_wakes.queues.iter().find_map(|(owner, queue)| {
        let cmd = queue.commands.iter().find(|c| c.key == id)?;
        Some(CommandWakeMeta {
            owner: owner.clone(),
            session_scoped: cmd.spec.requires_session == Some(true),
            slash_name: cmd.spec.slash.as_ref().map(|s| s.name.trim_start_matches('/').to_owned()),
        })
    })
}

fn record_command_meta(app: &App, owner: &str, id: &str) -> (bool, Option<String>) {
    let Some(rec) = app.plugins.dormant.records.get(owner) else {
        return (false, None);
    };
    let Some(entry) = rec.window.get("commands").and_then(|es| es.iter().find(|e| e.key == id)) else {
        return (false, None);
    };
    let slash_name = entry
        .spec
        .get("slash")
        .and_then(|s| s.get("name"))
        .and_then(Value::as_str)
        .map(|s| s.trim_start_matches('/').to_owned());
    let req_session = entry.spec.get("requiresSession").and_then(Value::as_bool) == Some(true);
    (req_session, slash_name)
}

/// Queues command `id` for FIFO replay if its owning plugin is currently in `Life::Loading`.
pub(crate) fn queue_command_if_loading(
    app: &mut App,
    known: Option<CommandWakeMeta>,
    id: &str,
    input: Option<&str>,
    restore_input: Option<&str>,
    on_ran: &mut Option<Box<dyn FnOnce(&mut App) + 'static>>,
) -> bool {
    let (plugin, mut session_scoped, slash_name) = match known {
        Some(m) => (m.owner, m.session_scoped, m.slash_name),
        None => {
            let Some((owner, _)) = id.split_once('.') else { return false };
            if !is_loading_plugin(app, owner) {
                return false;
            }
            let (scoped, slash) = record_command_meta(app, owner, id);
            (owner.to_owned(), scoped, slash)
        }
    };
    if !is_loading_plugin(app, &plugin) {
        return false;
    }
    if input.is_some() {
        session_scoped = true;
    }
    let slash_raw = restore_input.or(input).map(|text| {
        let name = slash_name.as_deref().unwrap_or(&plugin);
        if text.trim().is_empty() { format!("/{name}") } else { format!("/{name} {text}") }
    });
    let action = PendingAction::Command {
        id: id.to_owned(),
        input: input.map(str::to_owned),
        restore_input: restore_input.map(str::to_owned),
        slash_raw,
        session_scoped,
        origin: OriginContext::capture(app),
        on_ran: on_ran.take(),
    };
    match enqueue_for_loading(app, &plugin, action) {
        None => true,
        Some(PendingAction::Command { on_ran: returned, .. }) => {
            *on_ran = returned;
            false
        }
        Some(_) => false,
    }
}

/// Resolves the dormant owner of menu item `key` before `wake_owners` clears its recorded contribs.
pub(crate) fn menu_owner_before_wake(app: &App, key: &str) -> Option<(String, bool)> {
    let plugins = rune::Tracked::untracked(&app.plugins);
    plugins.listed().find_map(|(_, p)| {
        let contribs = p.half.contribs.borrow();
        let item = contribs.menu_items.iter().find(|c| c.key == key)?;
        let scoped = item.spec.menu.as_str().starts_with("session.");
        Some((p.manifest.id.clone(), scoped))
    })
}

/// Queues menu item `key` for FIFO replay if its owning plugin is currently in `Life::Loading`.
pub(crate) fn queue_menu_item_if_loading(
    app: &mut App,
    known: Option<(String, bool)>,
    key: &str,
    target: &str,
) -> bool {
    let (plugin, session_scoped) = match known {
        Some(pair) => pair,
        None => {
            let Some((owner, _)) = key.split_once('.') else { return false };
            let entry = app
                .plugins
                .dormant
                .records
                .get(owner)
                .and_then(|rec| rec.window.get("menu_items"))
                .and_then(|items| items.iter().find(|e| e.key == key));
            let Some(entry) = entry else { return false };
            let scoped = entry
                .spec
                .get("menu")
                .and_then(Value::as_str)
                .is_some_and(|m| m.starts_with("session."));
            (owner.to_owned(), scoped)
        }
    };
    if !is_loading_plugin(app, &plugin) {
        return false;
    }
    let action = PendingAction::MenuItem {
        key: key.to_owned(),
        target: target.to_owned(),
        session_scoped,
        origin: OriginContext::capture(app),
    };
    enqueue_for_loading(app, &plugin, action).is_none()
}

/// Queues an `opencode-sources:` link when the bundled `sources` plugin is currently `Life::Loading`
/// so the first click does not fall through to ordinary link handling.
pub(crate) fn queue_link_if_loading(app: &mut App, href: &str) -> bool {
    if !href.starts_with(SOURCES_LINK_PREFIX) || !app.settings.sources() {
        return false;
    }
    if !is_loading_plugin(app, "sources") {
        return false;
    }
    let action = PendingAction::Link { href: href.to_owned(), origin: OriginContext::capture(app) };
    enqueue_for_loading(app, "sources", action).is_none()
}

/// Resolves the owner of MCP tool `tool_name` before `wake_and_find_fn` clears dormant contribs.
pub(crate) fn mcp_owner_before_wake(app: &App, tool_name: &str) -> Option<String> {
    let plugins = rune::Tracked::untracked(&app.plugins);
    plugins.listed().find_map(|(_, p)| {
        p.half
            .contribs
            .borrow()
            .mcp_tools
            .iter()
            .any(|t| t.spec.name == tool_name)
            .then(|| p.manifest.id.clone())
    })
}

fn builtin_mcp_owner(tool_name: &str) -> Option<&'static str> {
    match tool_name {
        "open_file" => Some("file"),
        "open_diff" => Some("review"),
        "open_terminal" => Some("terminal"),
        _ => None,
    }
}

fn record_mcp_owner(app: &App, tool_name: &str) -> Option<String> {
    for id in super::super::sources::builtin_ids() {
        let Some(rec) = app.plugins.dormant.records.get(id) else { continue };
        let has_tool = rec
            .window
            .get("mcp_tools")
            .into_iter()
            .chain(rec.app.get("mcp_tools"))
            .flatten()
            .any(|e| e.spec.get("name").and_then(Value::as_str) == Some(tool_name));
        if has_tool {
            return Some(id.to_owned());
        }
    }
    builtin_mcp_owner(tool_name).map(str::to_owned)
}

/// Retains `call` while its owning plugin is in `Life::Loading`, returning `None` when queued so
/// the caller does not emit `Unknown tool`, or `Some(call)` when no loading plugin owns it.
pub(crate) fn queue_mcp_if_loading(
    app: &mut App,
    known_owner: Option<&str>,
    call: McpCall,
    session: &str,
    directory: &str,
) -> Option<McpCall> {
    let Some(plugin) = known_owner
        .map(str::to_owned)
        .or_else(|| record_mcp_owner(app, &call.name))
    else {
        return Some(call);
    };
    let action = PendingAction::Mcp {
        call,
        server: crate::servers::runtime::active(app).clone(),
        token: app.server_jobs_token(),
        session: session.to_owned(),
        directory: directory.to_owned(),
    };
    match enqueue_for_loading(app, &plugin, action) {
        None => None,
        Some(PendingAction::Mcp { call, .. }) => Some(call),
        Some(_) => None,
    }
}

/// Queues `run` for one-shot replay if `plugin` is currently in `Life::Loading`, capturing the
/// originating server/session/tab context so stale UI toggles are skipped on replay.
pub(crate) fn queue_callback_if_loading(
    app: &mut App,
    plugin: &str,
    run: impl FnOnce(&mut App, &mut Tx) + 'static,
) -> bool {
    let action = PendingAction::Callback { origin: OriginContext::capture(app), run: Box::new(run) };
    enqueue_for_loading(app, plugin, action).is_none()
}

/// Replays queued actions for `plugin` in FIFO order after successful activation, skipping
/// session-scoped actions whose [`OriginContext`] no longer matches (and preserving slash input).
pub(super) fn replay_actions(
    app: &mut App,
    plugin: &str,
    actions: Vec<PendingAction>,
    tx: &mut Tx,
) {
    let mut iter = actions.into_iter();
    while let Some(action) = iter.next() {
        let still_running =
            app.plugins.find(plugin).is_some_and(|i| app.plugins.list[i].running());
        if !still_running {
            cancel_single_action(app, action, "plugin stopped before replay");
            for rest in iter {
                cancel_single_action(app, rest, "plugin stopped before replay");
            }
            return;
        }
        match action {
            PendingAction::Command {
                id,
                input,
                restore_input,
                slash_raw,
                session_scoped,
                origin,
                on_ran,
            } => {
                if session_scoped && !origin.matches(app) {
                    if let Some(raw) = slash_raw {
                        restore_or_notify_slash(
                            app,
                            &id,
                            &raw,
                            &origin,
                            "switched sessions before plugin finished loading",
                        );
                    }
                    continue;
                }
                let outcome = crate::plugin_host::bridge::commands::run_with_on_ran(
                    app,
                    &id,
                    input.as_deref(),
                    restore_input.as_deref(),
                    tx,
                    on_ran,
                );
                if matches!(outcome, SlashRun::Failed | SlashRun::NotHandled)
                    && let Some(raw) = slash_raw
                {
                    restore_or_notify_slash(
                        app,
                        &id,
                        &raw,
                        &origin,
                        "command was unavailable when plugin finished loading",
                    );
                }
            }
            PendingAction::MenuItem { key, target, session_scoped, origin } => {
                if session_scoped && !origin.matches(app) {
                    continue;
                }
                let _ = crate::plugin_host::bridge::commands::run_menu_item(app, &key, &target, tx);
            }
            PendingAction::Link { href, origin } => {
                if !origin.matches(app) {
                    continue;
                }
                let _ = crate::plugin_host::bridge::commands::open_link(app, &href, tx);
            }
            PendingAction::Mcp { call, server, token, session, directory } => {
                let mut pending = Some(call);
                let ok = (token.upgrade().is_some() && !crate::servers::runtime::signed_out(&server))
                    .then(|| {
                        crate::servers::runtime::with_resolved_server_no_snap(app, &server, |app| {
                            if !std::sync::Weak::ptr_eq(&token, &app.server_jobs_token()) {
                                return;
                            }
                            let root = app.panel_root(&session).to_owned();
                            let open = app.tabs.iter().any(|t| {
                                !t.is_draft()
                                    && same_peer_key(&t.server, &server)
                                    && (t.id == session || t.id == root)
                            });
                            if !open {
                                return;
                            }
                            let Some(call) = pending.take() else { return };
                            if let Some(unhandled) =
                                crate::plugin_host::bridge::commands::mcp_call(app, call, &session, &directory, tx)
                            {
                                let name = unhandled.name.clone();
                                unhandled.respond(McpResult::error(format!("Unknown tool: {name}")));
                            }
                        })
                    })
                    .flatten();
                if (ok.is_none() || pending.is_some())
                    && let Some(call) = pending.take()
                {
                    call.respond(McpResult::session_not_open(
                        opencode_feature_workspace_tools::rune_mcp::SESSION_NOT_OPEN_ERROR,
                    ));
                }
            }
            PendingAction::Callback { origin, run } => {
                if origin.matches(app) {
                    run(app, tx);
                }
            }
        }
    }
}

/// Restores cancelled/declined slash-command text strictly into the originating `(server,
/// session)` composer or empty parked draft. Never places submitted user text into a toast (which
/// could appear over another session/server or be copied into diagnostic status).
fn restore_or_notify_slash(
    app: &mut App,
    command_id: &str,
    raw: &str,
    origin: &OriginContext,
    reason: &str,
) {
    if origin.matches(app) {
        if app.composer.text.trim().is_empty() {
            app.composer.insert(raw);
        }
        crate::status_toast::say(app, "Command cancelled", &format!("{command_id}: {reason}"));
        return;
    }
    if let Some(key) = origin.session.as_deref().or(origin.tab.as_deref())
        && app.active_session_id() != Some(key)
        && app.current_tab_str() != Some(key)
        && !app.tabs.iter().any(|t| t.id == key && !same_peer_key(&t.server, &origin.server))
    {
        let restored = {
            let r = app.kernel.slots.get_mut(&crate::restore::RESTORE);
            let owner_ok = r.draft_owner(key).is_none_or(|o| same_peer_key(o, &origin.server));
            let empty = r.draft_text_owned(key).is_none_or(|t| t.trim().is_empty());
            if owner_ok && empty {
                r.set_draft_text(key.to_owned(), raw.to_owned());
                if !key.starts_with("draft_") && r.draft_owner(key).is_none() {
                    r.set_draft_owner(key.to_owned(), origin.server.clone());
                }
                true
            } else {
                false
            }
        };
        if restored {
            crate::status_toast::say(
                app,
                "Command cancelled",
                &format!("{command_id}: restored input to the previous session's draft."),
            );
            return;
        }
    }
    crate::status_toast::say(app, "Command cancelled", &format!("{command_id}: {reason}"));
}