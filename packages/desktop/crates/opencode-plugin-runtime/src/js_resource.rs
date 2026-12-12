//! Single-copy pinned JS caching and byte-size accounting for `Server.Resource` responses.

#![forbid(unsafe_code)]

use std::rc::Rc;

use rune_psychoscript::bridge::{HostCtx, Val};
use rune_psychoscript::{JsFn, JsResult, JsVal};

use crate::js::{call_fn_val, json_to_val, record};
use crate::machines::{Fetched, Item, Items, Ticket};

/// Single-copy pinned JS payload cached per `payload_generation` on a [`Resource`].
pub enum CachedPayload {
    /// `[items, rest]` pair when fetched with `items = true`.
    Items(JsVal),
    /// Parsed JS value when `items = false` and valid JSON; `.text` is exposed via a lazy getter.
    Json(JsVal),
    /// Raw JS string when `items = false` and the body is not valid JSON (`.json` is `null`).
    Text(JsVal),
}

/// Pinned JS value paired with the `payload_generation` it was built from.
pub struct CachedResource {
    pub payload_generation: i64,
    pub payload: CachedPayload,
}

impl CachedResource {
    fn vm_id(&self) -> u64 {
        match &self.payload {
            CachedPayload::Items(v) | CachedPayload::Json(v) | CachedPayload::Text(v) => v.vm_id(),
        }
    }

    fn matches(&self, payload_generation: i64, vm_id: u64) -> bool {
        self.payload_generation == payload_generation && self.vm_id() == vm_id
    }
}

/// Explicit lifecycle of a [`Resource`]'s Rust [`Body`](crate::machines::Body) relative to `value`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BodyPresence {
    #[default]
    Held,
    /// Rust `Body::items` or `Body::text` for `payload_generation` was released after pinning in VM.
    DroppedInVm(i64),
}

/// A cached server read (`Server.Resource`): its ticket, single-copy pinned JS value, and LRU metadata.
#[derive(Default)]
pub struct Resource {
    pub ticket: Ticket,
    pub value: Option<CachedResource>,
    pub body_state: BodyPresence,
    payload_bytes: usize,
    pub last_access: u64,
    pub last_touched: Option<rune::time::Instant>,
}

impl Resource {
    /// Approximate retained footprint (raw payload bytes, doubled when pinned as a JS object graph).
    pub fn approx_bytes(&self) -> usize {
        if matches!(self.value, Some(CachedResource { payload: CachedPayload::Json(_), .. })) {
            self.payload_bytes.saturating_mul(2)
        } else {
            self.payload_bytes
        }
    }

    /// Whether the current ticket body's Rust payload was already dropped after VM materialization.
    pub fn is_payload_dropped(&self) -> bool {
        self.ticket.body().is_some_and(|b| {
            (b.has_items && b.items.is_none())
                || self.body_state == BodyPresence::DroppedInVm(b.payload_generation)
        })
    }

    /// Resets VM-pinned state during `Half::adopt`, returning `true` if the entry should remain.
    /// Drops consumed `Ready`/`Failed` entries uniformly (`Items`, `Json`, `Text`) so ghost
    /// `payload_bytes` never persist across hot-reloads; for an in-flight `Loading` entry whose
    /// `last` payload was consumed, clears `last` and resets byte accounting while keeping the fetch.
    pub fn reset_for_adopt(&mut self) -> bool {
        self.value = None;
        if !self.is_payload_dropped() {
            return true;
        }
        match &mut self.ticket {
            Ticket::Loading { last, .. } => {
                *last = None;
                self.body_state = BodyPresence::Held;
                self.payload_bytes = 0;
                true
            }
            _ => false,
        }
    }

    /// Belt-and-suspenders recovery when an adopted VM reads an entry whose `value` was cleared
    /// after its Rust payload was released: clears stale `last` on a load or resets to `Empty`.
    pub fn prepare_adopted_read(&mut self, vm_id: u64) {
        let Some(pg) = self.ticket.body().map(|b| b.payload_generation) else { return };
        if !self.is_payload_dropped() || self.value.as_ref().is_some_and(|c| c.matches(pg, vm_id)) {
            return;
        }
        match &mut self.ticket {
            Ticket::Loading { last, .. } => *last = None,
            _ => self.ticket = Ticket::Empty,
        }
        self.value = None;
        self.body_state = BodyPresence::Held;
        self.payload_bytes = 0;
    }

