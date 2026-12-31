//! Dedicated lazy WebAssembly code-splitting boundary (`#[rune::split("composer_attachments")]`)
//! for `opencode-feature-composer-input::{attachments, dropzone}` (file/handle attachment, remote
//! upload polling/cancellation, clipboard staging, file picker, upload toast card, and drag-and-drop
//! overlay rendering), decoupled from `#[rune::split("composer_input")]`.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit web builds dispatch directly through `super::vtable::build_module` (initialized eagerly
//! before Frame 0 via `super::setup_waker`). Per-window state lives inside `COMPOSER_INPUT_SPLIT`
//! (`0` new `App` fields, `0` extra `StateSlots` registrations).

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::cell::Cell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use opencode_feature_composer_input::dropzone::{Dropzone, Event, apply_effect, fade, step};
use opencode_i18n::t;
use opencode_kernel::AppEnv;
use rune::split::{SplitSlot, slot};
use rune::tracked::Paused;
use rune::{Anim, El, FileDialogOptions, FileHandle, Tracked, Tx, WakeKey, Waker, WebFile, el};
use session_view::palette::Pal;

use super::COMPOSER_INPUT_SPLIT;
use super::pending::{ComposerOrigin, shell_mode};
use super::vtable::PickedHandlesResult;
use crate::App;
use crate::surfaces::split::{
    LoadPhase, WakeGate, arm_deadline, build_poll_waker, push_bounded, slot_failed_stale,
    toast_load_failure, wake_app,
};

/// Unique even ASCII `WakeKey` (`b"cmp_att0"`, LSB `0`, disjoint from all other split wake keys).
const COMPOSER_ATTACH_WAKE_KEY: WakeKey = WakeKey::new(0x636d_705f_6174_7430);
const SURFACE_NAME: &str = "attachments";

/// `Copy` vtable of attachment and dropzone function pointers returned across `composer_attachments`.
#[derive(Clone, Copy)]
pub(super) struct AttachModule {
    attach_path: fn(&mut App, &Path),
    attach_handles: fn(&mut App, Vec<FileHandle>),
    attach_web_files: fn(&mut App, Vec<WebFile>),
    handle_picked_file_handles: fn(&mut App, PickedHandlesResult, &mut Tx),
    upload_clipboard: fn(&mut App, String, &str, Vec<u8>),
    stage_incompatible_audio: fn(&mut App) -> bool,
    pub(super) poll_uploads: fn(&mut App, &mut Tx) -> bool,
    cancel_upload: fn(&mut App, &str),
    pick_attachment: fn(&mut App, &mut Tx),
    toast_card: fn(&App, &Pal, bool) -> El,
    dropzone_hover: fn(&mut App, bool, &mut Tx),
    dropzone_drop: fn(&mut App, &[PathBuf], &mut Tx),
    dropzone_poll: fn(&mut App, &mut Tx) -> bool,
    dropzone_overlay: fn(&App, &Pal, (f32, f32)) -> El,
}

fn build_module() -> AttachModule {
    use opencode_feature_composer_input::{attachments, dropzone};
    AttachModule {
        attach_path: |s, path| attachments::attach_path(s, path),
        attach_handles: |s, handles| attachments::attach_handles(s, handles),
        attach_web_files: |s, files| attachments::attach_web_files(s, files),
        handle_picked_file_handles: |s, result, tx| attachments::handle_picked_file_handles(s, result, tx),
        upload_clipboard: |s, name, mime, bytes| attachments::upload_clipboard(s, name, mime, bytes),
        stage_incompatible_audio: |s| attachments::stage_incompatible_audio(s),
        poll_uploads: |s, tx| attachments::poll_uploads(s, tx),
        cancel_upload: |s, id| attachments::cancel_upload(s, id),
        pick_attachment: attachments::pick_attachment::<App>,
        toast_card: attachments::toast::card::<App>,
        dropzone_hover: |s, over, tx| dropzone::hover(s, over, tx),
        dropzone_drop: |s, paths, tx| dropzone::drop(s, paths, tx),
        dropzone_poll: |s, tx| dropzone::poll(s, tx),
        dropzone_overlay: |s, p, size| dropzone::overlay(s, p, size),
    }
}

#[allow(unused_braces)]
mod loader {
    use super::{AttachModule, build_module};

    #[rune::split("composer_attachments")]
    pub(super) async fn load_composer_attachments_module() -> AttachModule { build_module() }
}

