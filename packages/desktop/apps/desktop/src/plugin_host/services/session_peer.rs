//! Multi-server helpers for `Sessions`, `Server`, and `Tabs` (contract 1.14): resolving
//! server keys, live clients, read-only peer session snapshots, root resolution, and reactive
//! peer-session dependency stamps.

use std::hash::{Hash, Hasher};

use mlua::{Lua, Table, Value};
use opencode_kit::servers::ServerKey;

use super::session::{other_server_session, server_id};
use super::{record, snapshot};
use crate::App;

/// Resolves a plugin server key (`ServerInfo.key`, `"local"` for sidecar) into a `ServerKey`.
pub fn resolve_server_key(key: &str) -> ServerKey {
    if key == opencode_kit::servers::ServerScope::LOCAL {
        ServerKey::sidecar()
    } else {
        ServerKey::new(key)
    }
}

/// Returns a live `opencode_kit::client::Server` handle for `key` across all connected servers.
pub(crate) fn live_server(app: &App, key: &ServerKey) -> Option<opencode_kit::client::Server> {
    if crate::servers::runtime::signed_out(key) {
        return None;
    }
    if *key == *crate::servers::runtime::active(app)
        && let crate::Source::Live { server, .. } = &*app.source
    {
        return Some(server.clone());
    }
    if key.is_sidecar() {
        return crate::servers::runtime::own_server();
    }
    crate::servers::runtime::listed()
        .into_iter()
        .find(|l| l.key == *key && !l.signed_out)
        .map(|l| l.server)
}

/// Resolves `sid` to its root session id on non-active server `key` by walking `parent` links
/// in `key`'s shared `ServerPeer` (up to 32 levels), falling back to `sid` when unknown.
pub(crate) fn peer_root_of(key: &ServerKey, sid: &str) -> String {
    let Some(peer) = crate::servers::runtime::peer(key) else {
        return sid.to_owned();
    };
    peer.with_data(|sessions, _, _| {
        let mut cur = sid;
        for _ in 0..32 {
            match sessions.iter().find(|s| s.id == cur).and_then(|s| s.parent.as_deref()) {
                Some(parent) if !parent.is_empty() => cur = parent,
                _ => break,
            }
        }
        cur.to_owned()
    })
    .unwrap_or_else(|| sid.to_owned())
}

/// Session `id` on a non-active connected server `key`, read from its shared `ServerPeer`
/// (falling back to a matching open tab's saved title/folder when its peer hasn't loaded it yet).
pub(crate) fn peer_session_value(lua: &Lua, app: &App, key: &ServerKey, id: &str) -> mlua::Result<Value> {
    if !crate::servers::runtime::signed_out(key)
        && let Some(peer) = crate::servers::runtime::peer(key)
        && let Some(Some((info, busy, msgs))) = peer.with_data(|sessions, running, transcripts| {
            sessions.iter().find(|s| s.id == id).map(|s| {
                (s.clone(), running.contains(&s.id), transcripts.get(&s.id).map(|t| t.messages.len()))
            })
        })
    {
        return peer_session_record(lua, key, &info, busy, msgs);
    }
    if let Some(tab) = app.tabs.iter().find(|t| !t.is_draft() && t.server == *key && t.id == id) {
        return other_server_session(lua, app, tab);
    }
    Ok(Value::Nil)
}

/// Appends known sessions of non-active server `key` (optionally filtered by `dir_filter`) to `list`.
pub(crate) fn push_peer_sessions(lua: &Lua, list: &Table, key: &ServerKey, dir_filter: Option<&str>) -> mlua::Result<()> {
    if crate::servers::runtime::signed_out(key) {
        return Ok(());
    }
    let Some(peer) = crate::servers::runtime::peer(key) else {
        return Ok(());
    };
    let rows: Vec<_> = peer
        .with_data(|sessions, running, transcripts| {
            sessions
                .iter()
                .filter(|s| dir_filter.is_none_or(|d| s.directory == d))
                .map(|s| {
                    let busy = running.contains(&s.id);
                    let msgs = transcripts.get(&s.id).map(|t| t.messages.len());
                    (s.clone(), busy, msgs)
                })
                .collect()
        })
        .unwrap_or_default();
    for (info, busy, msgs) in rows {
        list.raw_push(peer_session_record(lua, key, &info, busy, msgs)?)?;
    }
    Ok(())
}

/// Strips any embedded userinfo (username/password) from a server URL so credentials never leak.
/// Returns `None` if the URL fails strict parsing or uses an unexpected scheme.
fn sanitize_endpoint_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let mut parsed = url::Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        parsed.set_username("").ok();
        parsed.set_password(None).ok();
    }
    Some(parsed.as_str().trim_end_matches('/').to_owned())
}

