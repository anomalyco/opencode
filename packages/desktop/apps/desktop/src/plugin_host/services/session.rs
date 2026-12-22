//! Sessions, Models, Server (its cached reads and events; requests are in `net`), Servers and
//! Theme: what a render reads of the app's data.

pub mod owners;

use std::hash::{Hash, Hasher};
use std::rc::Rc;

pub use opencode_plugin_runtime::js::encode_uri;
use opencode_plugin_runtime::js::{
    Resource, approx_fetched_bytes, evict_resources_lru, next_resource_tick, resource_value,
    split_items, version_hash,
};
use opencode_plugin_runtime::bindings::{
    Encoded, HostHandle, TypedCompleter, TypedVal, TypedVec,
    services::{server as server_binding, sessions as sessions_binding},
};
use opencode_plugin_spec as spec;
use rune::Tx;

pub(crate) use super::session_peer::{live_server, resolve_server_key};
pub use super::session_peer::{model_version, models_version};
pub(super) use super::session_peer::session_status_for;
use super::session_peer::{build_models, build_servers, build_theme, distinct_other_listed_keys, peer_session_value, push_peer_sessions};
use super::{
    Data, HostCtx, JsError, JsResult, JsVal, Val, arg_str, arg_val, call_fn_val,
    lazy_signals, method, spec_half, with_app,
};
use crate::App;
use crate::plugin_host::cx::{self, Dep};
use crate::plugin_host::machines::{Fetched, TicketEffect, TicketEvent};
use crate::plugin_host::vm::Vmx;

pub fn build(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, name: &str, obj: Val) -> JsResult<()> {
    match name {
        "Sessions" => sessions(ctx, vmx, obj),
        "Models" => build_models(ctx, vmx, obj),
        "Server" => server(ctx, vmx, obj),
        "Servers" => build_servers(ctx, vmx, obj),
        _ => build_theme(ctx, vmx, obj),
    }
}

struct SessionsHost {
    window: bool,
    vmx: Rc<Vmx>,
}

impl sessions_binding::Service for SessionsHost {
    fn get(&self, ctx: &mut HostCtx<'_>, id: String, server: Option<String>) -> JsResult<Encoded<Option<spec::Session>>> {
        let Some(target) = super::session_peer::scoped_server_key(self.vmx.half.server.as_deref(), server.as_deref().filter(|s| !s.is_empty())) else { return Ok(Encoded::Ready(TypedVal::null())); };
        with_app("Sessions.Get", |app| {
            let active = crate::servers::runtime::active(app);
            if let Some(key) = target.filter(|k| !super::session_peer::is_active_server(k, active)) {
                cx::read(Dep::Servers);
                cx::read(Dep::PeerSessions(key.clone()));
                peer_session_value(ctx, app, &key, &id).map(Encoded::Ready)
            } else {
                cx::read(Dep::Session(id.clone()));
                session_value(ctx, app, &id).map(Encoded::Ready)
            }
        })
    }

    fn list(&self, ctx: &mut HostCtx<'_>, options: Option<spec::SessionListOptions>) -> JsResult<Encoded<Vec<spec::Session>>> {
        let opts = options.unwrap_or_default();
        with_app("Sessions.List", |app| {
            let mut items = TypedVec::with_capacity(app.sessions.len());
            let dir_filter = opts.directory.as_deref().filter(|d| !d.is_empty());
            let active = crate::servers::runtime::active(app).clone();
            let srv_opt = opts.server.as_deref().filter(|s| !s.is_empty());
            let origin = self.vmx.half.server.as_deref();
            if srv_opt == Some("*") && origin.is_none() {
                cx::read(Dep::Sessions);
                cx::read(Dep::Servers);
                cx::read(Dep::AllSessions);
                push_active_sessions(ctx, app, &active, dir_filter, &mut items)?;
                for key in distinct_other_listed_keys(&active) { push_peer_sessions(ctx, &mut items, &key, dir_filter)?; }
            } else if let Some(key) = match super::session_peer::scoped_server_key(origin, srv_opt) {
                Some(t) => t.filter(|k| !super::session_peer::is_active_server(k, &active)),
                None => return Ok(Encoded::Ready(items.finish(ctx))),
            } {
                cx::read(Dep::Servers);
                cx::read(Dep::PeerSessions(key.clone()));
                push_peer_sessions(ctx, &mut items, &key, dir_filter)?;
            } else {
                cx::read(Dep::Sessions);
                push_active_sessions(ctx, app, &active, dir_filter, &mut items)?;
            }
            Ok(Encoded::Ready(items.finish(ctx)))
        })
    }

