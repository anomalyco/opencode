//! Desktop host facade for `opencode-feature-plugin-dormancy` (`features/plugin-dormancy`).
//!
//! All dormancy policy, periodic active-window sweeps, page-scoped Settings wakes, and quiescent
//! poll gating live in `opencode-feature-plugin-dormancy` behind
//! [`opencode_feature_plugin_dormancy::dormant::host::PluginDormancyHost`]; this facade and
//! [`adapter`] keep [`Dormant`] field layout, [`ActiveSleep`], [`PLUGIN_POLL_STATE`],
//! storage/`event_wakes` forwarding, and every external `plugin_host::runtime::dormant::*`
//! signature unchanged.

// `deny` instead of `forbid`: child module `split` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

mod adapter;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) mod split;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[cfg(feature = "perf-monitor")]
use opencode_feature_plugin_dormancy::dormant::host;
use opencode_plugin_runtime::audio::CaptureLevel;
#[cfg(feature = "perf-monitor")]
use opencode_plugin_runtime::dormant::json_value_bytes;
pub use opencode_plugin_runtime::dormant::{Asleep, Record, Wait, Why};
use opencode_plugin_runtime::dormant::{Records, RecordsEvent, parse_records};
#[cfg(feature = "perf-monitor")]
use opencode_runtime::machines::plugin_warmth::btree_key_bytes;
use opencode_runtime::machines::plugin_warmth;
use rune::Tx;
use serde_json::Value;

pub(in crate::plugin_host) use opencode_feature_plugin_dormancy::dormant::core::code_block_languages;
pub(in crate::plugin_host) use opencode_feature_plugin_dormancy::dormant::core::launcher_needs_with;

use super::dormant_sweep;
use super::event_wakes;
pub(crate) use super::event_wakes::{
    buffer_deferred_event, bump_goal_epoch, composer_pill_needs_wake, goal_epoch, goal_needs_wake,
    invalidate_goal_server, launchers_visible, note_badge_scope, on_server_event,
    prune_mismatched_badges, wake_for_pane,
};
use super::plugin::Contribs;
pub use super::poll_state::DormantReadiness;
use super::poll_state::{DormantWake, PluginPollSlot};
use crate::App;
use crate::plugin_host::{PluginHost, tasks};

/// Where the records are: a state row in a namespace the boot record carries whole.
pub(super) const RECORDS: (&str, &str) = (crate::storage::DEV, "plugins.contributions");

/// Registered in `PluginHostFeature::register`.
pub(crate) static PLUGIN_POLL_STATE: opencode_kernel::Slot<PluginPollSlot> = opencode_kernel::Slot::new();

/// Desktop wrapper over [`plugin_warmth::ActiveSleep`] binding `goal` dormancy and badge-scope sizing.
#[derive(Default)]
pub(super) struct ActiveSleep(plugin_warmth::ActiveSleep<event_wakes::GoalDormancy>);

impl Deref for ActiveSleep {
    type Target = plugin_warmth::ActiveSleep<event_wakes::GoalDormancy>;
    fn deref(&self) -> &Self::Target { &self.0 }
}

impl ActiveSleep {
    fn forget(&self, id: &str) {
        self.0.forget(id, |g| { g.step(event_wakes::GoalEvent::Clear); });
    }

    #[cfg(feature = "perf-monitor")]
    fn estimated_bytes(&self) -> usize {
        self.0.estimated_bytes(event_wakes::GoalDormancy::estimated_bytes, event_wakes::badge_scopes_bytes)
    }
}

/// The window's dormant plugins and the records file as this window read it.
#[derive(Default)]
pub struct Dormant {
    pub asleep: BTreeMap<String, Asleep>,
    /// Every record read or made this launch; written back when one changed.
    pub(super) records: Records,
    /// Events kept for a plugin that started, handed to it at the next poll: `(server_id, ty, data)`.
    pub catch_up: BTreeMap<String, Vec<(String, String, Arc<Value>)>>,
    /// Wake requests queued by views of this window since the last poll.
    pub(super) asked: RefCell<Vec<(String, Wait)>>,
    /// Count of settings-open retries for bundled settings plugins killed by a startup watchdog.
    pub(super) watchdog_retries: BTreeMap<String, u8>,
    /// Periodic active-window dormancy cadence and per-plugin warmth table.
    pub(super) active: ActiveSleep,
    /// Off-thread precompile state for speculative wakes (cleared on wake/doze/forget).
    pub(super) precompile: super::precompile::Precompiler,
    /// Per-instance keyed wake state machine for deferred `Wait::Idle` / hold deadlines.
    pub(super) idle_wake: DormantWake,
}

impl Dormant {
    pub(super) fn ensure_read(&mut self) {
        if self.records.is_unread() {
            let found = crate::storage::text(RECORDS.0, RECORDS.1).map(|t| parse_records(&t));
            #[cfg(target_arch = "wasm32")]
            let found = super::psbc_web::seed_prebaked(found);
            #[cfg(all(not(target_arch = "wasm32"), not(disk_builtins)))]
            let found = super::prebaked::seed(found);
            self.records.step(RecordsEvent::Loaded(found));
        }
    }

