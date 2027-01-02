//! Sessions attached to this connection and the selection, commands and configuration advertised to the client.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use futures_util::StreamExt;
use opencode_api::client::Client;
use opencode_api::generated::{
    AgentID, ExperimentalMcpAddInput, ExperimentalMcpAddInputConfig, ExperimentalMcpRemoveInput, LocationQueryInput,
    ModelRef, SessionID, SessionInfo, SessionSwitchAgentInput, SessionSwitchModelInput,
};
use opencode_util::lock;
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::catalog::{Catalog, Catalogs};
use crate::client::{check, event_type, subscribe};
use crate::config_option::{Change, Selection, available_commands, config_options, current_mode, mode_state};
use crate::connection::{Connection, Responded};
use crate::error::Failure;
use crate::paths::fs_resolve;

/// A session attached to this connection.
#[derive(Debug)]
pub struct Attached {
    pub id: String,
    pub cwd: String,
    selection: Mutex<Selection>,
}

impl Attached {
    pub fn new(id: &str, cwd: &str, selection: Selection) -> Self {
        Self { id: id.to_owned(), cwd: cwd.to_owned(), selection: Mutex::new(selection) }
    }

    fn lock(&self) -> MutexGuard<'_, Selection> {
        lock(&self.selection)
    }

    pub fn selection(&self) -> Selection {
        self.lock().clone()
    }

    /// Applies `change` and returns the selection before it.
    fn update(&self, change: Option<&Change>) -> Selection {
        let mut selection = self.lock();
        let previous = selection.clone();
        if let Some(change) = change {
            *selection = previous.apply(change);
        }
        previous
    }

    /// Restores the field that `change` switches to its value in `base`.
    fn restore_field(&self, base: &Selection, change: &Change) {
        let mut selection = self.lock();
        match change {
            Change::Model(_) => selection.model = base.model.clone(),
            Change::Mode(_) => selection.mode_id = base.mode_id.clone(),
        }
    }
}

struct Entry {
    attached: Arc<Attached>,
    scope: CancellationToken,
    selected: mpsc::UnboundedSender<Change>,
    /// The selection the server last reported, which a switch to the same value leaves alone without an echo.
    confirmed: Selection,
    /// This adapter's switches whose echo has not arrived, oldest first.
    pending: Vec<(u64, Change)>,
}

#[derive(Default)]
struct McpState {
    servers: HashMap<String, Value>,
    registered: HashMap<String, Value>,
}

pub struct Sessions {
    client: Client,
    connection: Connection,
    catalogs: Arc<Catalogs>,
    entries: Mutex<HashMap<String, Entry>>,
    // Outlives entries so re-attaching does not re-add servers.
    mcp: Mutex<HashMap<String, Arc<Mutex<McpState>>>>,
    // Serializes MCP add and remove per normalized directory so a closing session cannot delete a newer session's server.
    mcp_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    next_pending: AtomicU64,
    connected: watch::Receiver<bool>,
    scope: CancellationToken,
}

