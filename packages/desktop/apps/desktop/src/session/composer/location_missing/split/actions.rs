//! Unloaded-state enqueue, cancellation, replay execution, and placeholder-render helpers for the
//! split `wasm32` `composer_guards` chunk.

#![deny(unsafe_code)]

use std::hash::{DefaultHasher, Hash};

use opencode_kit::model::AttachedSecret;
use opencode_kit::servers::ServerKey;
use opencode_ui::palette::Pal;
use rune::machine::Attempt;
use rune::{Cx, El, Tracked, Tx, el};

use super::super::gone;
use super::super::sync::{Kind, Location};
use super::lazy::{
    TouchMask, is_slot_stale, mark_stale, maybe_schedule_background_load, request_load,
    restore_phase_if_idle, schedule_poll_now, touch_if_present,
};
use super::pending::{
    GuardOrigin, PendingDeepLinkDrain, PendingGoFailure, PendingLocationAction, PendingRecover,
    PendingSecret, ReplayBatch, SURFACE_NAME, deep_link_surface_is_clear, secret_surface_is_clear,
    surface_is_clear,
};
use super::ui::{self, FreeLimitUi, free_limit_ui_from_slot, set_free_limit_ui};
use super::{COMPOSER_GUARDS_SPLIT, ComposerGuardsModule, ready_module};
use crate::App;
use crate::go_limit::GoFailureInput;
use crate::project_switcher::WorktreePick;
use crate::surfaces::split::{LoadPhase, push_bounded, toast_load_failure};

fn update_model_key(slot: &mut Option<String>, next: &str) -> bool {
    match slot.as_deref() {
        None => {
            *slot = Some(next.to_owned());
            false
        }
        Some(prev) => prev != next,
    }
}

pub(crate) fn ensure_free_limit_loading(s: &App) {
    if let Some(m) = ready_module(s) {
        set_free_limit_ui(FreeLimitUi::Ready(m.free_limit_panel));
        return;
    }
    maybe_schedule_background_load(s);
}

pub(crate) fn enqueue_location_recover(s: &mut App, location: Location) {
    let target_sid = (location.kind == Kind::Session).then(|| location.id.clone());
    let origin = Box::new(GuardOrigin::capture(
        s,
        Some(ServerKey::new(&location.server)),
        target_sid.as_deref(),
    ));
    let (stale, touches, free_ui) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&COMPOSER_GUARDS_SPLIT);
        if is_slot_stale(st) {
            let (_changed, touches) = mark_stale(st);
            (true, touches, free_limit_ui_from_slot(st))
        } else {
            if !st.lazy.pending_recover.iter().any(|i| i.location == location) {
                drop(push_bounded(&mut st.lazy.pending_recover, PendingRecover { origin, location }));
            }
            (false, TouchMask::default(), free_limit_ui_from_slot(st))
        }
    };
    s.kernel.slots.touch(&COMPOSER_GUARDS_SPLIT);
    set_free_limit_ui(free_ui);
    touches.apply(s);
    if !stale { request_load(s, false, None); }
}

fn enqueue_location_action(
    s: &mut App,
    build: impl FnOnce(Box<GuardOrigin>) -> PendingLocationAction,
    tx: &mut Tx,
) {
    let item = build(Box::new(GuardOrigin::capture(s, None, None)));
    let (stale, touches, free_ui) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&COMPOSER_GUARDS_SPLIT);
        if is_slot_stale(st) {
            let (_changed, touches) = mark_stale(st);
            (true, touches, free_limit_ui_from_slot(st))
        } else {
            drop(push_bounded(&mut st.lazy.pending_location, item));
            (false, TouchMask::default(), free_limit_ui_from_slot(st))
        }
    };
    s.kernel.slots.touch(&COMPOSER_GUARDS_SPLIT);
    set_free_limit_ui(free_ui);
    touches.apply(s);
    if stale { toast_load_failure(s, SURFACE_NAME, true); } else { request_load(s, true, Some(tx)); }
}

pub(crate) fn enqueue_picker_settled(s: &mut App, attempt: Attempt, directory: Option<String>, tx: &mut Tx) {
    enqueue_location_action(s, |origin| PendingLocationAction::PickerSettled { origin, attempt, directory }, tx);
}