    fn routed(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Option<spec::Session>>> {
        cx::read(Dep::Routed);
        let origin = self.vmx.half.server.as_deref();
        with_app("Sessions.Routed", |app| match app.active_session_id().filter(|_| self.window && origin.is_none_or(|o| super::session_peer::origin_matches_key(o, crate::servers::runtime::active(app)))) {
            Some(id) => { cx::read(Dep::Session(id.to_owned())); session_value(ctx, app, id).map(Encoded::Ready) }
            None => Ok(Encoded::Ready(TypedVal::null())),
        })
    }

    fn open(&self, ctx: &mut HostCtx<'_>) -> JsResult<Encoded<Vec<spec::Session>>> {
        cx::read(Dep::Sessions);
        let origin = self.vmx.half.server.as_deref();
        with_app("Sessions.Open", |app| {
            let mut items = TypedVec::with_capacity(app.tabs.len());
            let active = crate::servers::runtime::active(app).clone();
            let use_batch = app.tabs.iter().filter(|t| t.kind == crate::tabs::TabKind::Session && crate::servers::runtime::same_peer_key(&t.server, &active) && origin.is_none_or(|o| super::session_peer::origin_matches_key(o, &t.server))).nth(BATCH_THRESHOLD - 1).is_some();
            let mut index = use_batch.then(|| super::watch::SessionIndex::new(app));
            for tab in app.tabs.iter().filter(|t| t.kind == crate::tabs::TabKind::Session && origin.is_none_or(|o| super::session_peer::origin_matches_key(o, &t.server))) {
                // A tab of another server is what the window last read of it (its title and folder,
                // its mark): the window works with one server at a time.
                if crate::servers::runtime::same_peer_key(&tab.server, &active) {
                    let val = match app.session(&tab.id) {
                        Some(info) => session_value_info(ctx, app, &active, info, index.as_mut())?,
                        None => session_value(ctx, app, &tab.id)?,
                    };
                    if let Some(v) = val.as_some() { items.push(v); }
                } else {
                    items.push(other_server_session(ctx, app, tab)?);
                }
            }
            Ok(Encoded::Ready(items.finish(ctx)))
        })
    }

    fn set_owner(&self, _ctx: &mut HostCtx<'_>, session_id: String, spec: Option<spec::SessionOwnerSpec>) -> JsResult<()> {
        let plugin = self.vmx.half.id.to_string();
        let vm = (self.vmx.vm.get() != 0).then(|| self.vmx.vm.get());
        with_app("Sessions.SetOwner", |app| {
            app.later(Box::new(move |s: &mut App, tx: &mut Tx| { tx.instant(); owners::set_owner(s, &plugin, vm, session_id, spec); }));
            Ok(())
        })
    }
}

fn sessions(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    let window = vmx.half.kind == crate::plugin_host::plugin::Kind::Window;
    sessions_binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(SessionsHost { window, vmx: vmx.clone() }))?;
    lazy_signals(ctx, vmx, obj, sessions_binding::SERVICE, sessions_binding::SIGNALS)
}

/// A tracked version belongs to one cell, not to all servers or windows at that version.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp(pub u64, pub u64);

impl Stamp {
    pub(super) fn of<T>(cell: &rune::Tracked<T>) -> Self {
        Self(rune::Tracked::id(cell), rune::Tracked::version(cell))
    }
}

#[derive(PartialEq, Eq)]
pub(crate) struct UsageInputs {
    server: opencode_kit::servers::ServerKey,
    transcripts: Stamp,
    window: Stamp,
    revert: Option<String>,
}

/// Cached outcome of scanning `t.messages` for the latest held usage step.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CachedAt { Found(usize), Empty, Compacted(usize) }

/// Resolved context usage lookup, distinguishing a post-compaction window from an empty one.
#[derive(Clone, Copy)]
pub(crate) enum UsageLookup<'a> { Measured(&'a opencode_kit::model::Assistant, opencode_kit::model::Tokens), Compacted, Empty }

impl CachedAt {
    fn resolve(self, t: &opencode_kit::model::Transcript) -> UsageLookup<'_> {
        match self {
            Self::Found(i) => session_view::usage::at(t, i).map_or(UsageLookup::Empty, |(a, k)| UsageLookup::Measured(a, k)),
            Self::Compacted(_) => UsageLookup::Compacted,
            Self::Empty => UsageLookup::Empty,
        }
    }
}

/// Each session's last step with token usage, and the inputs it was read from.
pub(crate) type CachedUsage = (UsageInputs, CachedAt);

fn scan_usage_range(t: &opencode_kit::model::Transcript, start: usize, end: usize, held: impl Fn(&str) -> bool) -> CachedAt {
    use opencode_kit::model::{CompactionStatus, Message};
    for (offset, m) in t.messages[start..end].iter().enumerate().rev() {
        let i = start + offset;
        match m {
            Message::Compaction(c) if c.status == CompactionStatus::Completed && held(&c.id) => return CachedAt::Compacted(i),
            Message::Assistant(a) if a.has_tokens() && held(&a.id) => return CachedAt::Found(i),
            _ => {}
        }
    }
    CachedAt::Empty
}

fn scan_usage(t: &opencode_kit::model::Transcript, boundary: Option<&str>, held: impl Fn(&str) -> bool) -> CachedAt {
    let Some(end) = boundary.map_or(Some(t.messages.len()), |b| t.messages.iter().position(|m| m.id() == b && held(b))) else {
        return CachedAt::Empty;
    };
    scan_usage_range(t, 0, end, held)
}

