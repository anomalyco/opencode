//! Apply picker catalog transitions to the host and project the active directory's lists.

use std::borrow::Cow;
use std::time::Duration;

use rune::Tx;
use rune::machine::{Attempt, Effects};
use rune::time::Instant;
use serde_json::Value;

use super::wire::{extract_list, resolve_reply};
use super::{
    CatalogEffect, CatalogEvent, CatalogSlot, PickerList, PickerRead, PickerReadReply, PickerReads,
    PreparsedCatalog, SyncActiveStamp, canonical_dir, step_catalog,
};
use crate::list_intern::StoredList;
use crate::{ConnectHost, ConnectJob, ConnectRequest};

/// Installs an off-UI parsed `Providers` or `Integrations` catalog into `Catalogs` for
/// `(server, dir)` (and optional canonical alias `canon`), evicting aligned `PickerReads` slots.
fn install_catalog_preparsed(host: &mut dyn ConnectHost, list: PickerList, dir: &str, canon: Option<&str>, catalog: PreparsedCatalog) -> bool {
    let (server, dir, canon) = (host.server_key(), (!dir.is_empty()).then_some(dir), canon.filter(|c| !c.is_empty()));
    let evicted = match catalog {
        PreparsedCatalog::Providers(items) => host.catalogs_mut().store_providers(&server, dir, canon, items),
        PreparsedCatalog::Integrations(items) => host.catalogs_mut().store_interned_integrations(&server, dir, canon, items),
        PreparsedCatalog::None => return false,
    };
    drop_evicted(host, list, &evicted);
    true
}

fn projection_dir(host: &dyn ConnectHost) -> Cow<'_, str> {
    match crate::connect_target_dir(host) {
        Some(dir) => Cow::Borrowed(dir.unwrap_or_default()),
        None => host.agent_directory_ref().unwrap_or(Cow::Borrowed("")),
    }
}

/// Projects the active directory's resolved list for `list` (falling back to server default `""`)
/// onto the host's picker state when its `content_id` differs from what was last projected.
/// Callers must follow any `true` return with `host.finish_picker_batch()`.
fn project_list(host: &mut dyn ConnectHost, list: PickerList, fresh: Option<(u64, &Value)>) -> bool {
    if list == PickerList::Integrations {
        return false;
    }
    let (stored, already_projected) = {
        let dir = projection_dir(host);
        let cat = host.picker_reads().catalog(list);
        let Some(stored) = cat.effective_list(&dir) else {
            return false;
        };
        let already_projected = cat.projected_cid == stored.content_id;
        if already_projected
            && (list != PickerList::Config || host.has_config_content_id(stored.content_id))
        {
            return false;
        }
        (stored.clone(), already_projected)
    };
    if already_projected {
        // Per-server picker state already matches `stored.content_id`, but process-global config
        // options still belong to another server; resync them without re-projecting pickers.
        if stored
            .with_str(|raw| host.sync_config_options_str(stored.content_id, raw))
            .is_none()
        {
            host.sync_config_options_str(stored.content_id, "[]");
        }
        return false;
    }
    if let Some((fresh_cid, fresh_val)) = fresh
        && fresh_cid == stored.content_id
    {
        host.apply_picker_list(list, stored.content_id, fresh_val);
    } else if !host.try_apply_cached_picker_list(list, stored.content_id)
        && stored
            .with_str(|raw| host.apply_picker_list_str(list, stored.content_id, raw))
            .is_none()
    {
        host.apply_picker_list_str(list, stored.content_id, "[]");
    }
    host.picker_reads_mut().catalog_mut(list).projected_cid = stored.content_id;
    true
}