pub(crate) fn enqueue_worktree_picked(s: &mut App, pick: WorktreePick, tx: &mut Tx) {
    enqueue_location_action(s, |origin| PendingLocationAction::WorktreePicked { origin, pick }, tx);
}

pub(crate) fn enqueue_go_failure(s: &mut App, input: GoFailureInput, model_key: Option<String>) -> bool {
    let dup = s.kernel.slots.try_untracked(&COMPOSER_GUARDS_SPLIT).is_some_and(|st| {
        st.lazy.pending_go.as_ref().is_some_and(|p| {
            p.same_dedup_key(&input.server, &input.session_id, &input.assistant_id, input.created_ms)
        })
    });
    if dup { return false; }
    let always_shows_tray = input.ty == "provider.go-limit" || input.ty == "provider.go-active";
    let origin = Box::new(GuardOrigin::capture(
        s,
        Some(input.server.clone()),
        Some(input.session_id.as_str()),
    ));
    let item = PendingGoFailure { origin, input: Box::new(input), model_key, always_shows_tray };
    let (stale, touches, free_ui) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&COMPOSER_GUARDS_SPLIT);
        let had_tray = st.lazy.stale_go.take().is_some()
            || st.lazy.pending_go.as_ref().is_some_and(|p| p.always_shows_tray);
        st.lazy.pending_go = Some(item);
        if is_slot_stale(st) {
            let (_changed, mut touches) = mark_stale(st);
            touches.go |= had_tray;
            (true, touches, free_limit_ui_from_slot(st))
        } else {
            (false, TouchMask { go: had_tray || always_shows_tray, secrets: false }, free_limit_ui_from_slot(st))
        }
    };
    s.kernel.slots.touch(&COMPOSER_GUARDS_SPLIT);
    set_free_limit_ui(free_ui);
    touches.apply(s);
    if !stale { request_load(s, false, None); }
    always_shows_tray
}

pub(crate) fn pending_go_tray_version(s: &App, server: &ServerKey, session_id: &str) -> Option<u64> {
    let st = s.kernel.slots.try_untracked(&COMPOSER_GUARDS_SPLIT)?;
    let has_raw = st
        .lazy
        .pending_go
        .as_ref()
        .is_some_and(|p| p.always_shows_tray && p.matches_session(server, session_id))
        || st.lazy.stale_go.as_ref().is_some_and(|g| g.matches_session(server, session_id));
    if !has_raw { return None; }
    if !st.lazy.has_valid_go_tray_for(s, server, session_id, true) {
        schedule_poll_now(s);
        return None;
    }
    Some(s.kernel.slots.version(&COMPOSER_GUARDS_SPLIT))
}

fn has_go_for_session(s: &App, server: &ServerKey, session_id: &str) -> bool {
    s.kernel.slots.try_untracked(&COMPOSER_GUARDS_SPLIT).is_some_and(|st| {
        st.lazy.pending_go.as_ref().is_some_and(|p| p.matches_session(server, session_id))
            || st.lazy.stale_go.as_ref().is_some_and(|g| g.matches_session(server, session_id))
    })
}

pub(crate) fn cancel_go_for_session(s: &mut App, server: &ServerKey, session_id: &str) -> bool {
    if !has_go_for_session(s, server, session_id) { return false; }
    let changed = s.kernel.slots.try_get_mut_untracked(&COMPOSER_GUARDS_SPLIT).is_some_and(|st| {
        let mut dropped = false;
        if st.lazy.pending_go.as_ref().is_some_and(|p| p.matches_session(server, session_id)) {
            st.lazy.pending_go = None;
            dropped = true;
        }
        if st.lazy.stale_go.as_ref().is_some_and(|g| g.matches_session(server, session_id)) {
            st.lazy.stale_go = None;
            dropped = true;
        }
        if dropped { restore_phase_if_idle(st); }
        dropped
    });
    if changed {
        s.kernel.slots.touch(&COMPOSER_GUARDS_SPLIT);
        touch_if_present(s, &crate::go_limit::GO_LIMIT);
    }
    changed
}