/// Session `info`'s step whose tokens fill the context window (`session_view::usage`).
pub(crate) fn last_usage_for<'a>(
    app: &'a App,
    info: &'a opencode_kit::model::SessionInfo,
    t: Option<&'a opencode_kit::model::Transcript>,
) -> Option<(&'a opencode_kit::model::Assistant, opencode_kit::model::Tokens)> {
    if let UsageLookup::Measured(a, k) = usage_lookup_for(app, info, t) { Some((a, k)) } else { None }
}

/// Session `info`'s step whose tokens fill the context window (`session_view::usage`),
/// or whether a completed compaction cleared the window without a newer measured reply.
pub(crate) fn usage_lookup_for<'a>(
    app: &'a App,
    info: &'a opencode_kit::model::SessionInfo,
    t: Option<&'a opencode_kit::model::Transcript>,
) -> UsageLookup<'a> {
    let Some(t) = t else { return UsageLookup::Empty };
    let id = info.id.as_str();
    let server = crate::servers::runtime::active(app);
    let transcripts = Stamp(rune::Tracked::id(&app.transcripts), app.own_transcript_version(id));
    let window = Stamp::of(&app.context_windows);
    let revert = info.revert();
    let last_usage = &rune::Tracked::untracked(&app.plugins).last_usage;
    if let Some((_, cached)) = last_usage.borrow().get(id).filter(|(k, _)| {
        &k.server == server && k.transcripts == transcripts && k.window == window && k.revert.as_deref() == revert
    }) {
        return cached.resolve(t);
    }
    let held = |m: &str| app.holds(id, m);
    let mut cache = last_usage.borrow_mut();
    let cached = if let Some((k, prev)) = cache.get_mut(id) {
        let next = if &k.server == server && k.transcripts.0 == transcripts.0 && k.window == window
            && k.revert.as_deref() == revert && revert.is_none()
            && let Some(from) = app.transcript_changed_from(id, k.transcripts.1)
            && from <= t.messages.len()
        {
            match scan_usage_range(t, from, t.messages.len(), held) {
                CachedAt::Empty => match *prev {
                    CachedAt::Found(p) if p < from => CachedAt::Found(p),
                    CachedAt::Compacted(c) if c < from => CachedAt::Compacted(c),
                    CachedAt::Empty => CachedAt::Empty,
                    _ if from > 0 => scan_usage_range(t, 0, from, held),
                    _ => CachedAt::Empty,
                },
                hit => hit,
            }
        } else {
            scan_usage(t, revert, held)
        };
        if &k.server != server { k.server.clone_from(server); }
        if k.revert.as_deref() != revert { k.revert = revert.map(str::to_owned); }
        (k.transcripts, k.window, *prev) = (transcripts, window, next);
        next
    } else {
        let next = scan_usage(t, revert, held);
        let key = UsageInputs { server: server.clone(), transcripts, window, revert: revert.map(str::to_owned) };
        cache.insert(id.to_owned(), (key, next));
        next
    };
    drop(cache);
    cached.resolve(t)
}

/// Session `info`'s project ID as Desktop's `MountedSession.project` resolves it
/// (`mounted-session.ts:297-301`, `session/model.ts:129-137`): a listed project matching the
/// session (`project_for_session`), else a non-`"global"` raw `projectID`.
pub(crate) fn session_project_id<'a>(app: &'a App, info: &'a opencode_kit::model::SessionInfo) -> Option<&'a str> {
    app.project_for_session(info)
        .map(|p| p.id.as_str())
        .or_else(|| (!info.project.is_empty() && info.project != "global").then_some(info.project.as_str()))
}

/// Single reverse-scan summary of `t`'s last assistant reply failure:
/// `(failed_non_aborted, http_status)`.
pub(super) fn last_assistant_failure(t: Option<&opencode_kit::model::Transcript>) -> (bool, Option<u16>) {
    let failure = t.and_then(|t| {
        t.messages
            .iter()
            .rev()
            .find_map(|m| match m {
                opencode_kit::model::Message::Assistant(a) => Some(a),
                _ => None,
            })
            .and_then(|a| a.failure())
    });
    match failure {
        Some(f) => (f.kind != "aborted", f.status),
        None => (false, None),
    }
}

/// Whether `t`'s last assistant reply failed (HTTP or non-HTTP error, excluding user aborts).
pub(super) fn has_assistant_failure(t: Option<&opencode_kit::model::Transcript>) -> bool {
    last_assistant_failure(t).0
}

/// A session's version, as plugins see it: it moves when its title, cost, usage, message count
/// or busy state does, and not while a reply streams within a step.
/// `watch::SessionInputs` tracks the shared inputs. Only this session reads its transcript.
pub fn session_version(app: &App, id: &str) -> u64 {
    let Some(info) = app.session(id) else { return 0 };
    session_version_for(app, info, app.subtree_running(&info.id))
}