impl Sessions {
    /// Subscribes before any attach, so a switch right after attaching reaches the session.
    pub fn new(client: Client, connection: Connection, catalogs: Arc<Catalogs>, scope: CancellationToken) -> Arc<Self> {
        let (connected_sender, connected) = watch::channel(false);
        let sessions = Arc::new(Self {
            client,
            connection,
            catalogs,
            entries: Mutex::default(),
            mcp: Mutex::default(),
            mcp_locks: Mutex::default(),
            next_pending: AtomicU64::new(0),
            connected,
            scope: scope.clone(),
        });
        let events = sessions.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = events.follow(&connected_sender) => {}
                () = scope.cancelled() => {}
            }
            connected_sender.send_replace(true);
        });
        sessions
    }

    async fn follow(&self, connected: &watch::Sender<bool>) {
        let mut stream = subscribe::<Value>(&self.client);
        while let Some(event) = stream.next().await {
            let event = match event {
                Ok(event) => event,
                Err(error) => {
                    log::warn!(cause = error.to_string().as_str(); "ACP selection event stream failed");
                    return;
                }
            };
            let data = event.get("data").unwrap_or(&Value::Null);
            match event_type(&event) {
                "server.connected" => {
                    connected.send_replace(true);
                }
                "location.shutdown" => {
                    let directory =
                        event.get("location").and_then(|location| location.get("directory")).and_then(Value::as_str);
                    self.shutdown(directory);
                }
                "session.renamed" => {
                    let Some(session_id) = data.get("sessionID").and_then(Value::as_str) else { continue };
                    let target = lock(&self.entries).get(session_id).map(|entry| entry.attached.id.clone());
                    if let (Some(target), Some(title)) = (target, data.get("title").and_then(Value::as_str)) {
                        let _ = self.connection.session_update(
                            &target,
                            &json!({ "sessionUpdate": "session_info_update", "title": title }),
                        );
                    }
                }
                // ACP has no goal update, so each change to a session's goal is sent as `session_info_update`
                // metadata, `null` once the goal is cleared.
                "rpc.opencode.goal.changed" => {
                    let Some((session_id, update)) = goal_update(data) else { continue };
                    let target = lock(&self.entries).get(session_id).map(|entry| entry.attached.id.clone());
                    if let Some(target) = target {
                        let _ = self.connection.session_update(&target, &update);
                    }
                }
                "session.model.selected" => {
                    let Some(session_id) = data.get("sessionID").and_then(Value::as_str) else { continue };
                    let Some(model) =
                        data.get("model").and_then(|model| serde_json::from_value::<ModelRef>(model.clone()).ok())
                    else {
                        continue;
                    };
                    self.echoed(session_id, Change::Model(model));
                }
                "session.agent.selected" => {
                    let Some(session_id) = data.get("sessionID").and_then(Value::as_str) else { continue };
                    let Some(agent) = data.get("agent").and_then(Value::as_str) else { continue };
                    self.echoed(session_id, Change::Mode(agent.to_owned()));
                }
                _ => {}
            }
        }
    }

    // A Location shutdown drops the MCP servers added to it, so they are added again before the next prompt.
    fn shutdown(&self, directory: Option<&str>) {
        let target = directory.map(fs_resolve);
        let matching: Vec<String> = lock(&self.entries)
            .iter()
            .filter(|(_, entry)| target.as_deref().is_none_or(|target| fs_resolve(&entry.attached.cwd) == target))
            .map(|(session_id, _)| session_id.clone())
            .collect();
        let mcp = lock(&self.mcp);
        for session_id in matching {
            if let Some(state) = mcp.get(&session_id) {
                lock(state).registered.clear();
            }
        }
    }

    // Echoes arrive in switch order, so a matched echo also settles this adapter's earlier switches of the same kind,
    // and while one of them is in flight it, not the echo, decides the selection.
    fn echoed(&self, session_id: &str, change: Change) {
        let mut entries = lock(&self.entries);
        let Some(entry) = entries.get_mut(session_id) else { return };
        entry.confirmed = entry.confirmed.apply(&change);
        if let Some(index) = entry.pending.iter().position(|(_, item)| same_change(item, &change)) {
            let mut position = 0;
            entry.pending.retain(|(_, item)| {
                let keep = !(position <= index && same_kind(item, &change));
                position += 1;
                keep
            });
            return;
        }
        if entry.pending.iter().any(|(_, item)| same_kind(item, &change)) {
            return;
        }
        let _ = entry.selected.send(change);
    }

    pub async fn attach(
        self: &Arc<Self>,
        session: &SessionInfo,
        cwd: &str,
        mcp_servers: &[Value],
        responded: Responded,
    ) -> Result<(Arc<Attached>, Vec<Value>, Value), Failure> {
        let mut connected = self.connected.clone();
        let _ = connected.wait_for(|connected| *connected).await;
        let current = self.catalogs.get(cwd).await?;
        let initial =
            Selection { model: session.model.clone(), mode_id: session.agent.as_ref().map(|agent| agent.0.clone()) };
        let attached = Arc::new(Attached::new(&session.id.0, cwd, initial.clone()));
        let (selected, mut selections) = mpsc::unbounded_channel();
        let scope = self.scope.child_token();
        // Swap at once so concurrent attaches of one ID cannot both keep a scope.
        let replaced = lock(&self.entries).insert(
            attached.id.clone(),
            Entry {
                attached: attached.clone(),
                scope: scope.clone(),
                selected,
                confirmed: initial,
                pending: Vec::new(),
            },
        );
        if let Some(replaced) = replaced {
            replaced.scope.cancel();
        }
        if let Err(error) = self.register_mcp(&attached, mcp_servers, true).await {
            self.remove(&attached.id, &attached).await;
            return Err(error);
        }
        let selection = attached.selection();
        let options = config_options(&current, &selection);
        let modes = mode_state(&current, &selection);
        let sessions = self.clone();
        let background = attached.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = sessions.publish(&background, current, &mut selections, responded) => {}
                () = scope.cancelled() => {}
            }
        });
        Ok((attached, options, modes))
    }

    // `changes` starts at the latest catalog, so a reload since `current` still pushes. One loop keeps
    // catalog and selection consistent.
    async fn publish(
        &self,
        attached: &Attached,
        current: Catalog,
        selections: &mut mpsc::UnboundedReceiver<Change>,
        responded: Responded,
    ) {
        if !responded.wait().await {
            return;
        }
        if self.send_commands(&attached.id, &current).is_err() {
            return;
        }
        let Ok(mut changes) = self.catalogs.changes(&attached.cwd).await else { return };
        let mut previous = current;
        let next = changes.borrow_and_update().clone();
        self.changed(attached, &previous, &next, None);
        previous = next;
        loop {
            tokio::select! {
                changed = changes.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    let next = changes.borrow_and_update().clone();
                    self.changed(attached, &previous, &next, None);
                    previous = next;
                }
                change = selections.recv() => {
                    let Some(change) = change else { return };
                    self.changed(attached, &previous, &previous, Some(&change));
                }
            }
        }
    }

    fn send_commands(&self, session_id: &str, catalog: &Catalog) -> Result<(), Failure> {
        self.connection.session_update(
            session_id,
            &json!({
                "sessionUpdate": "available_commands_update",
                "availableCommands": available_commands(catalog),
            }),
        )
    }

    fn changed(&self, attached: &Attached, previous: &Catalog, next: &Catalog, patch: Option<&Change>) {
        let selection = attached.update(patch);
        let patched = patch.map_or_else(|| selection.clone(), |change| selection.apply(change));
        let options = config_options(next, &patched);
        if options != config_options(previous, &selection) {
            let _ = self.connection.session_update(
                &attached.id,
                &json!({ "sessionUpdate": "config_option_update", "configOptions": options }),
            );
        }
        let mode = current_mode(next, &patched);
        if mode != current_mode(previous, &selection) {
            let _ = self.connection.session_update(
                &attached.id,
                &json!({ "sessionUpdate": "current_mode_update", "currentModeId": mode }),
            );
        }
        if next.commands != previous.commands {
            let _ = self.send_commands(&attached.id, next);
        }
    }

    fn mcp_lock(&self, directory: &str) -> Arc<tokio::sync::Mutex<()>> {
        lock(&self.mcp_locks).entry(directory.to_owned()).or_default().clone()
    }

    /// With `replace`, `servers` is the session's full list: servers an earlier attach registered but this one
    /// omits are removed.
    async fn register_mcp(&self, attached: &Arc<Attached>, servers: &[Value], replace: bool) -> Result<(), Failure> {
        if servers.is_empty() && !lock(&self.mcp).contains_key(&attached.id) {
            return Ok(());
        }
        let gate = self.mcp_lock(&fs_resolve(&attached.cwd));
        let _guard = gate.lock().await;
        let state = {
            let entries = lock(&self.entries);
            if !entries.get(&attached.id).is_some_and(|entry| Arc::ptr_eq(&entry.attached, attached)) {
                return Ok(());
            }
            lock(&self.mcp).entry(attached.id.clone()).or_default().clone()
        };
        let dropped: Vec<String> = {
            let mut state = lock(&state);
            let mut dropped = Vec::new();
            if replace {
                let names: Vec<&str> =
                    servers.iter().filter_map(|server| server.get("name").and_then(Value::as_str)).collect();
                let omitted: Vec<String> =
                    state.servers.keys().filter(|name| !names.contains(&name.as_str())).cloned().collect();
                for name in omitted {
                    state.servers.remove(&name);
                    if state.registered.remove(&name).is_some() {
                        dropped.push(name);
                    }
                }
            }
            for server in servers {
                if let Some(name) = server.get("name").and_then(Value::as_str) {
                    state.servers.insert(name.to_owned(), mcp_config(server));
                }
            }
            dropped
        };
        self.remove_unused_mcp(&attached.cwd, dropped).await;
        let attached_current =
            lock(&self.entries).get(&attached.id).is_some_and(|entry| Arc::ptr_eq(&entry.attached, attached));
        if !attached_current {
            return Ok(());
        }
        let additions: Vec<(String, Value, Option<Value>)> = {
            let mut state = lock(&state);
            let pending: Vec<(String, Value)> = state
                .servers
                .iter()
                .filter(|(name, config)| state.registered.get(*name) != Some(*config))
                .map(|(name, config)| (name.clone(), config.clone()))
                .collect();
            pending
                .into_iter()
                .map(|(name, config)| {
                    let previous = state.registered.insert(name.clone(), config.clone());
                    (name, config, previous)
                })
                .collect()
        };
        let results = futures_util::future::join_all(additions.into_iter().map(|(name, config, previous)| {
            let client = self.client.clone();
            let cwd = attached.cwd.clone();
            // A spawned task finishes even when the caller stops waiting (TS: uninterruptible).
            tokio::spawn(async move {
                let result = client
                    .experimental_mcp_add(&ExperimentalMcpAddInput {
                        server: name.clone(),
                        location: Some(LocationQueryInput { directory: Some(cwd) }),
                        config: ExperimentalMcpAddInputConfig::Unknown(config),
                    })
                    .await;
                (name, previous, check(result))
            })
        }))
        .await;
        let mut failure = None;
        for result in results {
            let Ok((name, previous, result)) = result else { continue };
            if let Err(error) = result {
                let mut state = lock(&state);
                // A failed re-add leaves the earlier server registered, unless its Location shut down meanwhile.
                if state.registered.remove(&name).is_some()
                    && let Some(previous) = previous
                {
                    state.registered.insert(name, previous);
                }
                failure.get_or_insert(error);
            }
        }
        failure.map_or(Ok(()), Err)
    }

    // Servers are registered per directory, so keep one while another attached session there still registers it.
    async fn unregister_mcp(&self, cwd: &str, state: Arc<Mutex<McpState>>) {
        let gate = self.mcp_lock(&fs_resolve(cwd));
        let _guard = gate.lock().await;
        let candidates: Vec<String> = lock(&state).registered.keys().cloned().collect();
        self.remove_unused_mcp(cwd, candidates).await;
    }

    // Callers hold the directory's MCP lock.
    async fn remove_unused_mcp(&self, cwd: &str, candidates: Vec<String>) {
        if candidates.is_empty() {
            return;
        }
        let target = fs_resolve(cwd);
        let peers: Vec<String> = lock(&self.entries)
            .values()
            .filter(|entry| fs_resolve(&entry.attached.cwd) == target)
            .map(|entry| entry.attached.id.clone())
            .collect();
        let unused: Vec<String> = {
            let mcp = lock(&self.mcp);
            candidates
                .into_iter()
                .filter(|name| {
                    !peers.iter().any(|id| mcp.get(id).is_some_and(|other| lock(other).registered.contains_key(name)))
                })
                .collect()
        };
        futures_util::future::join_all(unused.into_iter().map(|server| {
            let client = self.client.clone();
            let directory = cwd.to_owned();
            async move {
                let _ = client
                    .experimental_mcp_remove(&ExperimentalMcpRemoveInput {
                        server,
                        location: Some(LocationQueryInput { directory: Some(directory) }),
                    })
                    .await;
            }
        }))
        .await;
    }

    /// Adds the session's MCP servers again after its Location was shut down, which drops them.
    pub async fn restore_mcp(&self, attached: &Arc<Attached>) -> Result<(), Failure> {
        let needs_restore = lock(&self.mcp).get(&attached.id).is_some_and(|state| {
            let state = lock(state);
            state.servers.iter().any(|(name, config)| state.registered.get(name) != Some(config))
        });
        if needs_restore {
            self.register_mcp(attached, &[], false).await?;
        }
        Ok(())
    }

    async fn remove(&self, session_id: &str, attached: &Arc<Attached>) {
        let removed = {
            let mut entries = lock(&self.entries);
            match entries.get(session_id) {
                Some(entry) if Arc::ptr_eq(&entry.attached, attached) => {
                    let entry = entries.remove(session_id);
                    let mcp = lock(&self.mcp).remove(session_id);
                    entry.map(|entry| (entry, mcp))
                }
                _ => None,
            }
        };
        let Some((entry, mcp)) = removed else { return };
        entry.scope.cancel();
        if let Some(mcp) = mcp {
            self.unregister_mcp(&entry.attached.cwd, mcp).await;
        }
    }

    pub async fn detach(&self, session_id: &str) {
        let attached = lock(&self.entries).get(session_id).map(|entry| entry.attached.clone());
        if let Some(attached) = attached {
            self.remove(session_id, &attached).await;
        }
    }

    pub async fn release(&self, attached: &Arc<Attached>) {
        self.remove(&attached.id, attached).await;
    }

    pub fn require(&self, session_id: &str) -> Result<Arc<Attached>, Failure> {
        lock(&self.entries)
            .get(session_id)
            .map(|entry| entry.attached.clone())
            .ok_or_else(|| Failure::SessionNotFound { session_id: session_id.to_owned() })
    }

    /// Returns the cancellation token for `attached` while it remains attached.
    pub fn scope(&self, attached: &Arc<Attached>) -> Option<CancellationToken> {
        lock(&self.entries)
            .get(&attached.id)
            .filter(|entry| Arc::ptr_eq(&entry.attached, attached))
            .map(|entry| entry.scope.clone())
    }

    /// Runs `work` until it ends or the session detaches.
    pub fn fork(
        &self,
        attached: &Arc<Attached>,
        work: impl Future<Output = ()> + Send + 'static,
    ) -> Result<(), Failure> {
        let scope = lock(&self.entries)
            .get(&attached.id)
            .filter(|entry| Arc::ptr_eq(&entry.attached, attached))
            .map(|entry| entry.scope.clone())
            .ok_or_else(|| Failure::SessionNotFound { session_id: attached.id.clone() })?;
        tokio::spawn(async move {
            tokio::select! {
                () = work => {}
                () = scope.cancelled() => {}
            }
        });
        Ok(())
    }

    // Updates the selection before switching so the echoed event is a no-op, and restores it if the switch fails.
    pub async fn select(&self, attached: &Arc<Attached>, change: Change) -> Result<(), Failure> {
        // The server publishes nothing for a switch to its current value, so only a real change waits for an echo.
        let tracked = {
            let mut entries = lock(&self.entries);
            entries.get_mut(&attached.id).filter(|entry| Arc::ptr_eq(&entry.attached, attached)).and_then(|entry| {
                if holds(&entry.confirmed, &change) {
                    return None;
                }
                let id = self.next_pending.fetch_add(1, Ordering::Relaxed);
                entry.pending.push((id, change.clone()));
                Some(id)
            })
        };
        let previous = attached.update(Some(&change));
        let session_id = SessionID(attached.id.clone());
        let result = check(match &change {
            Change::Model(model) => {
                self.client.session_switch_model(&SessionSwitchModelInput { session_id, model: model.clone() }).await
            }
            Change::Mode(agent) => {
                self.client
                    .session_switch_agent(&SessionSwitchAgentInput { session_id, agent: AgentID(agent.clone()) })
                    .await
            }
        });
        if let Err(error) = result {
            let mut entries = lock(&self.entries);
            let mut entry = entries.get_mut(&attached.id).filter(|entry| Arc::ptr_eq(&entry.attached, attached));
            if let (Some(entry), Some(id)) = (entry.as_deref_mut(), tracked) {
                entry.pending.retain(|(pending, _)| *pending != id);
            }
            let latest = entry
                .as_ref()
                .and_then(|entry| entry.pending.iter().rev().find(|(_, item)| same_kind(item, &change)))
                .map(|(_, item)| item.clone());
            match latest {
                Some(latest) => {
                    attached.update(Some(&latest));
                }
                None => {
                    let base = entry.as_ref().map_or(&previous, |entry| &entry.confirmed);
                    attached.restore_field(base, &change);
                }
            }
            return Err(error);
        }
        Ok(())
    }
}