    /// Drops an obsolete pinned JS value and records payload bytes when a new payload generation lands.
    pub fn on_land(&mut self, prev_payload_gen: Option<i64>, landed_bytes: Option<usize>) {
        if self.ticket.body().map(|b| b.payload_generation) != prev_payload_gen {
            self.value = None;
            self.body_state = BodyPresence::Held;
            self.payload_bytes = landed_bytes.unwrap_or(0);
        }
    }

    /// Records the latest read/land tick and timestamp for LRU eviction ordering.
    pub fn touch(&mut self, tick: u64, now: rune::time::Instant) {
        self.last_access = tick;
        self.last_touched = Some(now);
    }
}

fn empty_rc_str() -> Rc<str> {
    thread_local! {
        static EMPTY: Rc<str> = Rc::from("");
    }
    EMPTY.with(Rc::clone)
}

fn approx_json_bytes(v: &serde_json::Value) -> usize {
    match v {
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => 16,
        serde_json::Value::String(s) => 24usize.saturating_add(s.len()),
        serde_json::Value::Array(a) => a
            .iter()
            .fold(24usize, |acc, item| acc.saturating_add(approx_json_bytes(item))),
        serde_json::Value::Object(m) => m.iter().fold(32usize, |acc, (k, val)| {
            acc.saturating_add(24).saturating_add(k.len()).saturating_add(approx_json_bytes(val))
        }),
    }
}

/// Estimates the byte size of a freshly fetched [`Fetched`] response body.
pub fn approx_fetched_bytes(f: &Fetched) -> usize {
    match &f.items {
        Some(items) => items
            .list
            .iter()
            .fold(0usize, |acc, i| {
                acc.saturating_add(64)
                    .saturating_add(i.id.len())
                    .saturating_add(i.kind.len())
                    .saturating_add(i.text.len())
            })
            .saturating_add(approx_json_bytes(&items.rest)),
        None => f.text.len(),
    }
}

// `.text` on JSON responses is canonicalized lazily via `JSON.stringify` (`serde_json`'s
// `preserve_order` preserves server key order; no bundled plugin reads `.text` on JSON resources).
// Captures `JSON.stringify` once at helper init, memoizes in a closure variable so
// `Object.freeze(res)` never throws on read, and exposes a setter for strict-mode assignment.
#[cfg(not(target_arch = "wasm32"))]
const LAZY_RESOURCE_TEXT_JS: &str = r#"
return (function(stringify) {
  return function(obj, value) {
    let hasText = false;
    let cached;
    Object.defineProperty(obj, "text", {
      enumerable: true,
      configurable: true,
      get() {
        if (!hasText) {
          cached = stringify(value);
          hasText = true;
        }
        return cached;
      },
      set(v) {
        cached = v;
        hasText = true;
      },
    });
  };
})(JSON.stringify);
"#;

#[derive(Clone)]
struct LazyResourceText(JsFn);

fn attach_json(ctx: &mut HostCtx<'_>, out: Val, value: Val) -> JsResult<()> {
    let k_json = ctx.key("json");
    ctx.obj_set(out, k_json, value);
    let helper = match ctx.get_user_data::<LazyResourceText>() {
        Some(h) => h.0.val(ctx),
        None => {
            #[cfg(not(target_arch = "wasm32"))]
            let fn_val =
                crate::chunk::eval(ctx, "=opencode.resource_text", LAZY_RESOURCE_TEXT_JS)?;
            #[cfg(target_arch = "wasm32")]
            let fn_val = crate::chunk::eval_precompiled(ctx, "=opencode.resource_text")?;
            if let Some(pin) = JsFn::pin(ctx, fn_val) {
                ctx.set_user_data(LazyResourceText(pin));
            }
            fn_val
        }
    };
    let _ = call_fn_val(ctx, helper, Val::UNDEFINED, &[out, value])?;
    Ok(())
}

fn attach_items(ctx: &mut HostCtx<'_>, out: Val, decoded_val: Val) {
    if ctx.array_len(decoded_val) == Some(2) {
        let items = ctx.array_get(decoded_val, 0).unwrap_or(Val::NULL);
        let json = ctx.array_get(decoded_val, 1).unwrap_or(Val::NULL);
        let (k_items, k_json) = (ctx.key("items"), ctx.key("json"));
        ctx.obj_set(out, k_items, items);
        ctx.obj_set(out, k_json, json);
    } else {
        let k_json = ctx.key("json");
        ctx.obj_set(out, k_json, decoded_val);
    }
}

