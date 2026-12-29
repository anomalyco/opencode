//! Multi-server helpers for `Sessions`, `Server`, `Servers`, `Theme`, and `Tabs` (contract 1.14):
//! resolving server keys, live clients, read-only peer session snapshots, root resolution, reactive
//! peer-session dependency stamps, plus the `Servers` and `Theme` service builders.

use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_kit::servers::ServerKey;
use opencode_plugin_runtime::bindings::{
    Encoded, TypedVal, TypedVec,
    services::{models as models_binding, servers as servers_binding, theme as theme_binding},
};
use opencode_plugin_spec as spec;
use opencode_ui::virtual_key::with_stack_key_parts;

use super::session::{other_server_session, server_id, session_value};
use super::{
    HostCtx, JsError, JsResult, Key, Val, arg_str, arg_val, lazy_signals, method, spec_half,
    with_app,
};
use crate::App;
use crate::plugin_host::cx::{self, Dep};
use crate::plugin_host::server_id_str;
use crate::plugin_host::vm::Vmx;
use crate::servers::runtime::same_peer_key;

fn hash_of(val: impl Hash) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    val.hash(&mut h);
    h.finish()
}

/// Resolves a plugin server key (`ServerInfo.key`, `"local"` for sidecar) into a `ServerKey`.
pub fn resolve_server_key(key: &str) -> ServerKey {
    if key == opencode_kit::servers::ServerScope::LOCAL {
        ServerKey::sidecar()
    } else {
        ServerKey::new(key)
    }
}

pub(crate) fn origin_matches_key(origin: &str, key: &ServerKey) -> bool {
    let norm = origin.trim_end_matches('/');
    if key.is_sidecar() {
        crate::servers::runtime::own_server().is_some_and(|s| s.base.trim_end_matches('/') == norm)
    } else {
        key.as_str().trim_end_matches('/') == norm
    }
}

pub(super) fn origin_server_key(origin: &str) -> ServerKey {
    if origin_matches_key(origin, &ServerKey::sidecar()) {
        ServerKey::sidecar()
    } else {
        resolve_server_key(origin.trim_end_matches('/'))
    }
}

/// Returns `None` when a remote plugin asks for a server other than its `origin`; otherwise
/// returns the resolved target key (`Some(None)` means the caller's active server).
pub(super) fn scoped_server_key(origin: Option<&str>, requested: Option<&str>) -> Option<Option<ServerKey>> {
    let Some(origin) = origin else { return Some(requested.map(resolve_server_key)); };
    let norm = origin.trim_end_matches('/');
    let is_own = origin_matches_key(norm, &ServerKey::sidecar());
    if requested.is_some_and(|r| r.trim_end_matches('/') != norm && !(is_own && matches!(r, opencode_kit::servers::ServerScope::LOCAL | ServerKey::SIDECAR))) {
        return None;
    }
    Some(Some(if is_own { ServerKey::sidecar() } else { resolve_server_key(norm) }))
}

pub(super) fn scoped_event_filter(origin: Option<&str>, options: Option<spec::ServerEventOptions>) -> JsResult<Option<String>> {
    let req = options.and_then(|o| o.server.filter(|s| !s.is_empty()).or_else(|| (o.all_servers == Some(true)).then(|| "*".to_owned())));
    let Some(origin) = origin else { return Ok(req); };
    if scoped_server_key(Some(origin), req.as_deref()).is_none() {
        return Err(super::JsError::runtime("Remote plugin cannot subscribe to events from another server"));
    }
    Ok(Some(if origin_matches_key(origin, &ServerKey::sidecar()) { opencode_kit::servers::ServerScope::LOCAL.to_owned() } else { origin.trim_end_matches('/').to_owned() }))
}

/// Whether `key` refers to `active`, accounting for remote `--server` URLs keyed as `sidecar`.
pub(super) fn is_active_server(key: &ServerKey, active: &ServerKey) -> bool {
    same_peer_key(key, active)
        || (active.is_sidecar()
            && crate::servers::runtime::own_server()
                .is_some_and(|s| s.base.trim_end_matches('/') == key.as_str().trim_end_matches('/')))
}

