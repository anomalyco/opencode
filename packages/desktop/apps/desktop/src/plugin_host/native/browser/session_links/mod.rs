//! High-signal links from the active session for the browser New tab page
//! (`packages/gui-plugins/src/browser/session-links.ts`, `opencode#67580`): incremental session
//! cache, enrichment from visits and open tabs, GitHub PR status overlay, and built-in JS
//! service bindings.

mod classify;

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use opencode_kit::model::Message;
use opencode_plugin_runtime::js::{HostCtx, JsResult, Key, Val, arg_str, arg_val};
use url::Url;

use self::classify::{
    ClassifiedLink, LinkKind, Options, bare, classify_session_link, extract_message_links,
    message_tail_len, normalize_local_host, session_link_key,
};
use super::github_pr;
use super::{App, Dep, builtin_method, cx, with_app};

const DEFAULT_LIMIT: usize = 8;
const MAX_CACHED_SESSIONS: usize = 50;
const MAX_CACHED_LINKS: usize = 20;
const COLD_ASSISTANT_LIMIT: usize = 10;

#[derive(Clone, Debug)]
struct CachedLink {
    url: String,
    label: Option<String>,
}

#[derive(Clone, Debug, Default)]
struct CachedSession {
    last_message_id: Option<String>,
    last_tail_len: usize,
    links: Vec<CachedLink>,
}

#[derive(Default)]
struct SessionLinksCache {
    order: Vec<String>,
    entries: HashMap<String, CachedSession>,
}

static CACHE: OnceLock<Mutex<SessionLinksCache>> = OnceLock::new();

fn cache() -> &'static Mutex<SessionLinksCache> {
    CACHE.get_or_init(|| Mutex::new(SessionLinksCache::default()))
}

/// Non-blocking approximate heap bytes retained by the browser New Tab session-links cache.
#[cfg(feature = "perf-monitor")]
pub(crate) fn estimated_bytes() -> usize {
    let Some(lock) = CACHE.get() else { return 0 };
    let Ok(guard) = lock.try_lock() else { return 0 };
    let cap = guard.entries.capacity();
    let table = if cap == 0 {
        0
    } else {
        let raw = cap.saturating_mul(8).saturating_add(6).saturating_div(7).max(4);
        raw.checked_next_power_of_two()
            .unwrap_or(raw)
            .saturating_mul(size_of::<(String, CachedSession)>().saturating_add(1))
            .saturating_add(16)
    };
    let mut total = guard
        .order
        .iter()
        .fold(guard.order.capacity().saturating_mul(size_of::<String>()), |acc, k| {
            acc.saturating_add(k.capacity())
        })
        .saturating_add(table);
    for (k, entry) in &guard.entries {
        total = total
            .saturating_add(k.capacity())
            .saturating_add(entry.last_message_id.as_ref().map_or(0, String::capacity))
            .saturating_add(entry.links.capacity().saturating_mul(size_of::<CachedLink>()));
        for link in &entry.links {
            total = total
                .saturating_add(link.url.capacity())
                .saturating_add(link.label.as_ref().map_or(0, String::capacity));
        }
    }
    total
}

struct VisitInput {
    url: String,
    title: String,
    icon: Option<String>,
    session: Option<String>,
}

fn server_url(app: &App) -> Option<&str> {
    match &*app.source {
        crate::Source::Live { server, .. } => Some(server.base.as_str()),
        crate::Source::Fixture => None,
    }
}

fn cold_slice(messages: &[Message]) -> &[Message] {
    let mut seen = 0usize;
    for (idx, m) in messages.iter().enumerate().rev() {
        if !matches!(m, Message::Assistant(_)) {
            continue;
        }
        seen += 1;
        if seen < COLD_ASSISTANT_LIMIT {
            continue;
        }
        let start = if idx > 0 && matches!(messages[idx - 1], Message::User { .. }) {
            idx - 1
        } else {
            idx
        };
        return &messages[start..];
    }
    messages
}