const BATCH_THRESHOLD: usize = 4;

type LastUsage<'a> = Option<(&'a opencode_kit::model::Assistant, opencode_kit::model::Tokens)>;

pub(super) struct SessionFields<'a> { pub(super) t: Option<&'a opencode_kit::model::Transcript>, pub(super) busy: bool, pub(super) status: &'static str, pub(super) err_status: Option<u16>, pub(super) proj_id: Option<&'a str>, pub(super) cost: f64 }

struct BuiltSession<'a> { info: &'a opencode_kit::model::SessionInfo, fields: SessionFields<'a>, last: LastUsage<'a>, version: u64, messages_version: u64 }

fn single_session_fields<'a>(app: &'a App, info: &'a opencode_kit::model::SessionInfo, t: Option<&'a opencode_kit::model::Transcript>, busy: bool) -> SessionFields<'a> {
    let (failed, err_status) = last_assistant_failure(t);
    SessionFields { t, busy, status: session_status_for(app, info, busy, failed), err_status, proj_id: session_project_id(app, info), cost: app.session_cost(info.id.as_str()) }
}

/// Fast path for bulk `Sessions.Changed` sweeps that already hold `info` and a precomputed
/// `subtree_running` bit, avoiding repeated catalog lookups and ancestor walks per session.
pub(super) fn session_version_for(app: &App, info: &opencode_kit::model::SessionInfo, busy: bool) -> u64 {
    let t = rune::Tracked::untracked(&app.transcripts).get(info.id.as_str());
    session_version_with(app, info, &single_session_fields(app, info, t, busy))
}

pub(super) fn session_version_with(app: &App, info: &opencode_kit::model::SessionInfo, f: &SessionFields<'_>) -> u64 {
    version_pair(app, info, f, last_usage_for(app, info, f.t)).0
}

fn version_pair(app: &App, info: &opencode_kit::model::SessionInfo, f: &SessionFields<'_>, last: LastUsage<'_>) -> (u64, u64) {
    let id = info.id.as_str();
    let messages = f.t.map(opencode_kit::model::Transcript::total_message_count);
    let usage = last.map(|(_, k)| (k.input, k.output, k.reasoning, k.cache_read, k.cache_write));
    let model = info.model.as_deref();
    let mut h = std::hash::DefaultHasher::new();
    (
        &info.title, info.updated, info.revert(), f.cost.to_bits(), messages, f.err_status, f.busy, f.status, usage,
        last.map(|(a, _)| (&a.id, a.completed)),
        (model.map_or("", |m| m.provider.as_str()), model.map_or("", |m| m.id.as_str()), model.map_or("", |m| m.variant.as_str()), &info.agent, f.proj_id, app.held(id)),
    )
        .hash(&mut h);
    // The Context tab lists the inbox's waiting input too.
    let msgs_ver = messages_version_for(app, info, f.t, last, id);
    msgs_ver.hash(&mut h);
    (h.finish(), msgs_ver)
}

pub(super) fn resolve_project_id_fast<'a>(
    app: &'a App,
    info: &'a opencode_kit::model::SessionInfo,
    proj_by_id: &rustc_hash::FxHashMap<&'a str, &'a opencode_kit::model::Project>,
    dir_cache: &mut rustc_hash::FxHashMap<(&'a str, &'a str), Option<&'a str>>,
) -> Option<&'a str> {
    let trimmed = opencode_kit::path::trim(info.directory.trim());
    let by_id = (!info.project.is_empty()).then(|| proj_by_id.get(info.project.as_str()).copied()).flatten();
    let exact_ok = !trimmed.is_empty() && (info.project != "global" || !opencode_kit::path::is_scratch(info.directory.as_str()));
    if exact_ok && let Some(p) = by_id && opencode_kit::path::same(opencode_kit::path::trim(&p.directory), trimmed) {
        return Some(p.id.as_str());
    }
    *dir_cache.entry((info.project.as_str(), info.directory.as_str())).or_insert_with(|| {
        if exact_ok && let Some(p) = by_id && app.has_worktree_at(p, trimmed) { return Some(p.id.as_str()); }
        session_project_id(app, info)
    })
}

/// What moves when session `id`'s newest messages or its inbox do, and not as Rune reads older
/// pages or the reader scrolls: its newest message and whether it finished, its message count,
/// staged revert, last usage step, and the inbox's waiting input (falling back to `info.updated`
/// only before the transcript is loaded).
fn messages_version_for(
    app: &App,
    info: &opencode_kit::model::SessionInfo,
    t: Option<&opencode_kit::model::Transcript>,
    last: Option<(&opencode_kit::model::Assistant, opencode_kit::model::Tokens)>,
    id: &str,
) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    info.revert().hash(&mut h);
    let usage_state: u8 = if last.is_some() { 2 } else { u8::from(matches!(usage_lookup_for(app, info, t), UsageLookup::Compacted)) };
    usage_state.hash(&mut h);
    if let Some(t) = t {
        t.total_message_count().hash(&mut h);
        if let Some(m) = t.messages.last() {
            m.id().hash(&mut h);
            match m {
                opencode_kit::model::Message::Assistant(a) => a.completed.hash(&mut h),
                opencode_kit::model::Message::Compaction(c) => std::mem::discriminant(&c.status).hash(&mut h),
                _ => {}
            }
        }
        if let Some((a, k)) = last {
            (&a.id, a.completed, k.input, k.output, k.reasoning, k.cache_read, k.cache_write).hash(&mut h);
        }
    } else {
        info.updated.hash(&mut h);
    }
    if let Some(inbox) = app.inboxes.get(id) {
        inbox.items.iter().for_each(|i| i.id.hash(&mut h));
        inbox.waiting_notices().for_each(|n| n.id.hash(&mut h));
    }
    h.finish()
}