/// The session and the ACP update of an `rpc.opencode.goal.changed` event: its goal under `_meta["opencode/goal"]`,
/// `null` once cleared. An event with no session ID, or a goal that is neither an object nor `null`, gives none.
fn goal_update(data: &Value) -> Option<(&str, Value)> {
    let session_id = data.get("sessionID")?.as_str()?;
    let goal = data.get("goal").filter(|goal| goal.is_object() || goal.is_null())?;
    Some((session_id, json!({ "sessionUpdate": "session_info_update", "_meta": { "opencode/goal": goal } })))
}
fn same_kind(a: &Change, b: &Change) -> bool {
    matches!((a, b), (Change::Model(_), Change::Model(_)) | (Change::Mode(_), Change::Mode(_)))
}

fn same_change(a: &Change, b: &Change) -> bool {
    match (a, b) {
        (Change::Model(a), Change::Model(b)) => same_model(Some(a), Some(b)),
        (Change::Mode(a), Change::Mode(b)) => a == b,
        _ => false,
    }
}

// Core treats a missing variant as the default one.
fn same_model(a: Option<&ModelRef>, b: Option<&ModelRef>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => {
            a.provider_id == b.provider_id
                && a.id == b.id
                && a.variant.as_deref().unwrap_or("default") == b.variant.as_deref().unwrap_or("default")
        }
        (None, None) => true,
        _ => false,
    }
}