fn dispatch_effects(
    host: &mut dyn ConnectHost,
    list: PickerList,
    effects: Effects<CatalogEffect>,
    fresh: Option<&Value>,
    mut tx: Option<&mut Tx>,
) -> (bool, bool) {
    let (mut changed, mut armed) = (false, false);
    for effect in effects {
        match effect {
            CatalogEffect::Fetch { dir, attempt, read } => request(host, attempt, list, dir, read),
            CatalogEffect::WakeAfter(delay) => {
                armed = true;
                if let Some(tx) = tx.as_deref_mut() {
                    tx.wake_after(delay);
                }
            }
            CatalogEffect::Changed(cid) => changed |= project_list(host, list, fresh.map(|v| (cid, v))),
        }
    }
    (changed, armed)
}

fn finish_projection(host: &mut dyn ConnectHost, tx: Option<&mut Tx>) {
    host.finish_picker_batch();
    if let Some(tx) = tx {
        tx.instant();
        host.on_models_changed(tx);
    }
}

fn run_effects(host: &mut dyn ConnectHost, list: PickerList, effects: Effects<CatalogEffect>, fresh: Option<&Value>, mut tx: Option<&mut Tx>) -> bool {
    let (changed, _) = dispatch_effects(host, list, effects, fresh, tx.as_deref_mut());
    if changed {
        finish_projection(host, tx);
    }
    changed
}

pub(super) fn clear_missing_recovery(reads: &mut PickerReads) {
    if !reads.missing_recovery.is_empty() {
        reads.missing_recovery.clear();
        reads.missing_recovery.shrink_to_fit();
        reads.rev = reads.rev.wrapping_add(1);
    }
}

pub(super) fn is_catalog_settling(reads: &PickerReads, dir: &str) -> bool {
    [PickerList::Providers, PickerList::Models].into_iter().any(|list| {
        let cat = reads.catalog(list);
        if let Some(slot) = cat.slots.get(dir) {
            slot.is_in_flight()
        } else if !dir.is_empty() {
            cat.slots.get("").is_some_and(CatalogSlot::is_in_flight)
        } else {
            false
        }
    })
}

/// Syncs `PickerCatalog::catalog_settling` from link health and in-flight `Providers`/`Models`
/// reads for the active directory.
pub fn sync_settling(host: &mut dyn ConnectHost) {
    let settling = !host.link_online() || {
        let dir = projection_dir(host);
        host.picker_reads().is_catalog_settling(dir.as_ref())
    };
    host.set_catalog_settling(settling);
}

fn step_and_run(host: &mut dyn ConnectHost, list: PickerList, event: CatalogEvent<'_>, fresh: Option<&Value>, tx: Option<&mut Tx>) {
    let effects = step_catalog(host.picker_reads_mut().catalog_mut(list), event);
    run_effects(host, list, effects, fresh, tx);
    sync_settling(host);
}

/// Applies the launch read's `[providers, config, models, agents]` replies (staged off-UI tickets
/// from `fetch_boot_staged` or legacy raw JSON values) to each catalog's server-default (`""`)
/// fallback slot and schedules retries for any list that didn't arrive.
pub fn first(host: &mut dyn ConnectHost, replies: [Option<Value>; 4]) {
    let now = Instant::now();
    for (list, reply) in PickerList::ALL.into_iter().zip(replies) {
        let (stored, canon, catalog, fresh) = match resolve_reply(list, reply) {
            Some(p) => (Some(p.stored), p.canon, p.catalog, p.fresh),
            None => (None, None, PreparsedCatalog::None, None),
        };
        if stored.is_some() {
            install_catalog_preparsed(host, list, "", canon.as_deref(), catalog);
        }
        let payload = stored.map(|s| (s, canon.as_deref()));
        step_and_run(host, list, CatalogEvent::BootReply { reply: payload, now }, fresh.as_ref(), None);
    }
}

/// Refreshes the specified catalog `lists` against the active server immediately (e.g. Tier-1 boot
/// catalogs `PickerList::ALL` after Tier-0 connect), including the active directory's
/// location-scoped reads.
pub fn refresh_lists(host: &mut dyn ConnectHost, lists: &[PickerList]) {
    let active_dir = host.agent_directory_ref().map(Cow::into_owned);
    for &list in lists {
        step_and_run(host, list, CatalogEvent::Refresh { active_dir: active_dir.as_deref() }, None, None);
    }
}