fn snapshot_stamp(ver: u64, active: &opencode_kit::servers::ServerKey) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    (ver, (!active.is_sidecar()).then_some(active.as_str())).hash(&mut h);
    h.finish()
}

fn push_active_sessions(ctx: &mut HostCtx<'_>, app: &App, active: &opencode_kit::servers::ServerKey, dir_filter: Option<&str>, items: &mut TypedVec<spec::Session>) -> JsResult<()> {
    let sessions = &*app.sessions;
    let use_batch = sessions.len() >= BATCH_THRESHOLD && (dir_filter.is_none() || sessions.iter().filter(|s| dir_filter == Some(s.directory.as_str())).nth(BATCH_THRESHOLD - 1).is_some());
    let mut index = use_batch.then(|| super::watch::SessionIndex::new(app));
    for s in sessions {
        if dir_filter.is_some_and(|d| s.directory != d) { continue; }
        let val = match index.as_mut() {
            Some(idx) => { let info = idx.canonical(app, s); session_value_info(ctx, app, active, info, Some(idx))? }
            None => session_value(ctx, app, &s.id)?,
        };
        if let Some(v) = val.as_some() { items.push(v); }
    }
    Ok(())
}

fn session_value_info<'a>(ctx: &mut HostCtx<'_>, app: &'a App, active: &opencode_kit::servers::ServerKey, info: &'a opencode_kit::model::SessionInfo, index: Option<&mut super::watch::SessionIndex<'a>>) -> JsResult<TypedVal<Option<spec::Session>>> {
    let id = info.id.as_str();
    let t = rune::Tracked::untracked(&app.transcripts).get(id);
    let fields = match index {
        Some(idx) => idx.fields(app, info, t),
        None => single_session_fields(app, info, t, app.subtree_running(id)),
    };
    let last = last_usage_for(app, info, t);
    let (version, messages_version) = version_pair(app, info, &fields, last);
    let srv_id = server_id_str(active);
    let built = BuiltSession { info, fields, last, version, messages_version };
    super::watch::with_scoped_key("session:", srv_id, ':', id, |slot| TypedVal::snapshot(ctx, slot, snapshot_stamp(version, active), || Ok(Some(build_session(app, srv_id, &built)))))
}

/// Session `id` as a `Session` record, kept per VM while its version and the server hold.
pub(super) fn session_value(ctx: &mut HostCtx<'_>, app: &App, id: &str) -> JsResult<TypedVal<Option<spec::Session>>> {
    let active = crate::servers::runtime::active(app);
    match app.session(id) {
        Some(info) => session_value_info(ctx, app, active, info, None),
        None => super::watch::with_scoped_key("session:", server_id_str(active), ':', id, |slot| TypedVal::snapshot(ctx, slot, snapshot_stamp(0, active), || Ok(None))),
    }
}

fn server_id_str(key: &opencode_kit::servers::ServerKey) -> &str {
    if key.is_sidecar() { opencode_kit::servers::ServerScope::LOCAL } else { key.as_str() }
}

/// A server's key as plugins name it (`ServerInfo.key`): `local` for the app's own (its
/// `ServerScope`), else its key.
pub fn server_id(key: &opencode_kit::servers::ServerKey) -> String { server_id_str(key).to_owned() }

/// Tab `tab`'s session on a server the window isn't working with: its saved title and folder,
/// busy while its mark says so.
pub(super) fn other_server_session(
    ctx: &mut HostCtx<'_>,
    app: &App,
    tab: &crate::tabs::Tab,
) -> JsResult<TypedVal<spec::Session>> {
    let snap = app.checkout.snap(&tab.server, &tab.id);
    let busy = snap == Some(crate::TabStatus::Busy);
    let status = match snap {
        Some(crate::TabStatus::Attention) => spec::SessionStatus::WaitingPermission,
        Some(crate::TabStatus::Busy) => spec::SessionStatus::Busy,
        Some(crate::TabStatus::Failed) => spec::SessionStatus::Error,
        _ => spec::SessionStatus::Idle,
    };
    let mut h = std::hash::DefaultHasher::new();
    (&tab.title, &tab.directory, busy, status.as_str()).hash(&mut h);
    let version = h.finish();
    super::watch::with_scoped_key("session:", tab.server.as_str(), ':', &tab.id, |slot| {
        TypedVal::snapshot(ctx, slot, version, || Ok(spec::Session {
            id: tab.id.clone(), server_id: server_id(&tab.server), directory: tab.directory.clone(),
            title: tab.title.clone(), busy, version: (version >> 11) as i64, status: Some(status), ..Default::default()
        }))
    })
}