enum PendingAttach {
    AttachPath { path: PathBuf, origin: Box<ComposerOrigin> },
    AttachHandles { handles: Vec<FileHandle>, origin: Box<ComposerOrigin> },
    AttachWebFiles { files: Vec<WebFile>, origin: Box<ComposerOrigin> },
    PickedHandles { handles: Vec<FileHandle>, origin: Box<ComposerOrigin> },
    UploadClipboard { name: String, mime: String, bytes: Vec<u8>, origin: Box<ComposerOrigin> },
    StageIncompatibleAudio { origin: Box<ComposerOrigin> },
    CancelUpload { id: String, origin: Box<ComposerOrigin> },
}

impl PendingAttach {
    fn origin(&self) -> &ComposerOrigin {
        match self {
            Self::AttachPath { origin, .. }
            | Self::AttachHandles { origin, .. }
            | Self::AttachWebFiles { origin, .. }
            | Self::PickedHandles { origin, .. }
            | Self::UploadClipboard { origin, .. }
            | Self::StageIncompatibleAudio { origin }
            | Self::CancelUpload { origin, .. } => origin,
        }
    }

    fn blocks_send(&self) -> bool { !matches!(self, Self::CancelUpload { .. }) }

    fn is_valid(&self, s: &App) -> bool {
        let _paused = Paused::new();
        if !self.origin().is_valid(s, false) { return false; }
        match self {
            Self::UploadClipboard { .. } => s.live() && crate::dropzone::accepts_attachments(s),
            Self::StageIncompatibleAudio { .. } => !shell_mode(s, false) && has_incompatible_inline_audio(s),
            Self::CancelUpload { id, .. } => Tracked::untracked(s.composer_ext.attach.queue_tracked())
                .uploads.list().iter().any(|u| u.id == *id),
            Self::AttachPath { .. } | Self::AttachHandles { .. } | Self::AttachWebFiles { .. } | Self::PickedHandles { .. } => {
                crate::dropzone::accepts_attachments(s)
            }
        }
    }
}

struct PickerGuard { count: Arc<AtomicUsize>, done: AtomicBool }