/// Returns a live `opencode_kit::client::Server` handle for `key` across all connected servers.
/// Listed, signed-in server keys outside `active`, deduplicating `wasm32` peer aliases.
pub(super) fn distinct_other_listed_keys(active: &ServerKey) -> Vec<ServerKey> {
    let mut out: Vec<ServerKey> = Vec::new();
    for listed in crate::servers::runtime::listed() {
        if listed.signed_out
            || same_peer_key(&listed.key, active)
            || out.iter().any(|k| same_peer_key(k, &listed.key))
        {
            continue;
        }
        out.push(listed.key);
    }
    out
}

pub(crate) fn live_server(app: &App, key: &ServerKey) -> Option<opencode_kit::client::Server> {
    if crate::servers::runtime::signed_out(key) {
        return None;
    }
    if same_peer_key(key, crate::servers::runtime::active(app))
        && let crate::Source::Live { server, .. } = &*app.source
    {
        return Some(server.clone());
    }
    if key.is_sidecar() {
        return crate::servers::runtime::own_server();
    }
    if !crate::servers::runtime::signed_out(&ServerKey::sidecar())
        && let Some(own) = crate::servers::runtime::own_server()
        && own.base.trim_end_matches('/') == key.as_str().trim_end_matches('/')
    {
        return Some(own);
    }
    let listed = crate::servers::runtime::listed();
    listed
        .iter()
        .find(|l| l.key == *key && !l.signed_out)
        .or_else(|| listed.iter().find(|l| same_peer_key(&l.key, key) && !l.signed_out))
        .map(|l| l.server.clone())
}