/// Refreshes all catalogs against the active server immediately (reconnect / location recovery),
/// superseding any in-flight reads for the active directory.
pub fn refresh(host: &mut dyn ConnectHost) {
    refresh_lists(host, &PickerList::POLL_ALL);
}

/// Records the active server's default directory (`GET /api/location`) so reads against that
/// directory share the server-default (`""`) slot instead of firing duplicate GETs.
pub fn set_server_directory(host: &mut dyn ConnectHost, dir: &str) {
    if host.picker_reads_mut().set_server_dir(dir) {
        let server = host.server_key();
        host.catalogs_mut().invalidate_default(&server);
    }
}

/// One-shot empty-model recovery when initial `DefaultDirectory` arrives: skips while `Models`
/// is already in flight for the active target (or `""` when the target aliases the recorded server
/// default directory) so deferred Tier-1 boot reads are not duplicated or joined by a premature
/// `/api/integration` fetch. When `Models` is idle, refreshes any non-in-flight list in
/// `PickerList::POLL_ALL`.
pub fn refresh_if_models_idle(host: &mut dyn ConnectHost) {
    let active_dir = host.agent_directory_ref().map(Cow::into_owned);
    let target = active_dir.as_deref().filter(|d| !d.is_empty()).unwrap_or("");
    let covered = |reads: &PickerReads, list: PickerList| {
        reads.catalog(list).is_in_flight(target)
            || (reads.is_default_dir(target) && reads.catalog(list).is_in_flight(""))
    };
    if covered(host.picker_reads(), PickerList::Models) {
        return;
    }
    for list in PickerList::POLL_ALL {
        if !covered(host.picker_reads(), list) {
            step_and_run(host, list, CatalogEvent::Refresh { active_dir: active_dir.as_deref() }, None, None);
        }
    }
}

/// Refreshes the active directory's catalog slots in `lists` when they are missing, or when
/// their last completed load or failure is at least `max_age` old. In-flight (`Loading` /
/// `Debouncing`) slots stay untouched and existing cached lists remain visible while reloading.
pub fn refresh_if_stale(host: &mut dyn ConnectHost, lists: &[PickerList], max_age: Duration) -> bool {
    if !host.server_connected() {
        return false;
    }
    let dir = projection_dir(host).into_owned();
    let now = Instant::now();
    let mut started = false;
    for &list in lists {
        if !host.picker_reads().effective_needs_stale_refresh(list, &dir, max_age, now) {
            continue;
        }
        started = true;
        step_and_run(host, list, CatalogEvent::RefreshIfStale { dir: &dir, max_age, now }, None, None);
    }
    started
}

/// Triggers an immediate off-UI refresh of `Providers` and `Models` for the active directory when
/// `model_key` is absent from its currently loaded and projected catalog. Throttled strictly by
/// last recovery attempt per `(dir, model_key)` (never suppressed by a recent initial `loaded_at`)
/// while respecting in-flight reads and `Failed` slot cooldowns.
pub fn recover_missing_model(host: &mut dyn ConnectHost, model_key: &str, cooldown: Duration) -> bool {
    if !host.server_connected() || model_key.is_empty() {
        return false;
    }
    let dir = projection_dir(host).into_owned();
    let now = Instant::now();
    let lists = [PickerList::Providers, PickerList::Models];
    {
        let reads = host.picker_reads();
        if !reads.catalog(PickerList::Models).is_exact_loaded_and_projected(&dir)
            || !reads.can_recover_missing(&dir, model_key, cooldown, now)
        {
            return false;
        }
        let any_ready = lists.iter().any(|&list| {
            let cat = reads.catalog(list);
            !cat.is_in_flight(&dir) && !cat.is_recently_failed(&dir, cooldown, now)
        });
        if !any_ready {
            return false;
        }
    }
    host.picker_reads_mut().record_missing_recovery(&dir, model_key, cooldown, now);
    let mut started = false;
    for list in lists {
        let cat = host.picker_reads().catalog(list);
        if cat.is_in_flight(&dir) || cat.is_recently_failed(&dir, cooldown, now) {
            continue;
        }
        started = true;
        step_and_run(host, list, CatalogEvent::RefreshDir { dir: &dir }, None, None);
    }
    started
}