impl PickerGuard {
    fn finish(&self) {
        if !self.done.swap(true, Ordering::AcqRel) {
            self.count.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Drop for PickerGuard {
    fn drop(&mut self) { self.finish(); }
}

/// Per-window loader slot, pending FIFO queue, and wake gate stored inside `COMPOSER_INPUT_SPLIT`.
pub(super) struct AttachSplit {
    slot: SplitSlot<AttachModule>,
    phase: LoadPhase,
    schedule_poll: Option<Waker>,
    wake_gate: Arc<WakeGate>,
    pending: VecDeque<PendingAttach>,
    active_pickers: Arc<AtomicUsize>,
    explicit_request: bool,
    failure_toast_shown: bool,
    queued_bg_load: Cell<bool>,
}

impl Default for AttachSplit {
    fn default() -> Self {
        Self {
            slot: slot(loader::load_composer_attachments_module).with_wake_key(COMPOSER_ATTACH_WAKE_KEY),
            phase: LoadPhase::Idle,
            schedule_poll: None,
            wake_gate: Arc::default(),
            pending: VecDeque::new(),
            active_pickers: Arc::new(AtomicUsize::new(0)),
            explicit_request: false,
            failure_toast_shown: false,
            queued_bg_load: Cell::new(false),
        }
    }
}

// `apps/web` never calls `scheduler.run_close`; disarm deadline timers and detach the slot waker.
impl Drop for AttachSplit {
    fn drop(&mut self) {
        self.wake_gate.disarm();
        self.slot.clear_waker();
    }
}

impl AttachSplit {
    #[inline]
    pub(super) fn ready_module(&self) -> Option<AttachModule> {
        (self.phase == LoadPhase::Initialized).then(|| self.slot.value().copied()).flatten()
    }

    #[inline]
    fn is_active(&self) -> bool { self.slot.is_loading() || self.slot.is_waiting_retry() }

    #[inline]
    fn is_stale(&self) -> bool {
        matches!(self.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&self.slot) == Some(true)
    }

    #[inline]
    fn is_settled_terminal(&self) -> bool {
        self.phase == LoadPhase::Initialized || self.slot.value().is_some() || self.is_stale()
    }

    fn has_local_demand(&self) -> bool {
        self.explicit_request || !self.pending.is_empty() || self.active_pickers.load(Ordering::Acquire) > 0
    }

    fn clear_waker(&mut self) {
        self.wake_gate.disarm();
        self.schedule_poll = None;
        self.slot.clear_waker();
    }

    fn mark_stale(&mut self) -> bool {
        let was_stale = matches!(self.phase, LoadPhase::Failed { stale: true });
        let had_pending = !self.pending.is_empty();
        self.phase = LoadPhase::Failed { stale: true };
        self.explicit_request = false;
        self.pending.clear();
        self.clear_waker();
        !was_stale || had_pending
    }

    fn restore_phase_if_idle(&mut self) -> bool {
        if self.pending.is_empty() { self.explicit_request = false; }
        let prev = self.phase;
        if self.phase.is_requested() && !self.is_active() {
            self.phase = match slot_failed_stale(&self.slot) {
                Some(stale) => LoadPhase::Failed { stale },
                None => LoadPhase::Idle,
            };
        }
        self.phase != prev
    }

    fn prune_pending(&mut self, invalid: &[bool]) -> bool {
        if !invalid.iter().any(|&b| b) {
            if self.pending.is_empty() { self.explicit_request = false; }
            return false;
        }
        let mut it = invalid.iter().copied();
        let before = self.pending.len();
        self.pending.retain(|_| !it.next().unwrap_or(false));
        let changed = self.pending.len() != before;
        if changed { let _restored = self.restore_phase_if_idle(); }
        changed
    }
}

#[derive(Clone, Copy)]
enum Outcome { Pending { due: Option<f64> }, Failed { stale: bool, show_toast: bool }, Ready { became_ready: bool } }

struct PollStep { changed: bool, outcome: Outcome, module: Option<AttachModule>, pending: VecDeque<PendingAttach> }

fn empty_step(changed: bool, outcome: Outcome) -> PollStep {
    PollStep { changed, outcome, module: None, pending: VecDeque::new() }
}

fn is_due(due: Option<f64>, now: f64) -> bool {
    due.is_none_or(|d| !d.is_finite() || (now.is_finite() && now >= d))
}

fn has_external_demand(s: &App) -> bool {
    let q = Tracked::untracked(s.composer_ext.attach.queue_tracked());
    !q.uploads.is_empty() || q.drop.shown()
}

fn has_incompatible_inline_audio(s: &App) -> bool {
    let has_audio = s.composer_ext.attach.files.iter()
        .any(|f| f.mime.starts_with("audio/") && f.media.is_none() && !f.bytes.is_empty());
    has_audio && s.live() && !s.attachment_input().audio
}

#[inline]
pub(super) fn ready_module(s: &App) -> Option<AttachModule> {
    s.kernel.slots.try_untracked(&COMPOSER_INPUT_SPLIT)?.attach.ready_module()
}

#[inline]
pub(super) fn is_unsettled(s: &App) -> bool {
    s.kernel.slots.try_untracked(&COMPOSER_INPUT_SPLIT).is_some_and(|st| {
        let a = &st.attach;
        !a.is_settled_terminal() && (a.phase.is_requested() || a.is_active())
    })
}

#[inline]
fn ready_tracked(s: &App) -> Option<AttachModule> {
    s.kernel.slots.get(&COMPOSER_INPUT_SPLIT).attach.ready_module()
}

pub(super) fn setup_waker(s: &mut App, w: Waker) {
    let a = &mut s.kernel.slots.get_or_default_mut_untracked(&COMPOSER_INPUT_SPLIT).attach;
    if a.schedule_poll.is_none() && !a.is_settled_terminal() {
        a.slot.set_waker(w);
    }
}

fn ensure_waker(s: &mut App) {
    let needs = s.kernel.slots.try_untracked(&COMPOSER_INPUT_SPLIT)
        .is_none_or(|st| st.attach.schedule_poll.is_none() && !st.attach.is_settled_terminal());
    if !needs { return; }
    if let Some(w) = Tracked::untracked(&s.waker).clone() {
        rune::split::set_stale_build_waker(w);
    }
    let schedule = build_poll_waker(s, poll);
    let a = &mut s.kernel.slots.get_or_default_mut_untracked(&COMPOSER_INPUT_SPLIT).attach;
    if a.schedule_poll.is_none() && !a.is_settled_terminal() {
        a.schedule_poll = Some(Arc::clone(&schedule));
        a.slot.set_waker(schedule);
    }
}

fn schedule_poll_now(s: &App) {
    match s.kernel.slots.try_untracked(&COMPOSER_INPUT_SPLIT).and_then(|st| st.attach.schedule_poll.clone()) {
        Some(schedule) => schedule(),
        None => s.later(Box::new(|app: &mut App, tx: &mut Tx| { let _polled = poll(app, tx); })),
    }
}

fn sync_wake(s: &App, tx: &mut Tx, due: Option<f64>) {
    let valid = due.filter(|d| d.is_finite());
    if let Some(st) = s.kernel.slots.try_untracked(&COMPOSER_INPUT_SPLIT) {
        match st.attach.schedule_poll.as_ref() {
            Some(schedule) => arm_deadline(&st.attach.wake_gate, schedule, valid, tx.clock()),
            None => st.attach.wake_gate.disarm(),
        }
    }
    match valid {
        Some(d) => tx.wake_at_key(COMPOSER_ATTACH_WAKE_KEY, d),
        None => tx.cancel_wake(COMPOSER_ATTACH_WAKE_KEY),
    }
}

fn drive_requested(a: &mut AttachSplit, tx: &mut Tx) -> bool {
    let LoadPhase::Requested { retry } = a.phase else { return false };
    if a.slot.is_waiting_retry() { return false; }
    if a.slot.is_idle() {
        a.phase = LoadPhase::Requested { retry: false };
        return a.slot.load(tx);
    }
    if retry && slot_failed_stale(&a.slot) == Some(false) {
        a.phase = LoadPhase::Requested { retry: false };
        return a.slot.retry(tx);
    }
    false
}

fn cancel_unsettled(s: &mut App, tx: &mut Tx) {
    let external = has_external_demand(s);
    let (changed, should_cancel) = {
        let Some(st) = s.kernel.slots.try_get_mut_untracked(&COMPOSER_INPUT_SPLIT) else { return };
        let a = &mut st.attach;
        if a.is_settled_terminal() { return; }
        if a.pending.is_empty() { a.explicit_request = false; }
        if external || a.has_local_demand() { return; }
        let mut changed = false;
        let had_active = a.is_active() || a.phase.is_requested();
        if a.is_active() {
            a.wake_gate.disarm();
            changed |= a.slot.reset(tx);
        }
        if a.phase.is_requested() {
            changed |= a.restore_phase_if_idle();
        }
        (changed, had_active)
    };
    if should_cancel { sync_wake(s, tx, None); }
    if changed { s.kernel.slots.touch(&COMPOSER_INPUT_SPLIT); }
}

pub(super) fn request_load(s: &mut App, explicit: bool, mut tx: Option<&mut Tx>) {
    if ready_module(s).is_some() { return; }
    ensure_waker(s);
    let (changed, settled, became_stale, due) = {
        let a = &mut s.kernel.slots.get_or_default_mut_untracked(&COMPOSER_INPUT_SPLIT).attach;
        let (mut changed, mut became_stale) = (false, false);
        if a.is_stale() {
            if explicit {
                became_stale = a.mark_stale();
                changed |= became_stale;
            }
        } else {
            a.explicit_request |= explicit;
            match a.phase {
                LoadPhase::Idle => { a.phase = LoadPhase::Requested { retry: false }; changed = true; }
                LoadPhase::Failed { stale: false } if explicit => {
                    a.failure_toast_shown = false;
                    a.wake_gate.disarm();
                    a.phase = LoadPhase::Requested { retry: true };
                    changed = true;
                }
                LoadPhase::Requested { .. } | LoadPhase::Initialized | LoadPhase::Failed { .. } => {}
            }
            if let Some(tx_ref) = tx.as_deref_mut() {
                changed |= drive_requested(a, tx_ref);
            }
        }
        let due = a.is_active().then(|| a.slot.next_wake_at()).flatten();
        let settled = a.slot.value().is_some() || (a.slot.is_failed() && !a.phase.is_failed());
        (changed, settled, became_stale, due)
    };
    if changed { s.kernel.slots.touch(&COMPOSER_INPUT_SPLIT); }
    if became_stale {
        if let Some(tx_ref) = tx { sync_wake(s, tx_ref, None); }
        toast_load_failure(s, SURFACE_NAME, true);
        return;
    }
    match tx {
        Some(tx_ref) if settled => { let _polled = poll(s, tx_ref); }
        Some(tx_ref) => {
            sync_wake(s, tx_ref, due);
            if changed { wake_app(s); }
        }
        None if changed || settled => {
            schedule_poll_now(s);
            wake_app(s);
        }
        None => {}
    }
}

pub(super) fn maybe_schedule_background_load(s: &App) {
    if !has_external_demand(s) {
        let disarm_and_poll = s.kernel.slots.try_untracked(&COMPOSER_INPUT_SPLIT).is_some_and(|st| {
            let a = &st.attach;
            if !a.is_settled_terminal() && (a.phase.is_requested() || a.is_active()) && !a.has_local_demand() {
                a.wake_gate.disarm();
                true
            } else {
                false
            }
        });
        if disarm_and_poll { schedule_poll_now(s); }
        return;
    }
    let should = s.kernel.slots.try_untracked(&COMPOSER_INPUT_SPLIT).is_none_or(|st| {
        st.attach.phase == LoadPhase::Idle && st.attach.slot.is_idle() && !st.attach.queued_bg_load.get()
    });
    if !should { return; }
    if let Some(st) = s.kernel.slots.try_untracked(&COMPOSER_INPUT_SPLIT) {
        st.attach.queued_bg_load.set(true);
    }
    s.later(Box::new(|app: &mut App, tx: &mut Tx| {
        if let Some(st) = app.kernel.slots.try_untracked(&COMPOSER_INPUT_SPLIT) {
            st.attach.queued_bg_load.set(false);
        }
        if has_external_demand(app) { request_load(app, false, Some(tx)); }
    }));
}

fn enqueue_attach(s: &mut App, item: PendingAttach, tx: Option<&mut Tx>) {
    let stale = {
        let a = &mut s.kernel.slots.get_or_default_mut_untracked(&COMPOSER_INPUT_SPLIT).attach;
        if a.is_stale() { let _changed = a.mark_stale(); true }
        else { drop(push_bounded(&mut a.pending, item)); false }
    };
    s.kernel.slots.touch(&COMPOSER_INPUT_SPLIT);
    if stale {
        if let Some(tx_ref) = tx { sync_wake(s, tx_ref, None); }
        toast_load_failure(s, SURFACE_NAME, true);
    } else {
        request_load(s, true, tx);
    }
}

pub(super) fn has_pending_attach(s: &App) -> bool {
    s.kernel.slots.get(&COMPOSER_INPUT_SPLIT).attach.pending.iter()
        .any(|item| item.blocks_send() && item.is_valid(s))
}

fn settle_ready(a: &mut AttachSplit, module: AttachModule, changed: bool) -> PollStep {
    let became_ready = a.phase != LoadPhase::Initialized;
    if became_ready {
        a.phase = LoadPhase::Initialized;
        a.explicit_request = false;
        a.failure_toast_shown = false;
        a.clear_waker();
    }
    let pending = std::mem::take(&mut a.pending);
    PollStep {
        changed: changed || became_ready || !pending.is_empty(),
        outcome: Outcome::Ready { became_ready },
        module: Some(module),
        pending,
    }
}

fn step_slot(s: &mut App, invalid: &[bool], external: bool, tx: &mut Tx) -> PollStep {
    let a = &mut s.kernel.slots.get_or_default_mut_untracked(&COMPOSER_INPUT_SPLIT).attach;
    let mut changed = a.prune_pending(invalid);
    if let Some(module) = a.slot.value().copied() {
        return settle_ready(a, module, changed);
    }
    let demand = external || a.has_local_demand();
    if !demand {
        if a.is_stale() {
            return empty_step(changed || a.mark_stale(), Outcome::Failed { stale: true, show_toast: false });
        }
        if a.is_active() {
            a.wake_gate.disarm();
            changed |= a.slot.reset(tx);
        }
        if a.phase.is_requested() {
            changed |= a.restore_phase_if_idle();
        }
        return empty_step(changed, Outcome::Pending { due: None });
    }
    let waiting = a.slot.is_waiting_retry();
    let drove = drive_requested(a, tx);
    changed |= drove;
    let poll_now = (!waiting && a.slot.is_loading())
        || (waiting && is_due(a.slot.next_wake_at(), tx.clock()))
        || a.slot.value().is_some();
    if !drove && poll_now { changed |= a.slot.poll(tx); }
    if let Some(module) = a.slot.value().copied() {
        return settle_ready(a, module, changed);
    }
    if let Some(stale) = slot_failed_stale(&a.slot) {
        let had_valid = !a.pending.is_empty();
        let transitioned = !matches!(a.phase, LoadPhase::Failed { stale: prev } if prev == stale);
        let show_toast = transitioned && had_valid && a.explicit_request && !a.failure_toast_shown;
        let cleared = if stale {
            a.mark_stale()
        } else {
            a.wake_gate.disarm();
            a.phase = LoadPhase::Failed { stale: false };
            let dropped = !a.pending.is_empty();
            a.pending.clear();
            dropped
        };
        a.explicit_request = false;
        if transitioned { a.failure_toast_shown |= show_toast; }
        return empty_step(changed || cleared || transitioned, Outcome::Failed { stale, show_toast });
    }
    empty_step(changed, Outcome::Pending { due: a.is_active().then(|| a.slot.next_wake_at()).flatten() })
}

fn replay_attach(s: &mut App, m: AttachModule, item: PendingAttach, tx: &mut Tx) -> bool {
    if !item.is_valid(s) { return false; }
    match item {
        PendingAttach::AttachPath { path, .. } => (m.attach_path)(s, &path),
        PendingAttach::AttachHandles { handles, .. } => (m.attach_handles)(s, handles),
        PendingAttach::AttachWebFiles { files, .. } => (m.attach_web_files)(s, files),
        PendingAttach::PickedHandles { handles, .. } => (m.handle_picked_file_handles)(s, Ok(Some(handles)), tx),
        PendingAttach::UploadClipboard { name, mime, bytes, .. } => (m.upload_clipboard)(s, name, &mime, bytes),
        PendingAttach::StageIncompatibleAudio { .. } => { let _staged = (m.stage_incompatible_audio)(s); }
        PendingAttach::CancelUpload { id, .. } => (m.cancel_upload)(s, &id),
    }
    true
}

fn poll(s: &mut App, tx: &mut Tx) -> bool { poll_with_status(s, tx).0 }

pub(super) fn poll_with_status(s: &mut App, tx: &mut Tx) -> (bool, bool) {
    let Some((needs_step, invalid, want_waker)) = s.kernel.slots.try_untracked(&COMPOSER_INPUT_SPLIT).map(|st| {
        let a = &st.attach;
        let needs_step = a.phase.is_requested()
            || a.is_active()
            || (a.phase != LoadPhase::Initialized && a.slot.value().is_some())
            || (a.phase == LoadPhase::Initialized && !a.pending.is_empty());
        let invalid = if a.pending.is_empty() { Vec::new() } else { a.pending.iter().map(|i| !i.is_valid(s)).collect() };
        let has_valid_pending = invalid.iter().any(|&bad| !bad);
        let want_waker = !a.is_settled_terminal()
            && (has_valid_pending || a.active_pickers.load(Ordering::Acquire) > 0);
        (needs_step, invalid, want_waker)
    }) else { return (false, false) };
    let any_invalid = invalid.iter().any(|&b| b);
    if !needs_step {
        if !any_invalid { return (false, false); }
        let changed = s.kernel.slots.try_get_mut_untracked(&COMPOSER_INPUT_SPLIT)
            .is_some_and(|st| st.attach.prune_pending(&invalid));
        if changed { s.kernel.slots.touch(&COMPOSER_INPUT_SPLIT); }
        return (changed, false);
    }
    let external = has_external_demand(s);
    if external || want_waker { ensure_waker(s); }
    let step = step_slot(s, &invalid, external, tx);
    if step.changed { s.kernel.slots.touch(&COMPOSER_INPUT_SPLIT); }
    match step.outcome {
        Outcome::Pending { due } => {
            sync_wake(s, tx, due);
            (step.changed, false)
        }
        Outcome::Failed { stale, show_toast } => {
            sync_wake(s, tx, None);
            if show_toast { toast_load_failure(s, SURFACE_NAME, stale); }
            (step.changed, false)
        }
        Outcome::Ready { became_ready } => {
            sync_wake(s, tx, None);
            let Some(module) = step.module else { return (step.changed, false) };
            let mut replayed = false;
            if became_ready {
                let drop_state = Tracked::untracked(s.composer_ext.attach.queue_tracked()).drop;
                if matches!(drop_state, Dropzone::Landed | Dropzone::Leaving { .. }) {
                    replayed |= (module.dropzone_poll)(s, tx);
                }
            }
            let mut replayed_attach = false;
            for item in step.pending {
                replayed_attach |= replay_attach(s, module, item, tx);
            }
            let mut uploads_polled = false;
            if replayed_attach || (became_ready && !Tracked::untracked(s.composer_ext.attach.queue_tracked()).uploads.is_empty()) {
                replayed = true;
                replayed |= (module.poll_uploads)(s, tx);
                uploads_polled = true;
            }
            (step.changed || became_ready || replayed, uploads_polled)
        }
    }
}

pub(super) fn attach_path(s: &mut App, path: &Path) {
    if let Some(m) = ready_module(s) { (m.attach_path)(s, path); return; }
    if !crate::dropzone::accepts_attachments(s) { return; }
    let origin = Box::new(ComposerOrigin::capture(s));
    enqueue_attach(s, PendingAttach::AttachPath { path: path.to_path_buf(), origin }, None);
}

pub(super) fn attach_handles(s: &mut App, handles: Vec<FileHandle>) {
    if let Some(m) = ready_module(s) { (m.attach_handles)(s, handles); return; }
    if handles.is_empty() || !crate::dropzone::accepts_attachments(s) { return; }
    let origin = Box::new(ComposerOrigin::capture(s));
    enqueue_attach(s, PendingAttach::AttachHandles { handles, origin }, None);
}

pub(super) fn attach_web_files(s: &mut App, files: Vec<WebFile>) {
    if let Some(m) = ready_module(s) { (m.attach_web_files)(s, files); return; }
    if files.is_empty() || !crate::dropzone::accepts_attachments(s) { return; }
    let origin = Box::new(ComposerOrigin::capture(s));
    enqueue_attach(s, PendingAttach::AttachWebFiles { files, origin }, None);
}

pub(super) fn handle_picked_file_handles(s: &mut App, result: PickedHandlesResult, tx: &mut Tx) {
    if let Some(m) = ready_module(s) { (m.handle_picked_file_handles)(s, result, tx); return; }
    let origin = ComposerOrigin::capture(s);
    on_picked_handles(s, result, origin, tx);
}

pub(super) fn upload_clipboard(s: &mut App, name: String, mime: &str, bytes: Vec<u8>) {
    if let Some(m) = ready_module(s) { (m.upload_clipboard)(s, name, mime, bytes); return; }
    if !s.live() {
        crate::status_toast::fail(s, t!("rune.attach.failed"), t!("common.requestFailed"));
        return;
    }
    if !crate::dropzone::accepts_attachments(s) { return; }
    let origin = Box::new(ComposerOrigin::capture(s));
    enqueue_attach(s, PendingAttach::UploadClipboard { name, mime: mime.to_owned(), bytes, origin }, None);
}

pub(super) fn stage_incompatible_audio(s: &mut App) -> bool {
    if let Some(m) = ready_module(s) { return (m.stage_incompatible_audio)(s); }
    if !has_incompatible_inline_audio(s) { return false; }
    let origin = Box::new(ComposerOrigin::capture(s));
    enqueue_attach(s, PendingAttach::StageIncompatibleAudio { origin }, None);
    true
}

pub(super) fn poll_uploads(s: &mut App, tx: &mut Tx) -> bool {
    if let Some(m) = ready_module(s) { return (m.poll_uploads)(s, tx); }
    if !Tracked::untracked(s.composer_ext.attach.queue_tracked()).uploads.is_empty() {
        request_load(s, false, Some(tx));
    }
    false
}

pub(super) fn cancel_upload(s: &mut App, id: &str) {
    if let Some(m) = ready_module(s) { (m.cancel_upload)(s, id); return; }
    let exists = Tracked::untracked(s.composer_ext.attach.queue_tracked())
        .uploads.list().iter().any(|u| u.id == id);
    if !exists { return; }
    let origin = Box::new(ComposerOrigin::capture(s));
    enqueue_attach(s, PendingAttach::CancelUpload { id: id.to_owned(), origin }, None);
}

pub(super) fn pick_attachment(s: &mut App, tx: &mut Tx) {
    if let Some(m) = ready_module(s) { (m.pick_attachment)(s, tx); return; }
    if !crate::dropzone::accepts_attachments(s) { return; }
    let origin = ComposerOrigin::capture(s);
    let count = {
        let a = &s.kernel.slots.get_or_default_mut_untracked(&COMPOSER_INPUT_SPLIT).attach;
        a.active_pickers.fetch_add(1, Ordering::AcqRel);
        Arc::clone(&a.active_pickers)
    };
    let guard = PickerGuard { count, done: AtomicBool::new(false) };
    // Warm `composer_attachments` while the browser file picker is open, keeping `tx.pick_files`
    // synchronous inside the triggering user gesture.
    request_load(s, false, Some(tx));
    let options = FileDialogOptions { title: t!("rune.attach.pickerTitle").into(), directory: None, ..Default::default() };
    tx.pick_files(options, move |app: &mut App, result, tx: &mut Tx| {
        guard.finish();
        let mapped = result.map_err(|e| e.to_string());
        if ready_module(app).is_some() {
            if !origin.is_valid(app, false) { return; }
            if matches!(&mapped, Ok(Some(h)) if !h.is_empty()) && !crate::dropzone::accepts_attachments(app) { return; }
            // Dispatch via `ComposerInputModule` so its split-`wasm32` field stays meaningfully read;
            // `ready_module(app)` is `Some` above, so `handle_picked_file_handles` cannot recurse.
            (super::vtable::attach_only_module().handle_picked_file_handles)(app, mapped, tx);
            return;
        }
        on_picked_handles(app, mapped, origin.clone(), tx);
        cancel_unsettled(app, tx);
    });
}

fn on_picked_handles(s: &mut App, result: PickedHandlesResult, origin: ComposerOrigin, tx: &mut Tx) {
    if !origin.is_valid(s, false) { return; }
    match result {
        Ok(Some(handles)) if !handles.is_empty() => {
            if crate::dropzone::accepts_attachments(s) {
                enqueue_attach(s, PendingAttach::PickedHandles { handles, origin: Box::new(origin) }, Some(tx));
            }
        }
        Ok(Some(_) | None) => {
            if crate::auto_focus_composer(tx) && s.has_composer() {
                tx.instant();
                s.composer.focused = true;
            }
        }
        Err(err) => crate::status_toast::fail(s, t!("rune.status.filePickerFailed"), err),
    }
}

pub(super) fn toast_card(s: &App, p: &Pal, content_shows: bool) -> El {
    if let Some(m) = ready_tracked(s) { return (m.toast_card)(s, p, content_shows); }
    if !s.composer_ext.attach.uploads.is_empty() { maybe_schedule_background_load(s); }
    el().key("upload-toast-empty").inert()
}

pub(super) fn dropzone_hover(s: &mut App, over: bool, tx: &mut Tx) {
    if let Some(m) = ready_module(s) { (m.dropzone_hover)(s, over, tx); return; }
    let cur = Tracked::untracked(s.composer_ext.attach.queue_tracked()).drop;
    if over || cur != Dropzone::Idle {
        let event = if over { Event::Enter } else { Event::Leave { now: tx.clock(), input: s.attachment_input() } };
        let _applied = apply_effect(matches!(cur, Dropzone::Leaving { .. }), step(&mut s.composer_ext.attach.drop, event), tx);
    }
    if over { request_load(s, false, Some(tx)); } else { cancel_unsettled(s, tx); }
}

pub(super) fn dropzone_drop(s: &mut App, paths: &[PathBuf], tx: &mut Tx) {
    if let Some(m) = ready_module(s) { (m.dropzone_drop)(s, paths, tx); return; }
    let cur = Tracked::untracked(s.composer_ext.attach.queue_tracked()).drop;
    if paths.is_empty() && cur == Dropzone::Idle { return; }
    if cur != Dropzone::Idle {
        let _applied = apply_effect(matches!(cur, Dropzone::Leaving { .. }), step(&mut s.composer_ext.attach.drop, Event::Dropped), tx);
    }
    if !paths.is_empty() {
        tx.follow_edge();
        for path in paths { attach_path(s, path); }
    }
}

pub(super) fn dropzone_poll(s: &mut App, tx: &mut Tx) -> bool {
    if let Some(m) = ready_module(s) { return (m.dropzone_poll)(s, tx); }
    let zone = Tracked::untracked(s.composer_ext.attach.queue_tracked()).drop;
    if !matches!(zone, Dropzone::Landed | Dropzone::Leaving { .. }) { return false; }
    let now = tx.clock();
    let event = match zone {
        Dropzone::Landed => Event::Settled { now, input: s.attachment_input() },
        _ => Event::Tick { now },
    };
    let applied = apply_effect(matches!(zone, Dropzone::Leaving { .. }), step(&mut s.composer_ext.attach.drop, event), tx);
    if applied && !Tracked::untracked(s.composer_ext.attach.queue_tracked()).drop.shown() {
        cancel_unsettled(s, tx);
    }
    applied
}

pub(super) fn dropzone_overlay(s: &App, p: &Pal, (w, h): (f32, f32)) -> El {
    if let Some(m) = ready_tracked(s) { return (m.dropzone_overlay)(s, p, (w, h)); }
    let zone = s.composer_ext.attach.drop;
    if zone.shown() && w > 0.0 && h > 0.0 { maybe_schedule_background_load(s); }
    let curve = if AppEnv::reduced_motion(s) { Anim::INSTANT } else { fade().into() };
    el().key("drop-layer").absolute(0.0, 0.0).w_full().h_full().inert()
        .opacity(if zone.shown() { 1.0 } else { 0.0 }).opacity_motion(curve)
}