fn build_session(app: &App, srv_id: &str, s: &BuiltSession<'_>) -> spec::Session {
    let (info, f) = (s.info, &s.fields);
    let (usage, usage_provider_id, usage_model_id, usage_message_id, usage_created) = match s.last {
        Some((a, k)) => (
            Some(spec::SessionUsage { input: k.input as i64, output: k.output as i64, reasoning: k.reasoning as i64, cache_read: k.cache_read as i64, cache_write: k.cache_write as i64 }),
            a.model.as_ref().map(|m| m.provider.clone()),
            a.model.as_ref().map(|m| m.id.clone()),
            Some(a.id.clone()),
            (a.created > 0).then_some(a.created as f64),
        ),
        None => (None, None, None, None, None),
    };
    let window_start = match app.held(info.id.as_str()) {
        Some(crate::context_window::Held::From(start)) => Some(start.to_owned()),
        Some(crate::context_window::Held::Unknown) => Some(String::new()),
        None => None,
    };
    let model = info.model.as_deref();
    let has_model = model.is_some_and(|m| !m.id.is_empty());
    spec::Session {
        id: info.id.to_string(), server_id: srv_id.to_owned(), directory: info.directory.clone(), title: info.title.to_string(),
        parent_id: info.parent.as_deref().map(str::to_owned), project_id: f.proj_id.map(str::to_owned),
        agent: (!info.agent.is_empty()).then(|| info.agent.as_str().to_owned()),
        variant: model.and_then(|m| (!m.variant.is_empty() && m.variant != "default").then(|| m.variant.clone())),
        busy: f.busy, version: (s.version >> 11) as i64, messages_version: (s.messages_version >> 11) as i64, cost: f.cost,
        usage, usage_provider_id, usage_model_id, usage_message_id, window_start, usage_created,
        provider_id: has_model.then(|| model.map(|m| m.provider.clone()).unwrap_or_default()),
        model_id: has_model.then(|| model.map(|m| m.id.clone()).unwrap_or_default()),
        created: Some(info.created as f64), updated: Some(info.updated as f64),
        messages: f.t.map(|t| t.total_message_count() as i64), last_error_status: f.err_status.map(i64::from),
        status: spec::SessionStatus::parse(f.status),
    }
}