/// Handles an SSE `*.updated` / `credential.*` event: invalidates unaffected cached directories
/// for `loc` (`None` = locationless global update) and schedules a debounced refetch for the
/// active or default location when affected (`packages/client/src/solid/data.ts:346-356,1460-1528`).
/// Arms `tx.wake_after(...)` when provided so an idle window wakes up to fire the debounced GET.
pub fn on_updated(
    host: &mut dyn ConnectHost,
    list: PickerList,
    loc: Option<&str>,
    server_dir: Option<&str>,
    now: f64,
    tx: Option<&mut Tx>,
) -> bool {
    let active_dir = host.agent_directory_ref().map(Cow::into_owned);
    let effects = step_catalog(
        host.picker_reads_mut().catalog_mut(list),
        CatalogEvent::Updated { loc, active_dir: active_dir.as_deref(), server_dir, now },
    );
    let (changed, armed) = dispatch_effects(host, list, effects, None, tx);
    if changed {
        host.finish_picker_batch();
    }
    sync_settling(host);
    armed
}

/// Ensures the active composer directory's location-scoped providers, config, models, and agents
/// are loaded and projected onto the host's picker state. Runs on the active server in `poll_jobs`.
pub fn sync_active(host: &mut dyn ConnectHost, tx: &mut Tx) -> bool {
    ensure_active(host, &PickerList::ALL, false, tx)
}

/// Stamp-gated fast path for [`sync_active`]: returns `false` in O(1) with zero allocations
/// whenever `stamp` matches the last verified sync state on `host.picker_reads()`.
pub fn sync_active_stamped(host: &mut dyn ConnectHost, mut stamp: SyncActiveStamp, tx: &mut Tx) -> bool {
    let config_cid = host.picker_reads().catalog(PickerList::Config).projected_cid;
    if host.picker_reads().last_sync.get() == Some(stamp)
        && (config_cid == 0 || host.has_config_content_id(config_cid))
    {
        return false;
    }
    let changed = sync_active(host, tx);
    stamp.picker_reads_rev = host.picker_reads().rev();
    host.picker_reads().last_sync.set(Some(stamp));
    changed
}

/// Ensures only the active composer directory's agents are loaded and projected, optionally
/// retrying a `Failed` location (used when opening the agent picker or cycling agents).
pub fn ensure_active_agents(host: &mut dyn ConnectHost, force_retry: bool, tx: &mut Tx) -> bool {
    ensure_active(host, &[PickerList::Agents], force_retry, tx)
}