/// Converts a [`Resource`]'s current state into a JS `ServerResource` object, keeping at most one
/// copy of the payload pinned in the adopted VM (`Items`, `Json` with lazy `.text`, or raw `Text`)
/// and releasing the duplicate Rust `Body::items` / `Body::text` immediately once pinned.
/// Un-adopted VMs (tentative hot-reload setup) never clobber the adopted pin or consume Rust data.
pub fn resource_value(ctx: &mut HostCtx<'_>, r: &mut Resource, adopted: bool) -> JsResult<Val> {
    let (status, error) = match &r.ticket {
        Ticket::Empty | Ticket::Loading { .. } => ("loading", None),
        Ticket::Ready { .. } => ("ready", None),
        Ticket::Failed { error, .. } => ("error", Some(error.as_str())),
    };
    let Some((generation, payload_generation)) =
        r.ticket.body().map(|b| (b.generation, b.payload_generation))
    else {
        let out = record(ctx, 5, |o| {
            o.str("status", status);
            o.opt_str("error", error);
            o.int("generation", 0);
        });
        let k = ctx.key("text");
        let empty = ctx.new_str("");
        ctx.obj_set(out, k, empty);
        return Ok(out);
    };
    let vm_id = ctx.vm_id();
    let hit = r.value.as_ref().is_some_and(|c| c.matches(payload_generation, vm_id));
    if !hit && r.is_payload_dropped() {
        return Ok(record(ctx, 3, |o| {
            o.str("status", "loading");
            o.int("generation", 0);
            o.str("text", "");
        }));
    }
    let out = record(ctx, 5, |o| {
        o.str("status", status);
        o.opt_str("error", error);
        o.int("generation", generation);
    });
    if hit && let Some(cached) = &r.value {
        match &cached.payload {
            CachedPayload::Items(pin) => attach_items(ctx, out, pin.val(ctx)),
            CachedPayload::Json(pin) => attach_json(ctx, out, pin.val(ctx))?,
            CachedPayload::Text(pin) => {
                let (k_text, k_json) = (ctx.key("text"), ctx.key("json"));
                ctx.obj_set(out, k_text, pin.val(ctx));
                ctx.obj_set(out, k_json, Val::NULL);
            }
        }
        return Ok(out);
    }
    enum Built { Items(Val), Json(Val), Text(Val) }
    let built = {
        let Some(body) = r.ticket.body() else { return Ok(out) };
        match &body.items {
            Some(items) => {
                let list_val = items_value(ctx, &items.list);
                let rest_val = json_to_val(ctx, &items.rest);
                Built::Items(ctx.new_array_from(&[list_val, rest_val]))
            }
            None => match serde_json::from_str::<serde_json::Value>(&body.text) {
                Ok(v) => Built::Json(json_to_val(ctx, &v)),
                Err(_) => Built::Text(ctx.new_str(&body.text)),
            },
        }
    };
    if adopted {
        let val = match built { Built::Items(v) | Built::Json(v) | Built::Text(v) => v };
        if let Some(pin) = JsVal::pin(ctx, val) {
            let payload = match built {
                Built::Items(_) => CachedPayload::Items(pin),
                Built::Json(_) => CachedPayload::Json(pin),
                Built::Text(_) => CachedPayload::Text(pin),
            };
            r.value = Some(CachedResource { payload_generation, payload });
            if let Some(body_mut) = r.ticket.body_mut() {
                match built {
                    Built::Items(_) => body_mut.items = None,
                    Built::Json(_) | Built::Text(_) => body_mut.text = empty_rc_str(),
                }
            }
            r.body_state = BodyPresence::DroppedInVm(payload_generation);
        }
    }
    match built {
        Built::Items(v) => attach_items(ctx, out, v),
        Built::Json(v) => attach_json(ctx, out, v)?,
        Built::Text(v) => {
            let (k_text, k_json) = (ctx.key("text"), ctx.key("json"));
            ctx.obj_set(out, k_text, v);
            ctx.obj_set(out, k_json, Val::NULL);
        }
    }
    Ok(out)
}