fn holds(selection: &Selection, change: &Change) -> bool {
    match change {
        Change::Model(model) => same_model(selection.model.as_ref(), Some(model)),
        Change::Mode(mode) => selection.mode_id.as_deref() == Some(mode.as_str()),
    }
}

fn pairs(items: Option<&Value>) -> Value {
    let mut object = Map::new();
    for item in items.and_then(Value::as_array).into_iter().flatten() {
        if let (Some(name), Some(value)) = (item.get("name").and_then(Value::as_str), item.get("value").cloned()) {
            object.insert(name.to_owned(), value);
        }
    }
    Value::Object(object)
}

fn mcp_config(server: &Value) -> Value {
    if server.get("type").is_some() {
        return json!({
            "type": "remote",
            "url": server.get("url").cloned().unwrap_or(Value::Null),
            "headers": pairs(server.get("headers")),
            "oauth": false,
        });
    }
    let mut command = vec![server.get("command").cloned().unwrap_or(Value::Null)];
    command.extend(server.get("args").and_then(Value::as_array).into_iter().flatten().cloned());
    json!({
        "type": "local",
        "command": command,
        "environment": pairs(server.get("env")),
    })
}

#[cfg(test)]
mod tests {
    use opencode_util::rng::SplitMix64;
    use serde_json::{Value, json};