pub(crate) fn on_go_model_changed(s: &mut App, server: &ServerKey, session_id: &str, next_model: &str) -> bool {
    if !has_go_for_session(s, server, session_id) { return false; }
    let changed = s.kernel.slots.try_get_mut_untracked(&COMPOSER_GUARDS_SPLIT).is_some_and(|st| {
        let mut dropped = false;
        if let Some(p) = st.lazy.pending_go.as_mut()
            && p.matches_session(server, session_id)
            && update_model_key(&mut p.model_key, next_model)
        {
            st.lazy.pending_go = None;
            dropped = true;
        }
        if let Some(g) = st.lazy.stale_go.as_mut()
            && g.matches_session(server, session_id)
            && update_model_key(&mut g.model_key, next_model)
        {
            st.lazy.stale_go = None;
            dropped = true;
        }
        if dropped { restore_phase_if_idle(st); }
        dropped
    });
    if changed {
        s.kernel.slots.touch(&COMPOSER_GUARDS_SPLIT);
        touch_if_present(s, &crate::go_limit::GO_LIMIT);
    }
    changed
}

pub(super) fn dismiss_go_limit(s: &mut App) {
    crate::go_limit::dismiss(s);
    let changed = s.kernel.slots.try_get_mut_untracked(&COMPOSER_GUARDS_SPLIT).is_some_and(|st| {
        let dropped = st.lazy.pending_go.take().is_some() | st.lazy.stale_go.take().is_some();
        if dropped { restore_phase_if_idle(st); }
        dropped
    });
    if changed {
        s.kernel.slots.touch(&COMPOSER_GUARDS_SPLIT);
        touch_if_present(s, &crate::go_limit::GO_LIMIT);
    }
}

fn enqueue_secret(
    s: &mut App,
    scope: String,
    build: impl FnOnce(Box<GuardOrigin>, String) -> PendingSecret,
    tx: &mut Tx,
) {
    if !crate::session::meta::flags::env_secrets_for_composer(s) || !s.has_composer() { return; }
    let item = build(Box::new(GuardOrigin::capture(s, None, None)), scope);
    let (stale, free_ui) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&COMPOSER_GUARDS_SPLIT);
        st.lazy.stale_secret = None;
        st.lazy.pending_secret = Some(item);
        if is_slot_stale(st) {
            let (_changed, _touches) = mark_stale(st);
            (true, free_limit_ui_from_slot(st))
        } else {
            (false, free_limit_ui_from_slot(st))
        }
    };
    if Tracked::untracked(&s.composer).focused { s.composer.focused = false; }
    s.kernel.slots.touch(&COMPOSER_GUARDS_SPLIT);
    touch_if_present(s, &crate::session::composer::secrets::COMPOSER_SECRETS);
    set_free_limit_ui(free_ui);
    if stale { toast_load_failure(s, SURFACE_NAME, true); } else { request_load(s, true, Some(tx)); }
}

pub(crate) fn enqueue_secret_add(s: &mut App, scope: String, initial_name: &str, tx: &mut Tx) {
    let name = initial_name.to_owned();
    enqueue_secret(s, scope, |origin, scope| PendingSecret::Add { origin, scope, initial_name: name }, tx);
}

pub(crate) fn enqueue_secret_rotate(s: &mut App, scope: String, secret: AttachedSecret, tx: &mut Tx) {
    enqueue_secret(s, scope, |origin, scope| PendingSecret::Rotate { origin, scope, secret }, tx);
}

pub(crate) fn has_pending_secret(s: &App, scope: &str) -> bool {
    s.kernel.slots.try_untracked(&COMPOSER_GUARDS_SPLIT).is_some_and(|st| st.lazy.has_valid_secret_for(s, scope, false))
}

/// Hashes any pending or stale secret-editor open/rotate request for `scope` (never a secret
/// value) into `ComposerStamp` synchronously without allocating or loading `composer_guards`.
pub(crate) fn hash_pending_secret(s: &App, scope: &str, h: &mut DefaultHasher) -> bool {
    let Some(st) = s.kernel.slots.try_untracked(&COMPOSER_GUARDS_SPLIT) else {
        0u8.hash(h);
        return false;
    };
    if let Some(pending) = st.lazy.pending_secret.as_ref()
        && pending.scope() == scope
        && pending.origin_token_alive()
    {
        match pending {
            PendingSecret::Add { initial_name, .. } => {
                1u8.hash(h);
                initial_name.hash(h);
            }
            PendingSecret::Rotate { secret, .. } => {
                2u8.hash(h);
                (&secret.name, secret.scope.as_str(), &secret.project_id).hash(h);
            }
        }
        return true;
    }
    if let Some(stale) = st.lazy.stale_secret.as_ref()
        && stale.scope == scope
        && stale.origin.token_alive()
    {
        3u8.hash(h);
        return true;
    }
    0u8.hash(h);
    false
}