fn server(ctx: &mut HostCtx<'_>, vmx: &Rc<Vmx>, obj: Val) -> JsResult<()> {
    let plugin = vmx.half.id.clone();
    let half = vmx.half.clone();
    let window = half.kind == crate::plugin_host::plugin::Kind::Window;
    method(ctx, obj, server_binding::KEY_RESOURCE.as_str(), move |ctx, args| {
        let path = arg_str(ctx, args, 0)?;
        let version_val = arg_val(args, 1);
        let (items_arg, opts_arg) = (arg_val(args, 2), arg_val(args, 3));
        let (items, opts_val) = if let Some(b) = items_arg.as_bool() {
            (b, opts_arg)
        } else if ctx.is_object(items_arg) && opts_arg.is_nullish() {
            (false, items_arg)
        } else {
            (false, opts_arg)
        };
        let opts: spec::ServerResourceOptions = if opts_val.is_nullish() {
            Default::default()
        } else {
            opencode_plugin_runtime::js::decode_data(&Data::from_val(ctx, opts_val))
                .map_err(|e| JsError::runtime(format!("ServerResourceOptions: {e}")))?
        };
        let explicit_server = super::net::enforce_server_scope(half.server.as_deref(), opts.server.filter(|s| !s.is_empty()), &path).map_err(JsError::runtime)?;
        with_app("Server.Resource", |app| {
            // Each server's reads are cached apart: a panel in a tab from another server reads that
            // server's answer, never this one's. Strip any `local:` prefix when an explicit server
            // is named, matching `Server.RequestAsync`.
            let (target, path) = match explicit_server.as_deref() {
                Some(srv) => (resolve_server_key(srv), path.strip_prefix("local:").map_or_else(|| path.clone(), str::to_owned)),
                None if !window || path.starts_with("local:") => (
                    opencode_kit::servers::ServerKey::sidecar(),
                    path.strip_prefix("local:").map_or_else(|| path.clone(), str::to_owned),
                ),
                None => (crate::servers::runtime::active(app).clone(), path.clone()),
            };
            let key = resource_key(&target, &path);
            cx::read(Dep::Resource(plugin.clone(), key.clone()));
            let version = version_hash(ctx, version_val);
            let adopted = half.adopted_vm.get() == Some(ctx.vm_id());
            let mut map = half.resources.borrow_mut();
            let r = map.entry(key.clone()).or_default();
            if adopted {
                r.prepare_adopted_read(ctx.vm_id());
            }
            let attempt = half.resource_attempt.get().wrapping_add(1);
            let (ticket, effects) =
                std::mem::take(&mut r.ticket).step(TicketEvent::Ask { version, attempt });
            r.ticket = ticket;
            if !effects.is_empty() {
                half.resource_attempt.set(attempt);
            }
            for TicketEffect::Fetch(asked) in effects {
                let resolve_local = target.is_sidecar();
                let origin = crate::plugin_host::plugin::ResourceOrigin::capture(&half, target.as_str());
                let (plugin, path, key) = (plugin.to_string(), path.clone(), key.clone());
                let finish = move |answer: Result<Fetched, String>| -> crate::jobs::Apply {
                    Box::new(move |s: &mut App, tx: &mut Tx| land(s, &plugin, origin, &key, asked, answer, tx))
                };
                let fetch_from = move |srv: opencode_kit::client::Server| async move {
                    let srv = if resolve_local { super::fs_net_adapter::resolve_local_sidecar_blocking(Some(srv))? } else { srv };
                    // A server still loading its plugins answers `/api/skill` with 503 for a while.
                    srv.get_text_ready(&path)
                        .await
                        .map(|text| {
                            // Split off the UI thread: a long list's JSON is too much to decode in a frame.
                            // Drop the duplicate raw body once split so neither Rust nor JS holds two copies.
                            let items = if items { split_items(&text) } else { None };
                            let text = if items.is_some() { String::new() } else { text };
                            Fetched { text, items }
                        })
                        .map_err(|e| e.to_string())
                };
                let missing = explicit_server
                    .as_deref()
                    .map(|label| format!("Server {label:?} is not connected"))
                    .or_else(|| (resolve_local && !crate::servers::runtime::active(app).is_sidecar()).then(|| "This app has no local server".to_owned()));
                if let Some(missing) = missing {
                    match live_server(app, &target) {
                        Some(srv) => {
                            let deliver = app.deliverer();
                            crate::plugin_host::tasks::run_async(async move { deliver(finish(fetch_from(srv).await)) });
                        }
                        None => app.later(finish(Err(missing))),
                    }
                } else {
                    app.job_async(move |srv| async move { finish(fetch_from(srv).await) });
                }
            }
            let out = resource_value(ctx, r, adopted)?;
            if adopted {
                let now = rune::time::Instant::now();
                r.touch(next_resource_tick(), now);
                evict_half_resources(app, &half, &mut map, &key, now);
            }
            Ok(out)
        })
    });
    server_binding::register(ctx, obj, spec_half(vmx.half.kind), Rc::new(ServerHost { vmx: vmx.clone(), window }))?;
    super::net::attach_server_asyncs(ctx, vmx, obj)?;
    lazy_signals(ctx, vmx, obj, server_binding::SERVICE, server_binding::SIGNALS)
}

struct ServerHost {
    vmx: Rc<Vmx>,
    window: bool,
}

impl ServerHost {
    fn server_flag(&self, name: &str, f: impl FnOnce(&App, bool) -> bool) -> JsResult<bool> {
        cx::read(Dep::Server);
        with_app(name, |app| Ok(f(app, self.window)))
    }
}

impl server_binding::Service for ServerHost {
    fn invalidate(&self, _ctx: &mut HostCtx<'_>, prefix: String) -> JsResult<()> {
        let mut map = self.vmx.half.resources.borrow_mut();
        let before = map.len();
        map.retain(|key, _| !key.split_once('\n').map_or(key.as_str(), |(_, path)| path).starts_with(&prefix));
        if map.len() != before {
            self.vmx.half.epoch.set(self.vmx.half.epoch.get().wrapping_add(1));
        }
        Ok(())
    }

    fn on_event(
        &self,
        ctx: &mut HostCtx<'_>,
        prefix: String,
        options: Option<spec::ServerEventOptions>,
    ) -> JsResult<HostHandle<spec::Signal>> {
        let server_filter = super::session_peer::scoped_event_filter(self.vmx.half.server.as_deref(), options)?;
        let sig_fn = self.vmx.script_signal.val(ctx);
        let s = call_fn_val(ctx, sig_fn, Val::UNDEFINED, &[])?;
        let pin = JsVal::pin(ctx, s).ok_or_else(|| JsError::runtime("Server.OnEvent: failed to pin signal"))?;
        self.vmx.half.events.borrow_mut().push((self.vmx.vm.get(), prefix, server_filter, pin));
        Ok(HostHandle::new(s))
    }

    fn encode_uri(&self, _ctx: &mut HostCtx<'_>, text: String) -> JsResult<Encoded<String>> {
        Ok(encode_uri(&text).into())
    }