/// Resolves `sid` to its root session id on non-active server `key` by walking `parent` links
/// in `key`'s shared `ServerPeer` (up to 32 levels), falling back to `sid` when unknown.
pub(crate) fn peer_root_of(app: &App, key: &ServerKey, sid: &str) -> String {
    if same_peer_key(key, crate::servers::runtime::active(app)) {
        return app.root_of(sid).to_owned();
    }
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
pub(crate) fn peer_session_value(
    ctx: &mut HostCtx<'_>,
    app: &App,
    key: &ServerKey,
    id: &str,
) -> JsResult<TypedVal<Option<spec::Session>>> {
    if same_peer_key(key, crate::servers::runtime::active(app)) {
        return session_value(ctx, app, id);
    }
    if !crate::servers::runtime::signed_out(key)
        && let Some(peer) = crate::servers::runtime::peer(key)
    {
        let found = peer.with_data(|sessions, running, transcripts| {
            sessions.iter().find(|s| s.id == id).map(|s| {
                let msgs = transcripts.get(s.id.as_str()).map(|t| t.messages.len());
                peer_session_record(ctx, key, s, running.contains(s.id.as_str()), msgs)
            })
        });
        if let Some(Some(res)) = found {
            return res.map(TypedVal::some);
        }
    }
    if let Some(tab) = app.tabs.iter().find(|t| !t.is_draft() && same_peer_key(&t.server, key) && t.id == id) {
        return other_server_session(ctx, app, tab).map(TypedVal::some);
    }
    Ok(TypedVal::null())
}

/// Appends known sessions of non-active server `key` (optionally filtered by `dir_filter`) to `items`.
pub(crate) fn push_peer_sessions(
    ctx: &mut HostCtx<'_>,
    items: &mut TypedVec<spec::Session>,
    key: &ServerKey,
    dir_filter: Option<&str>,
) -> JsResult<()> {
    if crate::servers::runtime::signed_out(key) {
        return Ok(());
    }
    let Some(peer) = crate::servers::runtime::peer(key) else {
        return Ok(());
    };
    peer.with_data(|sessions, running, transcripts| {
        let count = match dir_filter {
            Some(dir) => sessions.iter().filter(|s| s.directory == dir).count(),
            None => sessions.len(),
        };
        items.reserve(count);
        for s in sessions.iter().filter(|s| dir_filter.is_none_or(|d| s.directory == d)) {
            let msgs = transcripts.get(s.id.as_str()).map(|t| t.messages.len());
            items.push(peer_session_record(ctx, key, s, running.contains(s.id.as_str()), msgs)?);
        }
        Ok(())
    })
    .unwrap_or(Ok(()))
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

/// `Servers.Endpoint(key?)`: returns `{ key, url, sameMachine }` without credentials, or `None`.
fn server_endpoint_record(app: &App, window: bool, key: Option<String>) -> Option<spec::ServerEndpointInfo> {
    let target = match key.as_deref().filter(|s| !s.is_empty()) {
        Some(k) => resolve_server_key(k),
        None if window => crate::servers::runtime::active(app).clone(),
        None => ServerKey::sidecar(),
    };
    let live = live_server(app, &target);
    if let Some(s) = live.as_ref().filter(|s| s.is_local() && !s.base.is_empty()) {
        return Some(spec::ServerEndpointInfo { key: server_id(&target), url: sanitize_endpoint_url(&s.base)?, same_machine: true });
    }
    let own = crate::servers::runtime::own_server();
    // Fixtures have no live server; do not hand back a synthetic URL when sidecar isn't live.
    if target.is_sidecar() && live.is_none() && own.is_none() { return None; }
    let own_url = own.as_ref().map(|s| s.base.as_str());
    let reg_list = crate::servers::registry::list(app);
    let reg = reg_list.iter().find(|e| e.key() == target).or_else(|| reg_list.iter().find(|e| same_peer_key(&e.key(), &target)));
    let raw_url = live
        .as_ref()
        .map(|s| s.base.as_str())
        .or_else(|| reg.as_ref().and_then(|e| e.conn.http()).map(|h| h.url.as_str()))
        .filter(|u| !u.is_empty())?;
    let url = sanitize_endpoint_url(raw_url)?;
    let same_machine = reg.as_ref().is_some_and(|e| e.conn.local(own_url))
        || live.as_ref().is_some_and(|s| s.is_local());
    Some(spec::ServerEndpointInfo { key: server_id(&target), url, same_machine })
}

fn health_record(health: Option<&opencode_servers::health::Health>) -> Option<spec::ServerHealth> {
    use opencode_servers::health::{Health, ProbeResult};
    let base = spec::ServerHealth { healthy: false, version: None, incompatible: None, checking: None };
    match health {
        Some(Health::Probe(ProbeResult::Healthy { version, .. })) => {
            Some(spec::ServerHealth { healthy: true, version: version.clone(), ..base })
        }
        Some(Health::Checking { managed: true }) => Some(spec::ServerHealth { checking: Some(true), ..base }),
        Some(Health::Probe(ProbeResult::Unreachable | ProbeResult::Unauthorized)) => Some(base),
        Some(Health::Incompatible) => Some(spec::ServerHealth { incompatible: Some(true), ..base }),
        _ => None,
    }
}

/// Detailed session status for `Session.status`, distinguishing waiting-for-input from active work.
pub(super) fn session_status_for(
    app: &App,
    info: &opencode_kit::model::SessionInfo,
    busy: bool,
    has_error: bool,
) -> &'static str {
    let requests = &*app.requests;
    if !requests.is_empty() {
        let mut has_form = false;
        if info.parent.is_none() {
            let (perm, form) = app.family_requests(&info.id);
            if perm.is_some() { return "waiting-permission"; }
            has_form = form.is_some();
        }
        if !has_form {
            let (mut pending_slice, mut pending_by_id) = (None, None);
            for (sid, req_id) in requests {
                if sid != &info.id && !app.descends(sid, &info.id) {
                    continue;
                }
                let pending = *pending_slice.get_or_insert_with(|| app.pending.as_slice());
                let (is_form, required) =
                    super::watch::classify_pending(pending, requests.len(), req_id, &mut pending_by_id);
                if is_form {
                    has_form = true;
                } else {
                    let sent = app.kernel.slots.get(&crate::permission::PERMISSION_SENT).for_server(app.checkout.active_untracked());
                    if !sent.busy(req_id) && (!app.auto_accepts(sid) || required || sent.failed(req_id)) {
                        return "waiting-permission";
                    }
                }
            }
        }
        if has_form { return "waiting-question"; }
    }
    if busy {
        "busy"
    } else if has_error || info.outcome_str() == Some("failed") {
        "error"
    } else {
        "idle"
    }
}

fn peer_session_record(
    ctx: &mut HostCtx<'_>,
    key: &ServerKey,
    info: &opencode_kit::model::SessionInfo,
    busy: bool,
    messages: Option<usize>,
) -> JsResult<TypedVal<spec::Session>> {
    let status = if busy {
        spec::SessionStatus::Busy
    } else if info.outcome_str() == Some("failed") {
        spec::SessionStatus::Error
    } else {
        spec::SessionStatus::Idle
    };
    let model = info.model.as_deref();
    let version = hash_of((
        &info.title,
        &info.directory,
        info.updated,
        busy,
        status.as_str(),
        messages,
        model.map_or("", |m| m.provider.as_str()),
        model.map_or("", |m| m.id.as_str()),
        model.map_or("", |m| m.variant.as_str()),
        &info.agent,
    ));
    let srv = server_id_str(key);
    with_stack_key_parts(&["session:", srv, ":", info.id.as_str()], |slot| {
        TypedVal::snapshot(ctx, slot, version, || {
            let has_model = model.is_some_and(|m| !m.id.is_empty());
            Ok(spec::Session {
                id: info.id.to_string(),
                server_id: srv.to_owned(),
                directory: info.directory.clone(),
                title: info.title.to_string(),
                parent_id: info.parent.as_deref().map(str::to_owned),
                project_id: (!info.project.is_empty() && info.project != "global")
                    .then(|| info.project.as_str().to_owned()),
                agent: (!info.agent.is_empty()).then(|| info.agent.as_str().to_owned()),
                variant: model.and_then(|m| (!m.variant.is_empty() && m.variant != "default").then(|| m.variant.clone())),
                busy,
                version: (version >> 11) as i64,
                provider_id: has_model.then(|| model.map(|m| m.provider.clone()).unwrap_or_default()),
                model_id: has_model.then(|| model.map(|m| m.id.clone()).unwrap_or_default()),
                created: Some(info.created as f64),
                updated: Some(info.updated as f64),
                messages: messages.map(|m| m as i64),
                status: Some(status),
                ..Default::default()
            })
        })
    })
}

fn tracked_session_base_version(app: &App) -> (u64, u64, u64) {
    (
        rune::Tracked::id(&app.sessions),
        rune::Tracked::version(&app.sessions),
        rune::Tracked::version(&app.running),
    )
}

/// Version stamp of server `key`'s known sessions (`Dep::PeerSessions`).
pub(crate) fn peer_sessions_version(app: &App, key: &ServerKey) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    let signed_out = crate::servers::runtime::signed_out(key);
    signed_out.hash(&mut h);
    if !signed_out {
        if same_peer_key(key, crate::servers::runtime::active(app)) {
            tracked_session_base_version(app).hash(&mut h);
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
    (active, tracked_session_base_version(app)).hash(&mut h);
    for key in distinct_other_listed_keys(active) {
        key.hash(&mut h);
        if let Some(peer) = crate::servers::runtime::peer(&key) {
            peer.data_version().hash(&mut h);
        }
    }
    h.finish()
}

struct ServersHost {
    window: bool,
    half: Rc<crate::plugin_host::plugin::Half>,
}

impl servers_binding::Service for ServersHost {
    fn list(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Vec<spec::ServerInfo>>> {
        cx::read(Dep::Server);
        cx::read(Dep::Servers);
        with_app("Servers.List", |app| {
            use crate::settings::pages::servers::inventory::{self, Kind};
            let active = crate::servers::runtime::active(app).clone();
            let own = crate::servers::runtime::own_server().map(|s| s.base);
            type ListedServer =
                (String, String, Option<String>, &'static str, bool, bool, Option<String>);
            let origin = self.half.server.as_deref();
            let listed: Vec<ListedServer> = inventory::list(app)
                .into_iter()
                .filter(|x| !matches!(&x.kind, Kind::Plugin(rec) if !rec.listed))
                .filter(|x| origin.is_none_or(|o| origin_matches_key(o, &x.key)))
                .map(|x| {
                    let state = match &x.kind {
                        Kind::Plugin(rec) => rec.state_name,
                        _ => "ready",
                    };
                    let label = match &x.kind {
                        Kind::Plugin(rec) if !rec.label.is_empty() => Some(rec.label.clone()),
                        _ => None,
                    };
                    let local = x.connection.as_ref().is_some_and(|c| c.local(own.as_deref()));
                    let version = opencode_servers::health::version(x.health.as_ref()).map(str::to_owned);
                    (server_id(&x.key), x.name.clone(), label, state, local, self.window && x.key == active, version)
                })
                .collect();
            TypedVal::snapshot(ctx, "servers", hash_of(&listed), || {
                Ok(listed
                    .into_iter()
                    .map(|(key, name, label, state, is_local, current, version)| spec::ServerInfo {
                        key,
                        name,
                        label,
                        state: spec::ServerState::parse(state).unwrap_or(spec::ServerState::Stopped),
                        is_local,
                        current,
                        version,
                    })
                    .collect())
            })
            .map(Encoded::Ready)
        })
    }

    fn current(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Option<String>> {
        cx::read(Dep::Server);
        let origin = self.half.server.as_deref();
        with_app("Servers.Current", |app| {
            let active = crate::servers::runtime::active(app);
            Ok((self.window && origin.is_none_or(|o| origin_matches_key(o, active))).then(|| server_id(active)))
        })
    }

    fn health(&self, _ctx: &mut HostCtx<'_>, key: String) -> JsResult<Encoded<Option<spec::ServerHealth>>> {
        cx::read(Dep::Servers);
        let Some(Some(key)) = scoped_server_key(self.half.server.as_deref(), Some(key.as_str())) else { return Ok(None.into()); };
        Ok(health_record(crate::servers::health::get(&key).as_ref()).into())
    }

    fn connect(&self, _ctx: &mut HostCtx<'_>, key: String) -> JsResult<()> {
        self.half.require(spec::Capability::Servers, "Servers.Connect")?;
        let Some(Some(target)) = scoped_server_key(self.half.server.as_deref(), Some(key.as_str())) else {
            return Err(super::JsError::runtime("Remote plugin cannot target another server"));
        };
        cx::ask(&self.half.id, cx::Request::ConnectServer(target.as_str().to_owned()));
        Ok(())
    }

    fn endpoint(&self, _ctx: &mut HostCtx<'_>, key: Option<String>) -> JsResult<Encoded<Option<spec::ServerEndpointInfo>>> {
        cx::read(Dep::Server);
        cx::read(Dep::Servers);
        let Some(target) = scoped_server_key(self.half.server.as_deref(), key.as_deref().filter(|k| !k.is_empty())) else { return Ok(None.into()); };
        let scoped = target.map(|k| k.as_str().to_owned());
        with_app("Servers.Endpoint", |app| Ok(server_endpoint_record(app, self.window, scoped).into()))
    }
}

/// Builds the `Servers` service object (`List`, `Current`, `Health`, `Connect`, `Endpoint`, `Changed`).
pub(super) fn build_servers(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    let window = vmx.half.kind == crate::plugin_host::plugin::Kind::Window;
    servers_binding::register(
        ctx,
        obj,
        spec_half(vmx.half.kind),
        Rc::new(ServersHost { window, half: vmx.half.clone() }),
    )?;
    lazy_signals(ctx, vmx, obj, servers_binding::SERVICE, servers_binding::SIGNALS)
}

struct ThemeHost;

impl theme_binding::Service for ThemeHost {
    fn current(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<spec::ThemeInfo>> {
        let dark = with_app("Theme.Current", |app| Ok(app.plugins.dark.get()))?;
        let index = crate::palette::pal(dark).theme;
        // Skip initializing the bundled themes catalog when painting unmodified default `oc-2`.
        if index == 0 && session_view::themes::generation() == 0 {
            let ver = hash_of((index, dark, Some((session_view::themes::DEFAULT, "OpenCode"))));
            return TypedVal::snapshot(ctx, "theme", ver, || {
                Ok(spec::ThemeInfo {
                    id: session_view::themes::DEFAULT.to_owned(),
                    name: "OpenCode".to_owned(),
                    scheme: if dark { spec::ColorScheme::Dark } else { spec::ColorScheme::Light },
                })
            })
            .map(Encoded::Ready);
        }
        let themes = session_view::themes::all();
        let theme = themes.get(index);
        let ver = hash_of((index, dark, theme.map(|t| (&t.id, &t.name))));
        TypedVal::snapshot(ctx, "theme", ver, || {
            Ok(spec::ThemeInfo {
                id: theme.map(|t| t.id.as_str().to_owned()).unwrap_or_default(),
                name: theme.map(|t| t.name.as_str().to_owned()).unwrap_or_default(),
                scheme: if dark { spec::ColorScheme::Dark } else { spec::ColorScheme::Light },
            })
        })
        .map(Encoded::Ready)
    }

    fn is_dark(&self, _ctx: &mut HostCtx<'_>) -> JsResult<bool> {
        with_app("Theme.IsDark", |app| Ok(app.plugins.dark.get()))
    }

    fn resolve(&self, _ctx: &mut HostCtx<'_>, color: String) -> JsResult<Encoded<String>> {
        let dark = with_app("Theme.Resolve", |app| Ok(app.plugins.dark.get()))?;
        let c = if color.starts_with('#') {
            match spec::ColorSpec::parse(&color) {
                Some(spec::ColorSpec::Rgba(rgba)) => {
                    Some(opencode_plugin_runtime::theme::srgb_rgba8(rgba))
                }
                _ => None,
            }
        } else {
            crate::plugin_host::vm::palette(&color, dark)
        };
        Ok(c.unwrap_or(rune::Color::TRANSPARENT).hex().into())
    }

    fn scheme(&self, _ctx: &mut HostCtx<'_>) -> JsResult<spec::ThemeScheme> {
        with_app("Theme.Scheme", |app| {
            Ok(match app.settings.scheme {
                crate::settings::Scheme::Light => spec::ThemeScheme::Light,
                crate::settings::Scheme::Dark => spec::ThemeScheme::Dark,
                crate::settings::Scheme::System => spec::ThemeScheme::System,
            })
        })
    }

    fn set_scheme(&self, _ctx: &mut HostCtx<'_>, scheme: spec::ThemeScheme) -> JsResult<()> {
        let next = match scheme {
            spec::ThemeScheme::Light => crate::settings::Scheme::Light,
            spec::ThemeScheme::Dark => crate::settings::Scheme::Dark,
            spec::ThemeScheme::System => crate::settings::Scheme::System,
        };
        with_app("Theme.SetScheme", |app| {
            app.later(Box::new(move |s: &mut App, tx: &mut rune::Tx| {
                tx.instant();
                s.set_scheme(next, tx);
            }));
            Ok(())
        })
    }
}

/// Builds the `Theme` service object (`Current`, `IsDark`, `Resolve`, `Font`, `Changed`).
pub(super) fn build_theme(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    theme_binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(ThemeHost))?;
    // Handwritten opt-out (`rust: false`): falls back to `"Inter"` for any non-`"mono"` string.
    method(ctx, obj, theme_binding::KEY_FONT.as_str(), |ctx, args| {
        let family = arg_str(ctx, args, 0)?;
        Ok(ctx.new_str(if family == "mono" { "OpenMono" } else { "Inter" }))
    });
    lazy_signals(ctx, vmx, obj, theme_binding::SERVICE, theme_binding::SIGNALS)
}

type ModelsVersionCache = (ServerKey, (u64, u64), (u64, u64), (u64, u64), u64);

thread_local! {
    static MODELS_VERSION: std::cell::RefCell<Option<ModelsVersionCache>> = const { std::cell::RefCell::new(None) };
}

/// The version of the model catalog and its visibility (`Models.Changed`, `Dep::Models`).
pub fn models_version(app: &App) -> u64 {
    let catalog = &app.composer_ext.pickers.catalog;
    let visibility = app.composer_ext.pickers.model_visibility_stamp();
    let p = &**catalog;
    let cat_stamp = (rune::Tracked::id(catalog), rune::Tracked::version(catalog));
    let prov_stamp = app.catalogs_stamp();
    let server = crate::servers::runtime::active(app);
    if let Some(ver) = MODELS_VERSION.with_borrow(|c| {
        c.as_ref()
            .filter(|(s, cs, ps, vs, _)| s == server && *cs == cat_stamp && *ps == prov_stamp && *vs == visibility)
            .map(|(_, _, _, _, v)| *v)
    }) {
        return ver;
    }
    let mut h = std::hash::DefaultHasher::new();
    (p.models.len(), p.limits.len(), p.paid.len(), p.providers.len(), &app.composer_ext.pickers.prefs.user).hash(&mut h);
    for m in &p.models {
        (m.provider(), m.id(), &m.name, m.free(), m.hidden(), m.is_speed()).hash(&mut h);
    }
    if let Some(infos) = app.provider_infos(None) {
        infos.len().hash(&mut h);
        for info in infos {
            (&info.id, &info.integration).hash(&mut h);
        }
    }
    let ver = h.finish();
    MODELS_VERSION.with_borrow_mut(|c| *c = Some((server.clone(), cat_stamp, prov_stamp, visibility, ver)));
    ver
}

fn model_version_with_key(app: &App, provider: &str, model: &str, key: &str) -> u64 {
    let p = &app.composer_ext.pickers.catalog;
    hash_of((
        p.models.find_first_ref(provider, model).map(|m| &m.name),
        p.providers.get(provider),
        p.limits.get(key),
        p.paid.contains(key),
    ))
}

/// What a model's record reads now, as a number.
pub fn model_version(app: &App, provider: &str, model: &str) -> u64 {
    with_stack_key_parts(&[provider, ":", model], |key| model_version_with_key(app, provider, model, key))
}

struct ModelsHost(Option<std::sync::Arc<str>>);

impl models_binding::Service for ModelsHost {
    fn get(
        &self,
        ctx: &mut HostCtx<'_>,
        provider_id: String,
        model_id: String,
    ) -> JsResult<Encoded<spec::ModelInfo>> {
        super::require_active_server(self.0.as_deref(), "Models.Get")?;
        let m = with_app("Models.Get", |app| {
            let p = &app.composer_ext.pickers.catalog;
            let has_provider = p.models.has_provider(&provider_id);
            let srv = server_id_str(crate::servers::runtime::active(app));
            // Each server has its own catalog.
            with_stack_key_parts(
                &["model:", srv, ":", provider_id.as_str(), ":", model_id.as_str()],
                |slot| {
                    let key = &slot["model:".len() + srv.len() + 1..];
                    let ver = hash_of((model_version_with_key(app, &provider_id, &model_id, key), has_provider));
                    TypedVal::snapshot(ctx, slot, ver, || {
                        let listed = p.models.find_first_ref(&provider_id, &model_id);
                        let provider_name = p.providers.get(&provider_id).cloned().or_else(|| {
                            has_provider.then(|| provider_id.clone())
                        });
                        Ok(spec::ModelInfo {
                            provider_name,
                            model_name: listed.map(|m| m.name.to_string()),
                            context_limit: p.limits.get(key).map(|&l| l as i64),
                            output_limit: None,
                            paid: Some(p.paid.contains(key)),
                        })
                    })
                },
            )
        })?;
        cx::read(Dep::Model(provider_id, model_id));
        Ok(m.into())
    }

    fn list(&self, _ctx: &mut HostCtx<'_>, visible_only: Option<bool>) -> JsResult<Encoded<Vec<spec::ModelEntry>>> {
        // Encode directly instead of rooting a per-server `TypedVal::snapshot("models:<srv>")`
        // array in the VM heap; callers (`plugins/usage`) scan transiently and drop the list.
        let list = with_app("Models.List", |app| {
            if !super::origin_matches_app(self.0.as_deref(), app) { return Ok(Vec::new()); }
            let pickers = &app.composer_ext.pickers;
            let p = &pickers.catalog;
            let infos = app.provider_infos(None).unwrap_or_default();
            let integrations: rustc_hash::FxHashMap<&str, &str> = infos
                .iter()
                .filter_map(|i| Some((i.id.as_str(), i.integration.as_deref()?)))
                .collect();
            Ok(p.models.iter().filter(|m| visible_only != Some(true) || (!m.is_speed() && pickers.visible(m)))
                .map(|m| spec::ModelEntry {
                    provider_id: m.provider().to_owned(),
                    model_id: m.id().to_owned(),
                    name: m.name.to_string(),
                    provider_name: p.providers.get(m.provider()).cloned(),
                    integration: integrations.get(m.provider()).map(|s| (*s).to_owned()),
                    free: m.free(),
                    paid: p.paid.contains(&m.key),
                })
                .collect())
        })?;
        cx::read(Dep::Models);
        Ok(Encoded::Value(list))
    }
}

pub(super) fn build_models(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    let window = vmx.half.kind == crate::plugin_host::plugin::Kind::Window;
    models_binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(ModelsHost(vmx.half.server.clone())))?;
    let v = vmx.clone();
    method(ctx, obj, models_binding::KEY_SET_BADGES.as_str(), move |ctx, args| {
        const KEY_PROV: Key = Key::new("providerId");
        const KEY_MOD: Key = Key::new("modelId");
        const KEY_LBL: Key = Key::new("label");
        const KEY_CRIT: Key = Key::new("critical");
        const KEY_LEFT: Key = Key::new("left");
        if !window {
            return Err(JsError::runtime("Models.SetBadges is only available in the window half"));
        }
        super::require_active_server(v.half.server.as_deref(), "Models.SetBadges")?;
        let badges = arg_val(args, 0);
        let len = ctx
            .array_len(badges)
            .ok_or_else(|| JsError::type_error("Models.SetBadges expects an array"))?;
        let req_str = |ctx: &HostCtx<'_>, item: Val, key: Key, field: &str| {
            ctx.obj_get(item, key)
                .and_then(|x| ctx.as_str(x))
                .ok_or_else(|| JsError::type_error(format!("Models.SetBadges: missing {field}")))
        };
        let mut map = std::collections::HashMap::new();
        for i in 0..len {
            let item = ctx.array_get(badges, i).unwrap_or(Val::UNDEFINED);
            if !ctx.is_object(item) {
                continue;
            }
            let provider = req_str(ctx, item, KEY_PROV, "providerId")?;
            let model = req_str(ctx, item, KEY_MOD, "modelId")?;
            let label = req_str(ctx, item, KEY_LBL, "label")?;
            let critical = ctx.obj_get(item, KEY_CRIT).and_then(Val::as_bool).unwrap_or(false);
            let left = ctx.obj_get_f64(item, KEY_LEFT);
            if !provider.is_empty() && !model.is_empty() && !label.is_empty() {
                map.insert(format!("{provider}:{model}"), (label, critical, left));
            }
        }
        cx::ask(&v.half.id, cx::Request::SetModelBadges { vm: v.vm.get(), badges: map });
        Ok(Val::UNDEFINED)
    });
    // Handwritten opt-out (`rust: false`): floors fractional `resetsAt` floats, checks window half
    // before decoding, and preserves legacy `"Models.SetGoUsage..."` error messages.
    let v = vmx.clone();
    method(ctx, obj, models_binding::KEY_SET_GO_USAGE.as_str(), move |ctx, args| {
        const KEY_ROLLING: Key = Key::new("rolling");
        const KEY_WEEKLY: Key = Key::new("weekly");
        const KEY_MONTHLY: Key = Key::new("monthly");
        const KEY_PERCENT: Key = Key::new("percent");
        const KEY_LIMITED: Key = Key::new("limited");
        const KEY_RESETS_AT: Key = Key::new("resetsAt");
        if !window {
            return Err(JsError::runtime("Models.SetGoUsage is only available in the window half"));
        }
        super::require_active_server(v.half.server.as_deref(), "Models.SetGoUsage")?;
        let go_val = arg_val(args, 0);
        let parsed = if go_val.is_nullish() {
            None
        } else {
            if !ctx.is_object(go_val) {
                return Err(JsError::type_error("Models.SetGoUsage expects an object or null"));
            }
            let window_of = |key: Key, name: &str| -> JsResult<opencode_pickers::GoWindow> {
                let w = ctx
                    .obj_get(go_val, key)
                    .filter(|v| ctx.is_object(*v))
                    .ok_or_else(|| JsError::type_error(format!("Models.SetGoUsage: missing {name}")))?;
                let miss = |field: &str| JsError::type_error(format!("Models.SetGoUsage.{name}: missing {field}"));
                let percent = ctx.obj_get_f64(w, KEY_PERCENT).ok_or_else(|| miss("percent"))?;
                let limited = ctx.obj_get(w, KEY_LIMITED).and_then(Val::as_bool).ok_or_else(|| miss("limited"))?;
                let resets_at = ctx.obj_get_f64(w, KEY_RESETS_AT).ok_or_else(|| miss("resetsAt"))?.floor() as i64;
                Ok(opencode_pickers::GoWindow { percent, limited, resets_at })
            };
            Some(opencode_pickers::GoUsage {
                rolling: window_of(KEY_ROLLING, "rolling")?,
                weekly: window_of(KEY_WEEKLY, "weekly")?,
                monthly: window_of(KEY_MONTHLY, "monthly")?,
            })
        };
        cx::ask(&v.half.id, cx::Request::SetGoUsage { vm: v.vm.get(), go: parsed });
        Ok(Val::UNDEFINED)
    });
    lazy_signals(ctx, vmx, obj, models_binding::SERVICE, models_binding::SIGNALS)
}