pub(crate) fn cancel_secret(s: &mut App, scope: &str) {
    let changed = s.kernel.slots.try_get_mut_untracked(&COMPOSER_GUARDS_SPLIT).is_some_and(|st| {
        let mut dropped = false;
        if st.lazy.pending_secret.as_ref().is_some_and(|p| p.scope() == scope) {
            st.lazy.pending_secret = None;
            dropped = true;
        }
        if st.lazy.stale_secret.as_ref().is_some_and(|g| g.scope == scope) {
            st.lazy.stale_secret = None;
            dropped = true;
        }
        if dropped { restore_phase_if_idle(st); }
        dropped
    });
    if changed { s.kernel.slots.touch(&COMPOSER_GUARDS_SPLIT); }
}

pub(crate) fn has_pending_deep_link(s: &App) -> bool {
    s.kernel.slots.try_untracked(&COMPOSER_GUARDS_SPLIT).is_some_and(|st| st.lazy.pending_deep_link.is_some())
}

pub(crate) fn request_deep_links_drain(s: &mut App, tx: &mut Tx) {
    let has = s.kernel.slots.try_untracked(&COMPOSER_GUARDS_SPLIT).is_some_and(|st| st.lazy.pending_deep_link.is_some());
    if !has {
        let origin = Box::new(GuardOrigin::capture(s, None, None));
        let queued = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&COMPOSER_GUARDS_SPLIT);
            if is_slot_stale(st) {
                false
            } else {
                st.lazy.pending_deep_link = Some(PendingDeepLinkDrain { origin });
                true
            }
        };
        if queued { s.kernel.slots.touch(&COMPOSER_GUARDS_SPLIT); }
    }
    request_load(s, false, Some(tx));
}

/// Drops queued guard actions tied to a forgotten or torn-down server (or peer alias).
pub(crate) fn cancel_for_server(s: &mut App, server: &ServerKey) {
    let result = s.kernel.slots.try_get_mut_untracked(&COMPOSER_GUARDS_SPLIT).map(|st| {
        let (mut changed, mut touches) = (false, TouchMask::default());
        let before_rec = st.lazy.pending_recover.len();
        st.lazy.pending_recover.retain(|i| !i.belongs_to_server(server));
        changed |= st.lazy.pending_recover.len() != before_rec;
        let before_loc = st.lazy.pending_location.len();
        st.lazy.pending_location.retain(|i| !i.belongs_to_server(server));
        changed |= st.lazy.pending_location.len() != before_loc;
        if st.lazy.pending_deep_link.as_ref().is_some_and(|i| i.belongs_to_server(server)) {
            st.lazy.pending_deep_link = None;
            changed = true;
        }
        if st.lazy.pending_go.as_ref().is_some_and(|i| i.belongs_to_server(server)) {
            st.lazy.pending_go = None;
            changed = true;
            touches.go = true;
        }
        if st.lazy.stale_go.as_ref().is_some_and(|i| i.belongs_to_server(server)) {
            st.lazy.stale_go = None;
            changed = true;
            touches.go = true;
        }
        if st.lazy.pending_secret.as_ref().is_some_and(|i| i.belongs_to_server(server)) {
            st.lazy.pending_secret = None;
            changed = true;
            touches.secrets = true;
        }
        if st.lazy.stale_secret.as_ref().is_some_and(|i| i.belongs_to_server(server)) {
            st.lazy.stale_secret = None;
            changed = true;
            touches.secrets = true;
        }
        if changed { restore_phase_if_idle(st); }
        (changed, touches)
    });
    if let Some((true, touches)) = result {
        s.kernel.slots.touch(&COMPOSER_GUARDS_SPLIT);
        touches.apply(s);
    }
}

pub(crate) fn render_location_panel(s: &App, p: &Pal) -> El {
    let Some((kind, ..)) = gone(s) else { return el() };
    let split = s.kernel.slots.get(&COMPOSER_GUARDS_SPLIT);
    maybe_schedule_background_load(s);
    if split.slot.value().is_some() { schedule_poll_now(s); }
    ui::location_panel(split, p, kind == Kind::Draft)
}