    use super::goal_update;

    // Every well-formed change, a goal or its clearing, reaches the client unchanged under `opencode/goal`; any other
    // shape is dropped.
    #[test]
    fn goal_changes_become_session_info_metadata() {
        let mut rng = SplitMix64(108);
        let goals = [
            json!(null),
            json!({ "id": "goal_1", "objective": "keep the pool healthy", "status": "active", "rounds": 0 }),
            json!({ "id": "goal_2", "status": "complete", "maxRounds": 50, "updatedAt": 1 }),
        ];
        let invalid = [json!("active"), json!(3), json!([1])];
        let sessions = [json!("ses_a"), json!("ses_other"), json!(7), Value::Null];
        for _ in 0..2000 {
            let session = sessions[rng.below(sessions.len() as u64) as usize].clone();
            let (goal, valid) = match rng.below(4) {
                3 => (None, false),
                2 => (Some(invalid[rng.below(invalid.len() as u64) as usize].clone()), false),
                _ => (Some(goals[rng.below(goals.len() as u64) as usize].clone()), true),
            };
            let mut data = json!({ "sessionID": session });
            if let Some(goal) = &goal {
                data["goal"] = goal.clone();
            }
            let expected = (valid && session.is_string()).then(|| {
                let update = json!({ "sessionUpdate": "session_info_update", "_meta": { "opencode/goal": goal } });
                (session.as_str().unwrap(), update)
            });
            assert_eq!(goal_update(&data), expected, "{data}");
        }
    }
}
