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

use super::session::{other_server_session, server_id};
use super::{
    HostCtx, JsError, JsResult, Key, Val, arg_str, arg_val, lazy_signals, method, spec_half,
    with_app,
};
use crate::App;
use crate::plugin_host::cx::{self, Dep};
use crate::plugin_host::vm::Vmx;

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
pub(crate) fn peer_session_value(
    ctx: &mut HostCtx<'_>,
    app: &App,
    key: &ServerKey,
    id: &str,
) -> JsResult<TypedVal<Option<spec::Session>>> {
    if !crate::servers::runtime::signed_out(key)
        && let Some(peer) = crate::servers::runtime::peer(key)
        && let Some(Some((info, busy, msgs))) = peer.with_data(|sessions, running, transcripts| {
            sessions.iter().find(|s| s.id == id).map(|s| {
                (s.clone(), running.contains(s.id.as_str()), transcripts.get(s.id.as_str()).map(|t| t.messages.len()))
            })
        })
    {
        return peer_session_record(ctx, key, &info, busy, msgs).map(TypedVal::some);
    }
    if let Some(tab) = app.tabs.iter().find(|t| !t.is_draft() && t.server == *key && t.id == id) {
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
    let rows: Vec<_> = peer
        .with_data(|sessions, running, transcripts| {
            sessions
                .iter()
                .filter(|s| dir_filter.is_none_or(|d| s.directory == d))
                .map(|s| {
                    let busy = running.contains(s.id.as_str());
                    let msgs = transcripts.get(s.id.as_str()).map(|t| t.messages.len());
                    (s.clone(), busy, msgs)
                })
                .collect()
        })
        .unwrap_or_default();
    items.reserve(rows.len());
    for (info, busy, msgs) in rows {
        items.push(peer_session_record(ctx, key, &info, busy, msgs)?);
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

/// `Servers.Endpoint(key?)`: returns `{ key, url, sameMachine }` without credentials, or `None`.
fn server_endpoint_record(
    app: &App,
    window: bool,
    key: Option<String>,
) -> Option<spec::ServerEndpointInfo> {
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
        .filter(|u| !u.is_empty())?;
    // Fixtures have no live server; do not hand back a synthetic URL when sidecar isn't live.
    if target.is_sidecar() && live.is_none() && own.is_none() {
        return None;
    }
    let url = sanitize_endpoint_url(raw_url)?;
    let same_machine = target.is_sidecar()
        || reg.as_ref().is_some_and(|e| e.conn.local(own_url))
        || live.as_ref().is_some_and(|s| s.is_local());
    Some(spec::ServerEndpointInfo { key: server_id(&target), url, same_machine })
}

fn health_record(health: Option<&opencode_servers::health::Health>) -> Option<spec::ServerHealth> {
    use opencode_servers::health::{Health, ProbeResult};
    match health {
        Some(Health::Probe(ProbeResult::Healthy { version, .. })) => Some(spec::ServerHealth {
            healthy: true,
            version: version.clone(),
            incompatible: None,
            checking: None,
        }),
        Some(Health::Checking { managed: true }) => Some(spec::ServerHealth {
            healthy: false,
            version: None,
            incompatible: None,
            checking: Some(true),
        }),
        Some(Health::Probe(ProbeResult::Unreachable | ProbeResult::Unauthorized)) => {
            Some(spec::ServerHealth {
                healthy: false,
                version: None,
                incompatible: None,
                checking: None,
            })
        }
        Some(Health::Incompatible) => Some(spec::ServerHealth {
            healthy: false,
            version: None,
            incompatible: Some(true),
            checking: None,
        }),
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
    let mut h = std::hash::DefaultHasher::new();
    (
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
    )
        .hash(&mut h);
    let version = h.finish();
    TypedVal::snapshot(ctx, &format!("session:{}:{}", server_id(key), info.id), version, || {
        let has_model = model.is_some_and(|m| !m.id.is_empty());
        Ok(spec::Session {
            id: info.id.to_string(),
            server_id: server_id(key),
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

struct ServersHost {
    window: bool,
    plugin: Rc<str>,
}

impl servers_binding::Service for ServersHost {
    fn list(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Vec<spec::ServerInfo>>> {
        cx::read(Dep::Server);
        cx::read(Dep::Servers);
        with_app("Servers.List", |app| {
            let active = crate::servers::runtime::active(app).clone();
            let own = crate::servers::runtime::own_server().map(|s| s.base);
            type ListedServer =
                (String, String, Option<String>, &'static str, bool, bool, Option<String>);
            let listed: Vec<ListedServer> =
                crate::settings::pages::servers::inventory::list(app)
                    .into_iter()
                    .filter(|x| {
                        !matches!(
                            &x.kind,
                            crate::settings::pages::servers::inventory::Kind::Plugin(rec) if !rec.listed
                        )
                    })
                    .map(|x| {
                        use crate::settings::pages::servers::inventory::Kind;
                        let state = match &x.kind {
                            Kind::Plugin(rec) => rec.state_name,
                            _ => "ready",
                        };
                        let label = match &x.kind {
                            Kind::Plugin(rec) if !rec.label.is_empty() => Some(rec.label.clone()),
                            _ => None,
                        };
                        let local = x.key.is_sidecar()
                            || x.connection.as_ref().is_some_and(|c| c.local(own.as_deref()));
                        let version = opencode_servers::health::version(x.health.as_ref())
                            .map(str::to_owned);
                        (
                            server_id(&x.key),
                            x.name.clone(),
                            label,
                            state,
                            local,
                            self.window && x.key == active,
                            version,
                        )
                    })
                    .collect();
            let mut h = std::hash::DefaultHasher::new();
            listed.hash(&mut h);
            TypedVal::snapshot(ctx, "servers", h.finish(), || {
                let entries: Vec<spec::ServerInfo> = listed
                    .into_iter()
                    .map(|(key, name, label, state, is_local, current, version)| spec::ServerInfo {
                        key,
                        name,
                        label,
                        state: spec::ServerState::parse(state)
                            .unwrap_or(spec::ServerState::Stopped),
                        is_local,
                        current,
                        version,
                    })
                    .collect();
                Ok(entries)
            })
            .map(Encoded::Ready)
        })
    }

    fn current(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Option<String>> {
        cx::read(Dep::Server);
        with_app("Servers.Current", |app| {
            Ok(self.window.then(|| server_id(crate::servers::runtime::active(app))))
        })
    }

    fn health(
        &self,
        _ctx: &mut HostCtx<'_>,
        key: String,
    ) -> JsResult<Encoded<Option<spec::ServerHealth>>> {
        cx::read(Dep::Servers);
        let key = resolve_server_key(&key);
        Ok(health_record(crate::servers::health::get(&key).as_ref()).into())
    }

    fn connect(&self, _ctx: &mut HostCtx<'_>, key: String) -> JsResult<()> {
        cx::ask(&self.plugin, cx::Request::RunCommand { id: format!("server:{key}"), input: None });
        Ok(())
    }

    fn endpoint(
        &self,
        _ctx: &mut HostCtx<'_>,
        key: Option<String>,
    ) -> JsResult<Encoded<Option<spec::ServerEndpointInfo>>> {
        cx::read(Dep::Server);
        cx::read(Dep::Servers);
        with_app("Servers.Endpoint", |app| Ok(server_endpoint_record(app, self.window, key).into()))
    }
}

/// Builds the `Servers` service object (`List`, `Current`, `Health`, `Connect`, `Endpoint`, `Changed`).
pub(super) fn build_servers(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    let window = vmx.half.kind == crate::plugin_host::plugin::Kind::Window;
    servers_binding::register(
        ctx,
        obj,
        spec_half(vmx.half.kind),
        Rc::new(ServersHost { window, plugin: vmx.half.id.clone() }),
    )?;
    lazy_signals(ctx, vmx, obj, servers_binding::SERVICE, servers_binding::SIGNALS)
}

struct ThemeHost;

impl theme_binding::Service for ThemeHost {
    fn current(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<spec::ThemeInfo>> {
        let dark = with_app("Theme.Current", |app| Ok(app.plugins.dark.get()))?;
        let index = crate::palette::pal(dark).theme;
        let themes = session_view::themes::all();
        let theme = themes.get(index);
        let mut h = std::hash::DefaultHasher::new();
        (index, dark, theme.map(|t| (&t.id, &t.name))).hash(&mut h);
        TypedVal::snapshot(ctx, "theme", h.finish(), || {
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
}

/// Builds the `Theme` service object (`Current`, `IsDark`, `Resolve`, `Font`, `Changed`).
pub(super) fn build_theme(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    theme_binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(ThemeHost))?;
    method(ctx, obj, theme_binding::KEY_RESOLVE.as_str(), |ctx, args| {
        let color = arg_str(ctx, args, 0)?;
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
        let c = c.unwrap_or(rune::Color::TRANSPARENT);
        Ok(ctx.new_str(&c.hex()))
    });
    // Handwritten opt-out (`rust: false`): falls back to `"Inter"` for any non-`"mono"` string.
    method(ctx, obj, theme_binding::KEY_FONT.as_str(), |ctx, args| {
        let family = arg_str(ctx, args, 0)?;
        Ok(ctx.new_str(if family == "mono" { "OpenMono" } else { "Inter" }))
    });
    lazy_signals(ctx, vmx, obj, theme_binding::SERVICE, theme_binding::SIGNALS)
}
type ModelsVersionCache = (opencode_kit::servers::ServerKey, (u64, u64), (u64, u64), u64);

thread_local! {
    static MODELS_VERSION: std::cell::RefCell<Option<ModelsVersionCache>> = const { std::cell::RefCell::new(None) };
}

/// What the full model and provider catalog reads now, as a number (`Models.Changed`, `Dep::Models`).
pub fn models_version(app: &App) -> u64 {
    let catalog = &app.composer_ext.pickers.catalog;
    // Register `Tracked` subscriptions on both catalog cells even on cache hit (`Dep::Models`).
    let p = &**catalog;
    let cat_stamp = (rune::Tracked::id(catalog), rune::Tracked::version(catalog));
    let prov_stamp = app.catalogs_stamp();
    let server = crate::servers::runtime::active(app);
    if let Some(ver) = MODELS_VERSION.with_borrow(|c| {
        c.as_ref()
            .filter(|(s, cs, ps, _)| s == server && *cs == cat_stamp && *ps == prov_stamp)
            .map(|(_, _, _, v)| *v)
    }) {
        return ver;
    }
    let mut h = std::hash::DefaultHasher::new();
    (p.models.len(), p.limits.len(), p.paid.len(), p.providers.len()).hash(&mut h);
    for m in &p.models {
        (&m.provider, &m.id, &m.name, m.free).hash(&mut h);
    }
    if let Some(infos) = app.provider_infos(None) {
        infos.len().hash(&mut h);
        for info in infos {
            (&info.id, &info.integration).hash(&mut h);
        }
    }
    let ver = h.finish();
    MODELS_VERSION.with_borrow_mut(|c| *c = Some((server.clone(), cat_stamp, prov_stamp, ver)));
    ver
}

/// What a model's record reads now, as a number.
pub fn model_version(app: &App, provider: &str, model: &str) -> u64 {
    let p = &app.composer_ext.pickers.catalog;
    let key = format!("{provider}:{model}");
    let mut h = std::hash::DefaultHasher::new();
    (
        p.models.iter().find(|m| m.provider == provider && m.id == model).map(|m| &m.name),
        p.providers.get(provider),
        p.limits.get(&key),
        p.paid.contains(&key),
    )
        .hash(&mut h);
    h.finish()
}

struct ModelsHost;

impl models_binding::Service for ModelsHost {

    fn get(
        &self,
        ctx: &mut HostCtx<'_>,
        provider_id: String,
        model_id: String,
    ) -> JsResult<Encoded<spec::ModelInfo>> {
        let m = with_app("Models.Get", |app| {
            let key = format!("{provider_id}:{model_id}");
            let mut h = std::hash::DefaultHasher::new();
            (
                model_version(app, &provider_id, &model_id),
                app.composer_ext.pickers.catalog.models.iter().any(|m| m.provider == provider_id),
            )
                .hash(&mut h);
            // Each server has its own catalog.
            TypedVal::snapshot(
                ctx,
                &format!("model:{}:{key}", server_id(crate::servers::runtime::active(app))),
                h.finish(),
                || {
                    let p = &app.composer_ext.pickers.catalog;
                    let listed =
                        p.models.iter().find(|m| m.provider == provider_id && m.id == model_id);
                    let provider_name = p.providers.get(&provider_id).cloned().or_else(|| {
                        p.models
                            .iter()
                            .any(|m| m.provider == provider_id)
                            .then(|| provider_id.clone())
                    });
                    Ok(spec::ModelInfo {
                        provider_name,
                        model_name: listed.map(|m| m.name.clone()),
                        context_limit: p.limits.get(&key).map(|&l| l as i64),
                        output_limit: None,
                        paid: Some(p.paid.contains(&key)),
                    })
                },
            )
        })?;
        cx::read(Dep::Model(provider_id, model_id));
        Ok(m.into())
    }

    fn list(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Vec<spec::ModelEntry>>> {
        let list = with_app("Models.List", |app| {
            let ver = models_version(app);
            TypedVal::snapshot(
                ctx,
                &format!("models:{}", server_id(crate::servers::runtime::active(app))),
                ver,
                || {
                    let p = &app.composer_ext.pickers.catalog;
                    let infos = app.provider_infos(None).unwrap_or_default();
                    let entries: Vec<spec::ModelEntry> = p
                        .models
                        .iter()
                        .map(|m| {
                            let provider_name = p.providers.get(&m.provider).cloned();
                            let integration = infos
                                .iter()
                                .find(|i| i.id == m.provider)
                                .and_then(|i| i.integration.as_deref().map(str::to_owned));
                            spec::ModelEntry {
                                provider_id: m.provider.clone(),
                                model_id: m.id.clone(),
                                name: m.name.clone(),
                                provider_name,
                                integration,
                                free: m.free,
                                paid: p.paid.contains(&m.key),
                            }
                        })
                        .collect();
                    Ok(entries)
                },
            )
        })?;
        cx::read(Dep::Models);
        Ok(Encoded::Ready(list))
    }

}

pub(super) fn build_models(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    let window = vmx.half.kind == crate::plugin_host::plugin::Kind::Window;
    models_binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(ModelsHost))?;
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
        let badges = arg_val(args, 0);
        let len = ctx
            .array_len(badges)
            .ok_or_else(|| JsError::type_error("Models.SetBadges expects an array"))?;
        let mut map = std::collections::HashMap::new();
        for i in 0..len {
            let item = ctx.array_get(badges, i).unwrap_or(Val::UNDEFINED);
            if !ctx.is_object(item) {
                continue;
            }
            let provider = ctx
                .obj_get(item, KEY_PROV)
                .and_then(|x| ctx.as_str(x))
                .ok_or_else(|| JsError::type_error("Models.SetBadges: missing providerId"))?;
            let model = ctx
                .obj_get(item, KEY_MOD)
                .and_then(|x| ctx.as_str(x))
                .ok_or_else(|| JsError::type_error("Models.SetBadges: missing modelId"))?;
            let label = ctx
                .obj_get(item, KEY_LBL)
                .and_then(|x| ctx.as_str(x))
                .ok_or_else(|| JsError::type_error("Models.SetBadges: missing label"))?;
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
        let go_val = arg_val(args, 0);
        let parsed = if go_val.is_nullish() {
            None
        } else {
            if !ctx.is_object(go_val) {
                return Err(JsError::type_error("Models.SetGoUsage expects an object or null"));
            }
            let window_of = |key: Key, name: &str| -> JsResult<session_view::pickers::GoWindow> {
                let w = ctx
                    .obj_get(go_val, key)
                    .filter(|v| ctx.is_object(*v))
                    .ok_or_else(|| JsError::type_error(format!("Models.SetGoUsage: missing {name}")))?;
                let percent = ctx
                    .obj_get_f64(w, KEY_PERCENT)
                    .ok_or_else(|| JsError::type_error(format!("Models.SetGoUsage.{name}: missing percent")))?;
                let limited = ctx
                    .obj_get(w, KEY_LIMITED)
                    .and_then(Val::as_bool)
                    .ok_or_else(|| JsError::type_error(format!("Models.SetGoUsage.{name}: missing limited")))?;
                let resets_at = ctx
                    .obj_get_f64(w, KEY_RESETS_AT)
                    .ok_or_else(|| JsError::type_error(format!("Models.SetGoUsage.{name}: missing resetsAt")))?
                    .floor() as i64;
                Ok(session_view::pickers::GoWindow { percent, limited, resets_at })
            };
            Some(session_view::pickers::GoUsage {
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