/// `Servers:Endpoint(key?)`: returns `{ key, url, sameMachine }` without credentials, or nil.
pub(super) fn server_endpoint_value(lua: &Lua, app: &App, window: bool, key: Option<String>) -> mlua::Result<Value> {
    let target = match key.as_deref().filter(|s| !s.is_empty()) {
        Some(k) => resolve_server_key(k),
        None if window => crate::servers::runtime::active(app).clone(),
        None => ServerKey::sidecar(),
    };
    let own = crate::servers::runtime::own_server();
    let own_url = own.as_ref().map(|s| s.base.as_str());
    let live = live_server(app, &target);
    let reg = crate::servers::registry::list(app).into_iter().find(|e| e.key() == target);
    let raw_url = live
        .as_ref()
        .map(|s| s.base.as_str())
        .or_else(|| reg.as_ref().and_then(|e| e.conn.http()).map(|h| h.url.as_str()))
        .filter(|u| !u.is_empty());
    let Some(raw_url) = raw_url else {
        return Ok(Value::Nil);
    };
    // Fixtures have no live server; do not hand back a synthetic URL when sidecar isn't live.
    if target.is_sidecar() && live.is_none() && own.is_none() {
        return Ok(Value::Nil);
    }
    let Some(url) = sanitize_endpoint_url(raw_url) else {
        return Ok(Value::Nil);
    };
    let same_machine = target.is_sidecar()
        || reg.as_ref().is_some_and(|e| e.conn.local(own_url))
        || live.as_ref().is_some_and(|s| s.is_local());
    let key_str = server_id(&target);
    record(lua, 3, |e| {
        e.str(c"key", &key_str);
        e.str(c"url", &url);
        e.bool(c"sameMachine", same_machine);
    })
    .map(Value::Table)
}

/// Detailed session status for `Session.status`, distinguishing waiting-for-input from active work.
pub(super) fn session_status_for(
    app: &App,
    info: &opencode_kit::model::SessionInfo,
    busy: bool,
    has_error: bool,
) -> &'static str {
    let (mut has_perm, mut has_form) = if info.parent.is_none() {
        let (perm, form) = app.family_requests(&info.id);
        (perm.is_some(), form.is_some())
    } else {
        (false, false)
    };
    if !has_perm && !has_form {
        for (sid, req_id) in app.requests.iter() {
            if sid != &info.id && !app.descends(sid, &info.id) {
                continue;
            }
            let (is_form, required) = match app.pending.iter().find(|p| p.id() == req_id) {
                Some(opencode_kit::model::Pending::Form { .. }) => (true, false),
                Some(opencode_kit::model::Pending::Permission { required, .. }) => (false, *required),
                None => (!req_id.starts_with("per"), false),
            };
            if is_form {
                has_form = true;
            } else if !app.kernel.slots.get(&crate::permission::PERMISSION_SENT).busy(req_id)
                && (!app.auto_accepts(sid) || required)
            {
                has_perm = true;
            }
        }
    }
    if has_perm {
        "waiting-permission"
    } else if has_form {
        "waiting-question"
    } else if busy {
        "busy"
    } else if has_error || info.outcome.as_deref() == Some("failed") {
        "error"
    } else {
        "idle"
    }
}

fn peer_session_record(
    lua: &Lua,
    key: &ServerKey,
    info: &opencode_kit::model::SessionInfo,
    busy: bool,
    messages: Option<usize>,
) -> mlua::Result<Value> {
    let status = if busy {
        "busy"
    } else if info.outcome.as_deref() == Some("failed") {
        "error"
    } else {
        "idle"
    };
    let mut h = std::hash::DefaultHasher::new();
    (&info.title, &info.directory, info.updated, busy, status, messages, &info.model.provider, &info.model.id, &info.model.variant, &info.agent).hash(&mut h);
    let version = h.finish();
    snapshot(lua, &format!("session:{}:{}", server_id(key), info.id), version, || {
        record(lua, 16, |s| {
            s.str(c"id", &info.id);
            s.str(c"serverId", &server_id(key));
            s.str(c"directory", &info.directory);
            s.str(c"title", &info.title);
            s.opt_str(c"parentId", info.parent.as_deref());
            s.opt_str(c"projectId", (!info.project.is_empty() && info.project != "global").then_some(info.project.as_str()));
            s.opt_str(c"agent", (!info.agent.is_empty()).then_some(info.agent.as_str()));
            s.opt_str(c"variant", (!info.model.variant.is_empty() && info.model.variant != "default").then_some(info.model.variant.as_str()));
            s.bool(c"busy", busy);
            s.str(c"status", status);
            s.num(c"version", (version >> 11) as f64);
            s.num(c"cost", 0.0);
            if !info.model.id.is_empty() {
                s.str(c"providerId", &info.model.provider);
                s.str(c"modelId", &info.model.id);
            }
            s.num(c"created", info.created as f64);
            s.num(c"updated", info.updated as f64);
            if let Some(m) = messages {
                s.num(c"messages", m as f64);
            }
        })
        .map(Value::Table)
    })
}

/// Version stamp of server `key`'s known sessions (`Dep::PeerSessions`).
pub(crate) fn peer_sessions_version(app: &App, key: &ServerKey) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    let signed_out = crate::servers::runtime::signed_out(key);
    signed_out.hash(&mut h);
    if !signed_out {
        if *key == *crate::servers::runtime::active(app) {
            (
                rune::Tracked::id(&app.sessions),
                rune::Tracked::version(&app.sessions),
                rune::Tracked::version(&app.running),
            )
                .hash(&mut h);
        } else if let Some(peer) = crate::servers::runtime::peer(key) {
            peer.data_version().hash(&mut h);
        }
    }
    h.finish()
}

/// Version stamp of all connected servers' sessions (`Dep::AllSessions`).
pub(crate) fn all_sessions_version(app: &App) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    let active = crate::servers::runtime::active(app);
    active.hash(&mut h);
    (
        rune::Tracked::id(&app.sessions),
        rune::Tracked::version(&app.sessions),
        rune::Tracked::version(&app.running),
    )
        .hash(&mut h);
    for listed in crate::servers::runtime::listed() {
        if !listed.signed_out && listed.key != *active {
            listed.key.hash(&mut h);
            if let Some(peer) = crate::servers::runtime::peer(&listed.key) {
                peer.data_version().hash(&mut h);
            }
        }
    }
    h.finish()
}