/// Ensures each catalog in `lists` is loaded and projected for the active composer directory,
/// optionally retrying `Failed` slots when `force_retry` is true.
pub fn ensure_active(host: &mut dyn ConnectHost, lists: &[PickerList], force_retry: bool, tx: &mut Tx) -> bool {
    if !host.server_connected() {
        return false;
    }
    let dir = {
        let borrowed = projection_dir(host);
        let dir_ref: &str = borrowed.as_ref();
        let reads = host.picker_reads();
        let any_list = lists.iter().any(|&list| {
            let cat = reads.catalog(list);
            reads.effective_needs_ensure(list, dir_ref, force_retry)
                || cat.needs_project(dir_ref)
                || (list == PickerList::Config
                    && cat
                        .effective_list(dir_ref)
                        .is_some_and(|s| !host.has_config_content_id(s.content_id)))
        });
        let need_integrations = force_retry
            && !dir_ref.is_empty()
            && lists.contains(&PickerList::Providers)
            && !host.catalogs().has_exact_integrations(&host.server_key(), Some(dir_ref))
            && reads.effective_needs_ensure(PickerList::Integrations, dir_ref, false);
        if !any_list && !need_integrations {
            return false;
        }
        borrowed.into_owned()
    };
    let mut changed = false;
    for &list in lists {
        let (need_ensure, need_project) = {
            let reads = host.picker_reads();
            let cat = reads.catalog(list);
            let need_config_sync = list == PickerList::Config
                && cat
                    .effective_list(&dir)
                    .is_some_and(|s| !host.has_config_content_id(s.content_id));
            (reads.effective_needs_ensure(list, &dir, force_retry), cat.needs_project(&dir) || need_config_sync)
        };
        if !need_ensure && !need_project {
            continue;
        }
        if need_ensure {
            let effects = step_catalog(
                host.picker_reads_mut().catalog_mut(list),
                CatalogEvent::Ensure { dir: &dir, force_retry },
            );
            changed |= dispatch_effects(host, list, effects, None, Some(tx)).0;
        }
        changed |= project_list(host, list, None);
    }
    // Refetch `Integrations` when opening the model picker on a directory evicted from `Catalogs`.
    if force_retry && !dir.is_empty() && lists.contains(&PickerList::Providers) {
        let server = host.server_key();
        if !host.catalogs().has_exact_integrations(&server, Some(&dir))
            && host.picker_reads().effective_needs_ensure(PickerList::Integrations, &dir, false)
        {
            step_and_run(host, PickerList::Integrations, CatalogEvent::Ensure { dir: &dir, force_retry: false }, None, Some(tx));
        }
    }
    if changed {
        finish_projection(host, Some(tx));
    }
    sync_settling(host);
    changed
}

/// Drops non-in-flight `PickerReads` slots evicted from `Catalogs` so both caches stay aligned.
pub(crate) fn drop_evicted(host: &mut dyn ConnectHost, list: PickerList, keys: &[String]) {
    let cat = host.picker_reads_mut().catalog_mut(list);
    for key in keys.iter().filter(|k| !k.is_empty()) {
        if !cat.slots.get(key).is_some_and(CatalogSlot::is_in_flight) {
            cat.remove_slot(key);
            cat.last_sent.remove(key);
        }
    }
}

/// Drops cached non-default slots after a server-default credential mutation sync.
pub(crate) fn invalidate_non_default(host: &mut dyn ConnectHost) {
    for list in [PickerList::Integrations, PickerList::Providers, PickerList::Models] {
        host.picker_reads_mut().catalog_mut(list).retain_locations(str::is_empty);
    }
}

/// Records a raw-`Value` catalog sync reply into `dir`'s slot and projects when active/fallback.
pub(crate) fn seed(host: &mut dyn ConnectHost, list: PickerList, dir: Option<&str>, reply: &Value) {
    let Some(raw) = extract_list(Some(reply)) else { return };
    let stored = StoredList::intern(list, raw);
    let canon = canonical_dir(Some(reply));
    let now = Instant::now();
    step_and_run(host, list, CatalogEvent::Seed { dir: dir.unwrap_or_default(), stored, canon, now }, Some(raw), None);
}

/// Records an off-UI pre-interned catalog into `dir`'s slot with zero UI-thread JSON work.
pub(crate) fn seed_preparsed(host: &mut dyn ConnectHost, list: PickerList, dir: Option<&str>, stored: StoredList, canon: Option<&str>) {
    let now = Instant::now();
    step_and_run(host, list, CatalogEvent::Seed { dir: dir.unwrap_or_default(), stored, canon, now }, None, None);
}