pub(crate) fn render_go_limit_tray(s: &App, p: &Pal) -> Option<El> {
    let split = s.kernel.slots.get(&COMPOSER_GUARDS_SPLIT);
    if split.phase != LoadPhase::Initialized {
        maybe_schedule_background_load(s);
        if split.slot.value().is_some() { schedule_poll_now(s); }
    }
    Some(ui::go_limit_tray(split, p))
}

pub(crate) fn render_free_limit_panel(p: &Pal) -> El {
    ui::free_limit_panel(p)
}

pub(crate) fn render_secrets_bar(s: &App, p: &Pal, scope: &str, has_draft: bool) -> Option<El> {
    let split = s.kernel.slots.get(&COMPOSER_GUARDS_SPLIT);
    let has_any = split.lazy.pending_secret.as_ref().is_some_and(|i| i.scope() == scope)
        || split.lazy.stale_secret.as_ref().is_some_and(|i| i.scope == scope);
    if !has_draft && !has_any { return None; }
    if !has_draft && !split.lazy.has_valid_secret_for(s, scope, true) {
        schedule_poll_now(s);
        return None;
    }
    if !has_draft && (s.dock_shown() || s.settings_open()) {
        return None;
    }
    if split.phase != LoadPhase::Initialized {
        maybe_schedule_background_load(s);
        if split.slot.value().is_some() { schedule_poll_now(s); }
    }
    Some(ui::secrets_bar(split, p))
}

pub(crate) fn render_secrets_chips(s: &App, p: &Pal, count: usize) -> Vec<El> {
    let split = s.kernel.slots.get(&COMPOSER_GUARDS_SPLIT);
    maybe_schedule_background_load(s);
    if split.slot.value().is_some() { schedule_poll_now(s); }
    ui::secrets_chips(split, p, count)
}

pub(crate) fn render_deep_link_dialog(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let split = s.kernel.slots.get(&COMPOSER_GUARDS_SPLIT);
    maybe_schedule_background_load(s);
    if split.slot.value().is_some() { schedule_poll_now(s); }
    ui::deep_link_dialog(s, split, p, cx)
}

pub(super) fn execute_batch(s: &mut App, module: ComposerGuardsModule, batch: ReplayBatch, tx: &mut Tx) -> bool {
    match batch {
        ReplayBatch::LocationRecover(item) => {
            if !item.is_valid(s) { return false; }
            (module.location_recover)(s, &item.location);
            true
        }
        ReplayBatch::LocationAction(item) => {
            if !item.is_valid(s) { return false; }
            if !surface_is_clear(s) {
                s.kernel.slots.get_or_default_mut_untracked(&COMPOSER_GUARDS_SPLIT).lazy.pending_location.push_front(item);
                return false;
            }
            let now = *s.clock;
            let _polled = (module.location_poll_card)(s, now, tx);
            match item {
                PendingLocationAction::PickerSettled { attempt, directory, .. } => {
                    (module.location_picker_settled)(s, attempt, directory, tx);
                }
                PendingLocationAction::WorktreePicked { pick, .. } => {
                    (module.location_worktree_picked)(s, pick, tx);
                }
            }
            true
        }
        ReplayBatch::DeepLinkDrain(item) => {
            if !item.is_valid(s) { return false; }
            if !deep_link_surface_is_clear(s) {
                s.kernel.slots.get_or_default_mut_untracked(&COMPOSER_GUARDS_SPLIT).lazy.pending_deep_link = Some(item);
                return false;
            }
            (module.deep_links_drain)(s, tx)
        }
        ReplayBatch::GoFailure(item) => {
            if !item.is_valid(s, false) { return false; }
            let shown = (module.go_limit_show_failure)(s, *item.input);
            touch_if_present(s, &crate::go_limit::GO_LIMIT);
            shown
        }
        ReplayBatch::Secret(item) => {
            if !item.is_valid(s, false) { return false; }
            if !secret_surface_is_clear(s) {
                s.kernel.slots.get_or_default_mut_untracked(&COMPOSER_GUARDS_SPLIT).lazy.pending_secret = Some(item);
                return false;
            }
            match item {
                PendingSecret::Add { initial_name, .. } => (module.secrets_open_add)(s, &initial_name, tx),
                PendingSecret::Rotate { secret, .. } => (module.secrets_open_rotate)(s, secret, tx),
            }
            true
        }
    }
}