fn sync_cached_links(session_key: &str, messages: &[Message], opts: &Options<'_>) -> Vec<CachedLink> {
    let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
    if messages.is_empty() {
        return guard.entries.get(session_key).map(|e| e.links.clone()).unwrap_or_default();
    }
    let last_id = messages.last().map(|m| m.id().to_owned());
    let tail_len = message_tail_len(messages.last());
    if let Some(prev) = guard.entries.get(session_key)
        && prev.last_message_id == last_id
        && prev.last_tail_len == tail_len
    {
        return prev.links.clone();
    }
    let existing = guard.entries.get(session_key).cloned();
    let slice = match existing.as_ref().and_then(|e| e.last_message_id.as_deref()) {
        Some(prev_id) => messages
            .iter()
            .position(|m| m.id() == prev_id)
            .map_or_else(|| cold_slice(messages), |idx| &messages[idx..]),
        None => cold_slice(messages),
    };
    let mut order: Vec<String> = Vec::new();
    let mut map_links: HashMap<String, CachedLink> = HashMap::new();
    let mut upsert = |raw: &str, label: Option<String>| {
        let Some(c) = classify_session_link(raw, opts) else { return };
        let prev_label = map_links.remove(&c.key).and_then(|p| p.label);
        order.retain(|k| k != &c.key);
        order.push(c.key.clone());
        map_links.insert(c.key, CachedLink { url: c.url, label: label.or(prev_label) });
    };
    if let Some(prev) = &existing {
        for item in prev.links.iter().rev() {
            upsert(&item.url, item.label.clone());
        }
    }
    for msg in slice {
        for (url, label) in extract_message_links(msg) {
            upsert(&url, label);
        }
    }
    let next_links: Vec<CachedLink> = order
        .into_iter()
        .rev()
        .take(MAX_CACHED_LINKS)
        .filter_map(|k| map_links.remove(&k))
        .collect();
    guard.entries.insert(
        session_key.to_owned(),
        CachedSession { last_message_id: last_id, last_tail_len: tail_len, links: next_links.clone() },
    );
    guard.order.retain(|k| k != session_key);
    guard.order.push(session_key.to_owned());
    let overflow = guard.order.len().saturating_sub(MAX_CACHED_SESSIONS);
    if overflow > 0 {
        let state = &mut *guard;
        for evicted in state.order.drain(..overflow) {
            state.entries.remove(&evicted);
        }
    }
    next_links
}

fn pick_title(detail: &str, candidates: &[Option<&str>]) -> String {
    let norm_detail = detail.trim_end_matches('/');
    for cand in candidates.iter().flatten() {
        let trimmed = cand.trim();
        if !trimmed.is_empty() && !bare(trimmed).trim_end_matches('/').eq_ignore_ascii_case(norm_detail) {
            return trimmed.to_owned();
        }
    }
    String::new()
}

fn opt_str_field(ctx: &HostCtx<'_>, obj: Val, key: opencode_plugin_runtime::js::Key) -> Option<String> {
    let v = ctx.obj_get(obj, key)?;
    if v.is_nullish() { None } else { ctx.as_str(v).filter(|s| !s.is_empty()) }
}

fn set_key_str(ctx: &mut HostCtx<'_>, obj: Val, key: Key, value: &str) {
    let val = ctx.new_str(value);
    ctx.obj_set(obj, key, val);
}