/// Dispatches any coalesced catalog reads whose deadline has elapsed and schedules the next wake.
pub fn poll(host: &mut dyn ConnectHost, now: f64, tx: &mut Tx) {
    if !host.picker_reads().has_debouncing() { return; }
    for list in PickerList::POLL_ALL {
        if host.picker_reads().catalog(list).debouncing_count == 0 { continue; }
        step_and_run(host, list, CatalogEvent::Tick { now }, None, Some(tx));
    }
}

fn request(host: &mut dyn ConnectHost, generation: Attempt, list: PickerList, dir: Option<String>, read: PickerRead) {
    host.spawn_job(ConnectJob::Server { delay: read.delay(), request: ConnectRequest::PickerRead { generation, list, dir, read } });
}

pub(crate) fn apply(host: &mut dyn ConnectHost, reply: PickerReadReply, tx: &mut Tx) {
    let PickerReadReply { generation, list, dir, read, value, client_error } = reply;
    let slot = dir.as_deref().unwrap_or_default();
    let (stored_opt, canon, catalog, fresh) = match resolve_reply(list, value) {
        Some(p) => (Some(p.stored), p.canon, p.catalog, p.fresh),
        None => (None, None, PreparsedCatalog::None, None),
    };
    let payload = stored_opt.map(|s| (s, canon.as_deref()));
    let connected = host.server_connected();
    let clock = host.clock();
    let now = Instant::now();
    let effects = step_catalog(
        host.picker_reads_mut().catalog_mut(list),
        CatalogEvent::Reply { dir: slot, attempt: generation, read, payload, client_error, connected, now, clock },
    );
    let landed = match &effects {
        Effects::None => false,
        Effects::One(e) => matches!(e, CatalogEffect::Changed(_)),
        Effects::Two(a, b) => matches!(a, CatalogEffect::Changed(_)) || matches!(b, CatalogEffect::Changed(_)),
        Effects::Many(v) => v.iter().any(|e| matches!(e, CatalogEffect::Changed(_))),
    };
    let alias = canon.as_deref().filter(|c| {
        !c.is_empty() && *c != slot && !host.picker_reads().catalog(list).slots.get(*c).is_some_and(CatalogSlot::is_in_flight)
    });
    let catalog_updated = landed && install_catalog_preparsed(host, list, slot, alias, catalog);
    let projected = run_effects(host, list, effects, fresh.as_ref(), Some(tx));
    sync_settling(host);
    if catalog_updated {
        if !projected { tx.instant(); }
        let server = host.server_key();
        host.on_catalogs_changed(&server, tx);
    }
    // Home's provider tip (`home::tip`) waits on default-location integrations when only free
    // OpenCode models are present; deferred launches skip boot-time `sync_catalogs`, so fetch
    // `/api/integration` lazily once `Models` lands with no non-free models.
    if landed
        && list == PickerList::Models
        && host.server_connected()
        && !host.models().iter().any(|m| m.provider() != "opencode" || !m.free())
    {
        let server = host.server_key();
        let targets: &[&str] = if slot.is_empty() || host.picker_reads().is_default_dir(slot) { &[""] } else { &[slot, ""] };
        for &target in targets {
            let loc = (!target.is_empty()).then_some(target);
            let reads = host.picker_reads();
            let slot_is_default = reads.is_default_dir(slot);
            let has_exact = host.catalogs().has_exact_integrations(&server, loc)
                || (target.is_empty()
                    && ((slot_is_default && host.catalogs().has_exact_integrations(&server, Some(slot)))
                        || reads.default_dir().is_some_and(|d| host.catalogs().has_exact_integrations(&server, Some(d)))));
            let covered_by_explicit = target.is_empty()
                && reads.is_default_alias_covered(PickerList::Integrations, false);
            if !has_exact
                && !covered_by_explicit
                && reads.effective_needs_ensure(PickerList::Integrations, target, false)
            {
                step_and_run(host, PickerList::Integrations, CatalogEvent::Ensure { dir: target, force_retry: false }, None, Some(tx));
            }
        }
    }
}