    /// [`Dormant::record`] of records already read ([`Dormant::ensure_read`]).
    pub fn kept(&self, id: &str, hash: &str) -> Option<&Record> {
        let locale = opencode_i18n::locale().id();
        self.records.get(id).filter(|r| r.hash == hash && r.locale == locale)
    }

    /// The record of built-in `id` for `hash`, in the current language.
    pub fn record(&mut self, id: &str, hash: &str) -> Option<Record> {
        self.ensure_read();
        let locale = opencode_i18n::locale().id();
        self.records.get(id).filter(|r| r.hash == hash && r.locale == locale).cloned()
    }

    pub(crate) fn clear_badge_scope(&self, id: &str) {
        self.active.clear_badge_scope(id);
    }

    /// Approximate heap bytes retained by dormant records, sleeping buffers, catch-up queues,
    /// warmth tables, and precompile metadata.
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn estimated_bytes(&self) -> usize {
        let mut total = self.records.estimated_bytes()
            .saturating_add(self.active.estimated_bytes())
            .saturating_add(self.precompile.estimated_bytes())
            .saturating_add(btree_key_bytes(&self.asleep))
            .saturating_add(btree_key_bytes(&self.catch_up))
            .saturating_add(btree_key_bytes(&self.watchdog_retries));
        for asleep in self.asleep.values() {
            total = total.saturating_add(asleep.estimated_bytes());
        }
        for evs in self.catch_up.values() {
            total = total.saturating_add(evs.capacity().saturating_mul(std::mem::size_of::<host::ServerEvent>()));
            for (srv, ty, data) in evs {
                total = total.saturating_add(srv.capacity()).saturating_add(ty.capacity()).saturating_add(json_value_bytes(data));
            }
        }
        if let Ok(asked) = self.asked.try_borrow() {
            total = total.saturating_add(asked.capacity().saturating_mul(std::mem::size_of::<(String, Wait)>()));
            for (id, _) in asked.iter() {
                total = total.saturating_add(id.capacity());
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            total = total.saturating_add(super::psbc_web::estimated_bytes());
        }
        total
    }
}

fn forget_old_file() {
    let Some(cache) = crate::dirs::cache() else { return };
    tasks::run(move || {
        for name in ["plugin-contributions.json", "plugin-contributions.json.tmp"] {
            std::fs::remove_file(cache.join(name)).ok();
        }
    });
}

/// Polls `images`, `videos`, and `audio` only when `media_wake_seq` advanced or a store has pending work.
pub(super) fn poll_media(plugins: &PluginHost) -> (bool, bool, Vec<CaptureLevel>, Vec<(String, u32)>) {
    let seq = plugins.media_wake_seq.load(Ordering::Acquire);
    let woke = plugins.last_media_wake_seq.replace(seq) != seq;
    let img_c = (woke || plugins.shared.images.borrow().has_pending()) && plugins.shared.images.borrow_mut().poll();
    let (vid_c, video_c) = if woke || plugins.shared.videos.borrow().has_pending() {
        let mut v = plugins.shared.videos.borrow_mut();
        (v.poll(), v.take_changed())
    } else { (false, Vec::new()) };
    let (aud_c, audio_lv) = if woke || plugins.shared.audio.borrow().has_pending() {
        let mut a = plugins.shared.audio.borrow_mut();
        (a.poll(), a.take_level_updates())
    } else { (false, Vec::new()) };
    (img_c, vid_c | aud_c, audio_lv, video_c)
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
mod eager {
    use std::sync::Arc;

    use opencode_feature_plugin_dormancy::dormant::core;
    use opencode_plugin_runtime::dormant::{Record, Why};
    use rune::Tx;
    use serde_json::Value;

    use super::super::plugin::Contribs;
    use super::super::poll_state::DormantReadiness;
    use super::adapter;
    use crate::App;
    use crate::plugin_host::PluginHost;

    #[inline] pub(super) fn note_started(app: &mut App, i: usize) { core::note_started(app, i); }
    #[inline] pub(super) fn save(app: &mut App) { core::save(app); }
    #[inline] pub(super) fn doze(app: &mut App, i: usize, record: Record, background: bool) { core::doze(app, i, record, background); }
    #[inline] pub(super) fn close(host: &PluginHost) { adapter::close(host); }
    #[inline] pub(super) fn each_app_half<R>(f: impl FnMut(&str, &Contribs) -> Option<R>) -> Vec<R> { adapter::each_app_half(f) }
    #[inline] pub(super) fn wake(app: &mut App, id: &str, why: Why) -> bool { core::wake(app, id, why) }
    #[inline] pub(super) fn forget(app: &mut App, id: &str) { core::forget(app, id); }
    #[inline] pub(super) fn wake_owners(app: &mut App, owns: impl Fn(&Contribs) -> bool) -> bool { core::wake_owners_with_id(app, &|_, _, c| owns(c)) }
    #[inline] pub(super) fn wake_signal(app: &mut App, signal: &str) -> bool { core::wake_signal(app, signal) }
    #[inline] pub(super) fn wake_kind(app: &mut App, kind: &str, fns: &[&str]) -> bool { core::wake_kind(app, kind, fns) }
    #[inline] pub(super) fn want_kind(app: &mut App, kind: &str, fns: &[&str]) -> bool { core::want_kind(app, kind, fns) }
    #[inline] pub(super) fn recorded_fn(app: &App, id: &str, kind: &str, key: &str, name: &str) -> bool { core::recorded_fn(app, id, kind, key, name) }
    #[inline] pub(super) fn wake_launchers(app: &mut App) -> bool { core::wake_launchers(app) }
    #[inline] pub(super) fn want(app: &App, id: &str) { core::want(app, id); }
    #[inline] pub(super) fn want_now(app: &App, id: &str) { core::want_now(app, id); }
    #[inline] pub(super) fn wake_for_route(app: &mut App, session: &str) { core::wake_for_route(app, session); }
    #[inline] pub(super) fn near_session(app: &App, session: &str) { core::near_session(app, session); }
    #[inline] pub(super) fn want_pills(app: &App) -> bool { core::want_pills(app) }
    #[inline] pub(super) fn buffer_event(app: &App, server_id: &str, ty: &str, data: &Arc<Value>) { core::buffer_event(app, server_id, ty, data); }
    #[inline] pub(super) fn listens(app: &App, ty: &str) -> bool { core::listens(app, ty) }
    #[inline] pub(super) fn readiness(app: &App, input_waiting: bool) -> DormantReadiness { core::readiness(app, input_waiting) }
    #[inline] pub(super) fn sync_idle_wake(app: &App, readiness: DormantReadiness, tx: &mut Tx) -> Option<f64> { core::sync_idle_wake(app, readiness, tx) }
    #[inline] pub(super) fn poll(app: &mut App, tx: &mut Tx) -> bool { core::poll(app, tx) }
    #[inline] pub(super) fn locale_changed(app: &mut App) { core::locale_changed(app); }
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use self::eager as imp;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use self::split as imp;

pub fn note_started(app: &mut App, i: usize) { imp::note_started(app, i); }
pub fn save(app: &mut App) { imp::save(app); }
pub fn doze(app: &mut App, i: usize, record: Record, background: bool) { imp::doze(app, i, record, background); }
pub fn close(host: &PluginHost) { imp::close(host); }
pub fn each_app_half<R>(f: impl FnMut(&str, &Contribs) -> Option<R>) -> Vec<R> { imp::each_app_half(f) }
pub fn wake(app: &mut App, id: &str, why: Why) -> bool { imp::wake(app, id, why) }
pub fn forget(app: &mut App, id: &str) { imp::forget(app, id); }
pub fn wake_owners(app: &mut App, owns: impl Fn(&Contribs) -> bool) -> bool { imp::wake_owners(app, owns) }
pub fn wake_signal(app: &mut App, signal: &str) -> bool { imp::wake_signal(app, signal) }
pub fn wake_kind(app: &mut App, kind: &str, fns: &[&str]) -> bool { imp::wake_kind(app, kind, fns) }
pub fn want_kind(app: &mut App, kind: &str, fns: &[&str]) -> bool { imp::want_kind(app, kind, fns) }
pub fn recorded_fn(app: &App, id: &str, kind: &str, key: &str, name: &str) -> bool { imp::recorded_fn(app, id, kind, key, name) }
pub fn wake_launchers(app: &mut App) -> bool { imp::wake_launchers(app) }
pub fn want(app: &App, id: &str) { imp::want(app, id); }
pub fn want_now(app: &App, id: &str) { imp::want_now(app, id); }
pub(super) fn shows_launchers(app: &App, session: &str) -> bool { adapter::shows_launchers(app, session) }
pub fn wake_for_route(app: &mut App, session: &str) { imp::wake_for_route(app, session); }
pub fn near_session(app: &App, session: &str) { imp::near_session(app, session); }
pub fn want_pills(app: &App) -> bool { imp::want_pills(app) }
pub fn buffer_event(app: &App, server_id: &str, ty: &str, data: &Arc<Value>) { imp::buffer_event(app, server_id, ty, data); }
pub fn listens(app: &App, ty: &str) -> bool { imp::listens(app, ty) }
pub fn readiness(app: &App, input_waiting: bool) -> DormantReadiness { imp::readiness(app, input_waiting) }
pub(crate) fn sync_idle_wake(app: &App, readiness: DormantReadiness, tx: &mut Tx) -> Option<f64> { imp::sync_idle_wake(app, readiness, tx) }
pub fn poll(app: &mut App, tx: &mut Tx) -> bool { imp::poll(app, tx) }
pub fn locale_changed(app: &mut App) { imp::locale_changed(app); }
pub(crate) fn poll_active_sleep(app: &mut App, tx: &Tx) -> bool { dormant_sweep::poll_active_sleep(app, tx) }
pub fn note_in_use(app: &App, id: &str) { dormant_sweep::note_in_use(app, id); }
pub fn sleep_unused(app: &mut App) { dormant_sweep::sleep_unused(app); }
pub fn wake_settings(app: &mut App) -> bool { dormant_sweep::wake_settings(app) }