fn parse_visits(ctx: &mut HostCtx<'_>, val: Val) -> Vec<VisitInput> {
    if val.is_nullish() {
        return Vec::new();
    }
    let Some(len) = ctx.array_len(val) else {
        return Vec::new();
    };
    let (k_url, k_title, k_icon, k_session) =
        (ctx.key("url"), ctx.key("title"), ctx.key("icon"), ctx.key("session"));
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let Some(entry) = ctx.array_get(val, i) else { continue };
        if !ctx.is_object(entry) {
            continue;
        }
        let Some(url) = opt_str_field(ctx, entry, k_url) else {
            continue;
        };
        out.push(VisitInput {
            url,
            title: opt_str_field(ctx, entry, k_title).unwrap_or_default(),
            icon: opt_str_field(ctx, entry, k_icon),
            session: opt_str_field(ctx, entry, k_session),
        });
    }
    out
}

/// Attaches `Browser.SessionLinks(sid, visits)` and `Browser.SessionLinkKey(url)` for the
/// built-in browser plugin.
pub(super) fn service_methods(ctx: &mut HostCtx<'_>, obj: Val) -> JsResult<()> {
    builtin_method(ctx, obj, "SessionLinkKey", "Browser.SessionLinkKey", |ctx, args, what| {
        let url = arg_str(ctx, args, 0)?;
        let key = with_app(what, |app| Ok(session_link_key(&url, server_url(app))))?;
        Ok(ctx.new_str(&key))
    });
    builtin_method(ctx, obj, "SessionLinks", "Browser.SessionLinks", |ctx, args, what| {
        const KEY_URL: Key = Key::new("url");
        const KEY_KEY: Key = Key::new("key");
        const KEY_KIND: Key = Key::new("kind");
        const KEY_TITLE: Key = Key::new("title");
        const KEY_DETAIL: Key = Key::new("detail");
        const KEY_ICON: Key = Key::new("icon");
        const KEY_FALLBACK_ICON: Key = Key::new("fallbackIcon");
        const KEY_PR_STATUS: Key = Key::new("prStatus");
        const KEY_PR_TITLE: Key = Key::new("prTitle");
        let sid = arg_str(ctx, args, 0)?;
        let visits_val = arg_val(args, 1);
        cx::read(Dep::Browser);
        if !sid.is_empty() {
            cx::read(Dep::Session(sid.clone()));
        }
        let visits = parse_visits(ctx, visits_val);
        with_app(what, |app| {
            if sid.is_empty() {
                return Ok(ctx.new_array(0));
            }
            let active_server = crate::servers::runtime::active(app);
            let builtin_server = crate::servers::runtime::is_local_sidecar(active_server);
            let session_key = format!("{}:{sid}", active_server.as_str());
            let opts = Options {
                session_id: &sid,
                server_url: server_url(app),
                builtin_server,
            };
            let messages: &[Message] = rune::Tracked::untracked(&app.transcripts)
                .get(&sid)
                .map(|t| t.messages.as_slice())
                .unwrap_or(&[]);
            let cached = sync_cached_links(&session_key, messages, &opts);

            struct Cand {
                base: ClassifiedLink,
                label: Option<String>,
                tab_title: Option<String>,
                tab_icon: Option<String>,
            }
            let mut order: Vec<String> = Vec::new();
            let mut cands: HashMap<String, Cand> = HashMap::new();
            let mut record = |raw: &str, label: Option<String>, tab_title: Option<String>, tab_icon: Option<String>| {
                let Some(c) = classify_session_link(raw, &opts) else { return };
                let prev = cands.remove(&c.key);
                order.retain(|k| k != &c.key);
                order.push(c.key.clone());
                let (pl, pt, pi) = prev.map_or((None, None, None), |p| (p.label, p.tab_title, p.tab_icon));
                cands.insert(
                    c.key.clone(),
                    Cand {
                        base: c,
                        label: label.or(pl),
                        tab_title: tab_title.or(pt),
                        tab_icon: tab_icon.or(pi),
                    },
                );
            };
            for item in cached.iter().rev() {
                record(&item.url, item.label.clone(), None, None);
            }
            let ws_prefix = format!("workspace://{sid}/");
            for v in visits.iter().rev() {
                let belongs = v.session.as_deref() == Some(session_key.as_str())
                    || v.session.as_deref() == Some(sid.as_str())
                    || v.url.starts_with(&ws_prefix);
                if belongs {
                    record(&v.url, None, (!v.title.is_empty()).then(|| v.title.clone()), v.icon.clone());
                }
            }
            if let Some(tab_ids) = app.workspace_panes.browser.tabs_for(active_server, &sid) {
                for &tid in tab_ids {
                    if let Some(tab) = app.workspace_panes.browser.host.tab(tid) {
                        record(
                            &tab.url,
                            None,
                            (!tab.title.is_empty()).then(|| tab.title.clone()),
                            tab.favicon.clone().filter(|s| !s.is_empty()),
                        );
                    }
                }
            }
            let mut visit_by_key: HashMap<String, &VisitInput> = HashMap::new();
            let mut icon_by_origin: HashMap<String, String> = HashMap::new();
            for v in &visits {
                let k = session_link_key(&v.url, opts.server_url);
                visit_by_key.entry(k).or_insert(v);
                if let Some(icon) = &v.icon
                    && let Ok(parsed) = Url::parse(&normalize_local_host(&v.url))
                {
                    icon_by_origin
                        .entry(parsed.origin().ascii_serialization())
                        .or_insert_with(|| icon.clone());
                }
            }
            let newest: Vec<Cand> = order.into_iter().rev().filter_map(|k| cands.remove(&k)).collect();
            let (gh, rest): (Vec<Cand>, Vec<Cand>) = newest.into_iter().partition(|c| c.base.kind == LinkKind::GitHub);
            let live = app.live();
            let waker = (*app.waker).clone();
            let out = ctx.new_array((gh.len() + rest.len()).min(DEFAULT_LIMIT));
            for item in gh.into_iter().chain(rest).take(DEFAULT_LIMIT) {
                let pr_info = if item.base.kind == LinkKind::GitHub {
                    if live {
                        github_pr::load(&item.base.url, waker.clone());
                    }
                    github_pr::read(&item.base.url)
                } else {
                    None
                };
                let visit = visit_by_key.get(&item.base.key).copied();
                let origin_icon = match item.base.kind {
                    LinkKind::Local | LinkKind::Preview => {
                        item.base.origin.as_ref().and_then(|o| icon_by_origin.get(o).cloned())
                    }
                    _ => None,
                };
                let title = pick_title(
                    &item.base.detail,
                    &[
                        visit.map(|v| v.title.as_str()),
                        item.tab_title.as_deref(),
                        item.label.as_deref(),
                        Some(item.base.title.as_str()),
                    ],
                );
                let icon = visit
                    .and_then(|v| v.icon.clone())
                    .or(item.tab_icon)
                    .or(origin_icon)
                    .unwrap_or_default();
                // The seven row fields plus the one or two a pull request adds.
                let cap = match &pr_info {
                    Some(pr) if pr.title.is_some() => 9,
                    Some(_) => 8,
                    None => 7,
                };
                let row = ctx.new_object(cap);
                set_key_str(ctx, row, KEY_URL, &item.base.url);
                set_key_str(ctx, row, KEY_KEY, &item.base.key);
                set_key_str(ctx, row, KEY_KIND, item.base.kind.as_str());
                set_key_str(ctx, row, KEY_TITLE, &title);
                set_key_str(ctx, row, KEY_DETAIL, &item.base.detail);
                set_key_str(ctx, row, KEY_ICON, &icon);
                set_key_str(ctx, row, KEY_FALLBACK_ICON, item.base.fallback_icon);
                if let Some(pr) = pr_info {
                    set_key_str(ctx, row, KEY_PR_STATUS, pr.status.as_str());
                    if let Some(pr_title) = pr.title {
                        set_key_str(ctx, row, KEY_PR_TITLE, &pr_title);
                    }
                }
                ctx.array_push(out, row);
            }
            Ok(out)
        })
    });
    Ok(())
}