/// An answer's listed items (`{ "data": [...] }` or `[...]`), each with its `id`, `type`,
/// `time.created` and JSON, and the rest of the answer; `None` for an answer that lists none.
pub fn split_items(text: &str) -> Option<Items> {
    let mut v: serde_json::Value = serde_json::from_str(text).ok()?;
    let list = match &mut v {
        serde_json::Value::Array(list) => std::mem::take(list),
        serde_json::Value::Object(o) => match o.shift_remove("data") {
            Some(serde_json::Value::Array(list)) => list,
            _ => return None,
        },
        _ => return None,
    };
    let list = list
        .iter()
        .map(|m| Item {
            id: m["id"].as_str().unwrap_or("").to_owned(),
            kind: m["type"].as_str().unwrap_or("").to_owned(),
            created: m["time"]["created"].as_f64(),
            text: m.to_string(),
        })
        .collect();
    Some(Items { list, rest: v })
}

fn items_value(ctx: &mut HostCtx<'_>, items: &[Item]) -> Val {
    let entries: Vec<Val> = items
        .iter()
        .map(|item| {
            record(ctx, 4, |e| {
                e.str("id", &item.id);
                e.str("kind", &item.kind);
                if let Some(at) = item.created {
                    e.num("created", at);
                }
                e.str("text", &item.text);
            })
        })
        .collect();
    ctx.new_array_from(&entries)
}

/// Per-plugin-half byte ceiling for inactive `Server.Resource` entries (raw or estimated JS size).
pub const RESOURCE_BYTE_BUDGET: usize = 16 * 1024 * 1024;
/// Per-plugin-half entry cap for inactive `Server.Resource` entries (bounds small non-session URLs).
pub const RESOURCE_MAX_ENTRIES: usize = 64;
/// Grace window protecting resources touched during the current render or multi-page walk.
const RESOURCE_ACTIVE_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// Returns a monotonic per-thread tick for ordering `Server.Resource` LRU eviction.
pub fn next_resource_tick() -> u64 {
    thread_local! {
        static TICK: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    TICK.with(|c| {
        let next = c.get().wrapping_add(1);
        c.set(next);
        next
    })
}

fn resource_key_session(key: &str) -> Option<&str> {
    let path = key.split_once('\n').map_or(key, |(_, p)| p);
    let sid = path.strip_prefix("/api/session/").and_then(|r| r.split(['/', '?']).next())?;
    (!sid.is_empty() && !matches!(sid, "active" | "status")).then_some(sid)
}

/// Evicts oldest inactive `Server.Resource` entries when a plugin half exceeds its byte or entry
/// cap, protecting `protect_key`, in-flight fetches, active render bursts, still-referenced
/// non-session resources, and mounted surfaces of both `active_session` and `panel_session` (so
/// subagent side-panels and >16 MiB live surfaces never enter a refetch-evict loop).
pub fn evict_resources_lru(
    map: &mut std::collections::HashMap<String, Resource>,
    protect_key: &str,
    active_session: Option<&str>,
    panel_session: Option<&str>,
    is_referenced: impl Fn(&str) -> bool,
    now: rune::time::Instant,
) {
    let mut total_bytes = map.values().fold(0usize, |acc, r| acc.saturating_add(r.approx_bytes()));
    if total_bytes <= RESOURCE_BYTE_BUDGET && map.len() <= RESOURCE_MAX_ENTRIES {
        return;
    }
    let mut victims: Vec<(u8, u64, usize, String)> = Vec::new();
    for (k, r) in map.iter() {
        if k == protect_key || matches!(r.ticket, Ticket::Loading { .. }) {
            continue;
        }
        let age = r.last_touched.map(|t| now.saturating_duration_since(t));
        if age.is_some_and(|d| d < RESOURCE_ACTIVE_GRACE) {
            continue;
        }
        let tier = if !is_referenced(k.as_str()) {
            0
        } else {
            match resource_key_session(k) {
                Some(sid) if Some(sid) != active_session && Some(sid) != panel_session => 1,
                _ => continue,
            }
        };
        victims.push((tier, r.last_access, r.approx_bytes(), k.clone()));
    }
    // Key as the final tie-breaker so equal (tier, tick) victims evict in a deterministic order.
    victims.sort_unstable_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)).then_with(|| a.3.cmp(&b.3)));
    for (_, _, bytes, key) in victims {
        if total_bytes <= RESOURCE_BYTE_BUDGET && map.len() <= RESOURCE_MAX_ENTRIES {
            break;
        }
        if map.remove(&key).is_some() {
            total_bytes = total_bytes.saturating_sub(bytes);
        }
    }
}