    // The window half's server is the one it works with now; the app half's, the app's own.
    fn version(&self, _ctx: &mut HostCtx<'_>) -> JsResult<Option<String>> {
        cx::read(Dep::Server);
        cx::read(Dep::Servers);
        with_app("Server.Version", |app| {
            let active = crate::servers::runtime::active(app);
            if !self.window || active.is_sidecar() {
                return Ok(own_server_version(app));
            }
            Ok(opencode_servers::health::version(crate::servers::health::get(active).as_ref()).map(str::to_owned))
        })
    }

    fn is_local(&self, _ctx: &mut HostCtx<'_>) -> JsResult<bool> {
        self.server_flag("Server.IsLocal", |app, win| {
            if !win {
                crate::servers::runtime::own_server().is_some_and(|s| s.is_local())
            } else {
                matches!(&*app.source, crate::Source::Live { server, .. } if server.is_local())
            }
        })
    }

    fn is_live(&self, _ctx: &mut HostCtx<'_>) -> JsResult<bool> {
        self.server_flag("Server.IsLive", |app, win| {
            if !win { crate::servers::runtime::own_server().is_some() } else { app.live() }
        })
    }

    fn can_write(&self, _ctx: &mut HostCtx<'_>) -> JsResult<bool> {
        self.server_flag("Server.CanWrite", |app, _| app.can_write())
    }

    fn pair_async(
        &self,
        _ctx: &mut HostCtx<'_>,
        options: Option<spec::ServerRequestOptions>,
        done: TypedCompleter<Option<spec::PairingCode>>,
    ) -> JsResult<()> {
        super::net::pair_spec(&self.vmx.half, options, done, !self.window)
    }

    fn rpc_async(
        &self,
        ctx: &mut HostCtx<'_>,
        rpc_id: String,
        method: String,
        input: Option<Val>,
        options: Option<spec::ServerRequestOptions>,
        done: TypedCompleter<spec::ServerResponse>,
    ) -> JsResult<()> {
        super::net::rpc_spec(ctx, &self.vmx.half, rpc_id, method, input, options, done, !self.window)
    }
}

/// The app's own server version: live sidecar health probe first (tracks restarts, dynamic ports,
/// and upgrades), then the initial `/api/info` read (non-deferred or explicit `--server`), then
/// the bundled/resolved CLI version when this process manages its own local sidecar.
fn own_server_version(app: &App) -> Option<String> {
    let non_empty = |s: &str| {
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    };
    if let Some(ver) = opencode_servers::health::version(
        crate::servers::health::get(&opencode_kit::servers::ServerKey::sidecar()).as_ref(),
    )
    .and_then(non_empty)
    {
        return Some(ver);
    }
    if let Some(ver) = app.plugins.shared.facts.server_version.as_deref().and_then(non_empty) {
        return Some(ver);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if crate::servers::sidecar::managed() {
        return crate::servers::sidecar::cached_cli_version();
    }
    None
}

/// A cached read's key: its server's, then its path (`(ServerKey, path)`).
fn resource_key(server: &opencode_kit::servers::ServerKey, path: &str) -> String {
    format!("{server}\n{path}")
}

fn evict_half_resources(
    app: &App,
    half: &crate::plugin_host::plugin::Half,
    map: &mut std::collections::HashMap<String, Resource>,
    protect_key: &str,
    now: rune::time::Instant,
) {
    // Fail closed if `reads` is currently borrowed mutably so we never misclassify live entries.
    let Ok(reads) = half.reads.try_borrow() else { return };
    let is_referenced = |key: &str| {
        reads.values().any(|deps| deps.iter().any(|d| matches!(d, Dep::Resource(_, k) if k == key)))
    };
    evict_resources_lru(
        map,
        protect_key,
        app.active_session_id(),
        app.panel_session_id(),
        is_referenced,
        now,
    );
}

fn land(
    app: &mut App,
    plugin: &str,
    origin: crate::plugin_host::plugin::ResourceOrigin,
    key: &str,
    attempt: u64,
    answer: Result<Fetched, String>,
    tx: &mut Tx,
) {
    let Some(half) = crate::plugin_host::plugin::resource_half(app, plugin, origin) else { return };
    let mut map = half.resources.borrow_mut();
    if answer.is_err() && crate::plugin_host::plugin::drop_stale_failed_resource(app, &half, &mut map, key, attempt, origin.started_gen) {
        tx.instant();
        return;
    }
    let Some(r) = map.get_mut(key) else { return };
    let landed_bytes = answer.as_ref().ok().map(approx_fetched_bytes);
    let prev_payload_gen = r.ticket.body().map(|b| b.payload_generation);
    let generation = half.resource_generation.get().saturating_add(1);
    let before = r.ticket.generation();
    let (ticket, _) = std::mem::take(&mut r.ticket).step(TicketEvent::Land { attempt, generation, answer });
    r.ticket = ticket;
    if r.ticket.generation() != before {
        r.on_land(prev_payload_gen, landed_bytes);
        let now = rune::time::Instant::now();
        r.touch(next_resource_tick(), now);
        evict_half_resources(app, &half, &mut map, key, now);
        half.resource_generation.set(generation);
        tx.instant();
    }
}
