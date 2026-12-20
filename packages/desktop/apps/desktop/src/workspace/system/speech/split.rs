//! Speech formatting helpers and the shared lazy WebAssembly code-splitting boundary
//! (`#[rune::split("shell_assist")]`) for assistive live-region speech (`workspace/system/speech`)
//! and the off-by-default Snooze tabs lab (`shell/tabs/snooze`).
//!
//! The pure helpers (`DockStamp`, `current_dock_stamp`, `dock_request`, `join_queued`,
//! `permission_words`, `reply_summary`) compile on all targets and remain reachable only from
//! `speech`'s active-listening paths, so `rune split` moves them into `shell_assist` automatically
//! on split `wasm32` builds. [`lazy`] compiles strictly under `all(target_arch = "wasm32", rune_wasm_split)`.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use opencode_kit::model::{Message, Part, Pending};
use rune::Tracked;

use super::Say;
use crate::App;

/// A finished reply's summary is cut here, in characters (trimmed to a word boundary).
const REPLY_MAX: usize = 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DockStamp {
    route: (u64, u64), pending: (u64, u64), sessions_lineage: (u64, u64), checkout: (u64, u64),
    settings: (u64, u64), question: (u64, u64), language: (u64, u64),
}

#[inline]
fn cell_tv<T>(t: &Tracked<T>) -> (u64, u64) { (Tracked::id(t), Tracked::version(t)) }

pub(super) fn current_dock_stamp(app: &App) -> DockStamp {
    let slots = &app.kernel.slots;
    DockStamp {
        route: cell_tv(&app.route),
        pending: cell_tv(&app.pending),
        sessions_lineage: crate::session_cost::sessions_lineage_version(app),
        checkout: cell_tv(app.checkout.tracked()),
        settings: cell_tv(&app.settings),
        question: slots.try_tracked(&crate::question::QUESTION).map_or((0, 0), cell_tv),
        language: cell_tv(&app.appearance_state.language),
    }
}

/// The request the open page's dock shows: its id, what a reader hears, and the key of what
/// takes focus.
pub(super) fn dock_request(app: &App) -> Option<(String, String, String)> {
    if let Some(Pending::Permission { id, session, action, resources, automation, .. }) = session_view::dock::permission::asked(app) {
        let base = match automation {
            Some(job) => {
                let target = [job.command.as_str(), job.code.as_str(), job.prompt.as_str()]
                    .into_iter()
                    .find(|s| !s.trim().is_empty())
                    .or_else(|| resources.first().map(String::as_str).filter(|s| !s.trim().is_empty()));
                let q = session_view::dock::permission::automation_question(&action);
                match target {
                    Some(t) => format!("{}: {q}. {t}", job.name),
                    None => format!("{}: {q}", job.name),
                }
            }
            None => permission_words(&action, resources.first().map(String::as_str)),
        };
        let words = match session_view::dock::permission::origin(app, &session) {
            Some(who) => format!("{who}: {base}"),
            None => base,
        };
        return Some((id, words, session_view::dock::permission::PERMISSION_FOCUS.to_owned()));
    }
    let form = session_view::dock::question::asking(app)?;
    let field = form.fields.first();
    let ask = field.map(|f| if f.description.is_empty() { f.title.as_str() } else { f.description.as_str() }).unwrap_or("");
    Some((form.id.clone(), format!("{}. {ask}", opencode_i18n::t!("notification.question.title")), session_view::dock::question::initial_focus(app)))
}

pub(super) fn join_queued(mut queued: Vec<Say>) -> String {
    queued.retain(|s| !s.words.trim().is_empty());
    if queued.len() <= 1 { return queued.pop().map_or_else(String::new, |s| s.words); }
    let cap: usize = queued.iter().map(|s| s.words.len()).sum::<usize>() + (queued.len() - 1) * 2;
    let mut out = String::with_capacity(cap);
    for (i, s) in queued.into_iter().enumerate() {
        if i > 0 { out.push_str(". "); }
        out.push_str(&s.words);
    }
    out
}

/// "Permission required. Run shell commands. git push origin main".
pub(super) fn permission_words(action: &str, target: Option<&str>) -> String {
    let title = opencode_i18n::t!("notification.permission.title");
    let what = session_view::dock::permission::description(action).unwrap_or_else(|| crate::turns::tool_title(action));
    let parts = [title, what, target.unwrap_or("")];
    let (mut cap, mut count) = (0usize, 0usize);
    for p in parts {
        if !p.is_empty() { cap += p.len(); count += 1; }
    }
    let mut out = String::with_capacity(cap + count.saturating_sub(1) * 2);
    for p in parts {
        if !p.is_empty() {
            if !out.is_empty() { out.push_str(". "); }
            out.push_str(p);
        }
    }
    out
}

/// Summary of the current turn's last assistant reply: joins its non-blank text parts without
/// Markdown emphasis marks and trims to a word boundary at [`REPLY_MAX`] characters.
pub(super) fn reply_summary(app: &App, sid: &str) -> Option<String> {
    let assistant = app.transcripts.get(sid)?.messages.iter().rev().take_while(|m| !matches!(m, Message::User { .. })).find_map(|m| match m {
        Message::Assistant(a) if a.parts.iter().any(|p| matches!(p, Part::Text { text } if !text.is_blank())) => Some(a),
        _ => None,
    })?;
    let (mut out, mut chars, mut truncated) = (String::new(), 0usize, false);
    'parts: for part in assistant.parts.iter() {
        let Part::Text { text } = part else { continue };
        if text.is_blank() { continue; }
        let (raw, mut in_fence) = (text.as_cow(), false);
        for line in raw.lines().map(str::trim) {
            if line.starts_with("```") || line.starts_with("~~~") { in_fence = !in_fence; continue; }
            let cleaned = if in_fence { line } else { line.trim_start_matches(['#', '*', '-', '>', ' ']) };
            let mut wrote = false;
            for c in cleaned.chars() {
                if !in_fence && matches!(c, '*' | '`' | '_') { continue; }
                let need = usize::from(!wrote && !out.is_empty()) + 1;
                if chars + need > REPLY_MAX { truncated = true; break 'parts; }
                if !wrote && !out.is_empty() { out.push(' '); }
                out.push(c);
                chars += need;
                wrote = true;
            }
        }
    }
    if truncated {
        if let Some(cut) = out.rfind(char::is_whitespace) && out[..cut].chars().count() >= REPLY_MAX / 2 {
            out.truncate(cut);
        }
        let end = out.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ':')).len();
        out.truncate(end);
        out.push('\u{2026}');
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod lazy {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, Weak};

    use opencode_kernel::Slot;
    use opencode_kit::servers::ServerKey;
    use rune::split::{SplitSlot, slot};
    use rune::{Tracked, Tx, WakeKey, Waker};
    use serde_json::Value;

    use crate::App;
    use crate::jobs::Apply;
    use crate::popup::{Item, Menu};
    use crate::surfaces::split::{LoadPhase, push_bounded, slot_failed_stale, toast_load_failure, wake_app};
    use crate::tabs::snooze::{self, How};

    // ASCII "shl_asst": even LSB (0x74) stays disjoint from `cold_pack`'s odd `| 1` keys, and
    // high byte 0x73 stays disjoint from dynamic 0x0100_/0x0200_ allocators.
    const SHELL_ASSIST_WAKE_KEY: WakeKey = WakeKey::new(0x7368_6c5f_6173_7374);
    const SURFACE_NAME: &str = "snooze tabs";
    const MAX_FORGET_IDS_PER_SERVER: usize = 256;
    const SPEECH_RETRY_BASE_SECS: f64 = 5.0;
    const SPEECH_RETRY_MAX_SECS: f64 = 60.0;
    fn speech_backoff_secs(attempt: u32) -> f64 { (SPEECH_RETRY_BASE_SECS * f64::from(1u32 << attempt.min(4))).min(SPEECH_RETRY_MAX_SECS) }
    static SHELL_ASSIST_SPLIT: Slot<ShellAssistSplit> = Slot::new_untracked_mut();

    /// Exact server checkout key and live `ServerJobs` token (`Weak::ptr_eq`).
    #[derive(Clone, Debug)]
    pub(crate) struct ServerStamp { key: ServerKey, token: Weak<()> }
    impl ServerStamp {
        pub(crate) fn capture_active(s: &App) -> Self { Self { key: s.checkout.active_untracked().clone(), token: s.server_jobs_token() } }
        fn capture_for(s: &mut App, key: &ServerKey) -> Option<Self> {
            let token = if *s.checkout.active_untracked() == *key { Some(s.server_jobs_token()) }
                else { crate::servers::runtime::with_server_no_snap(s, key, |app| app.server_jobs_token()) }?;
            token.upgrade()?;
            Some(Self { key: key.clone(), token })
        }
        #[inline] fn matches_active(&self, s: &App) -> bool {
            *s.checkout.active_untracked() == self.key
                && self.token.upgrade().is_some()
                && Weak::ptr_eq(&self.token, &s.server_jobs_token())
        }
        pub(crate) fn with_live<R>(&self, s: &mut App, f: impl FnOnce(&mut App) -> R) -> Option<R> {
            self.token.upgrade()?;
            if *s.checkout.active_untracked() == self.key { return self.matches_active(s).then(|| f(s)); }
            crate::servers::runtime::with_server_no_snap(s, &self.key, |app| self.matches_active(app).then(|| f(app))).flatten()
        }
    }

    /// Exact tab identity (`uid` + `ServerStamp`) preventing `App::tab_at` cross-server fallback.
    pub(crate) struct TabOrigin { uid: String, server: ServerStamp }
    impl TabOrigin {
        pub(crate) fn capture(s: &mut App, key: &str) -> Option<Self> {
            let (uid, server_key) = s.tab(key).filter(|t| !t.is_draft()).map(|t| (t.uid(), t.server.clone()))?;
            Some(Self { uid, server: ServerStamp::capture_for(s, &server_key)? })
        }
        fn still_open(&self, s: &mut App) -> bool {
            let found = Tracked::untracked(&s.tabs).iter().any(|t| !t.is_draft() && t.server == self.server.key && t.uid_eq(&self.uid));
            found && self.server.with_live(s, |_| ()).is_some()
        }
    }

    /// `Copy` vtable of 11 plain function pointers returned across `#[rune::split("shell_assist")]`.
    #[derive(Clone, Copy)]
    pub(crate) struct ShellAssistModule {
        pub(in crate::workspace::system::speech) speech_event: fn(&mut App, &str, &Value, &str),
        pub(in crate::workspace::system::speech) speech_poll_active: fn(&mut App, &mut Tx, f64),
        pub(in crate::workspace::system::speech) speech_terminal_key: fn(&mut App, &str, &str),
        pub(crate) snooze_restore_raw: fn(&mut App, &str),
        pub(crate) snooze_poll: fn(&mut App, &mut Tx) -> bool,
        pub(crate) snooze_tab: fn(&mut App, &str, i64, &mut Tx),
        pub(crate) snooze_forget: fn(&mut App, &ServerKey, &[String]),
        pub(crate) snooze_wake: fn(&mut App, &str, How, &mut Tx),
        pub(crate) snooze_rows: fn(&App, &dyn Fn(&str) -> bool) -> Vec<Item>,
        pub(crate) snooze_submenu: fn(&App) -> Menu,
        pub(crate) snooze_run_menu: fn(&mut App, &str, &str, &mut Tx) -> bool,
    }

    fn build_module() -> ShellAssistModule {
        ShellAssistModule {
            speech_event: super::super::event_body,
            speech_poll_active: super::super::poll_active,
            speech_terminal_key: super::super::terminal_key_impl,
            snooze_restore_raw: snooze::restore_raw_impl,
            snooze_poll: snooze::poll_impl,
            snooze_tab: snooze::snooze_impl,
            snooze_forget: snooze::forget_impl,
            snooze_wake: snooze::wake_impl,
            snooze_rows: snooze::rows_impl,
            snooze_submenu: snooze::submenu_impl,
            snooze_run_menu: snooze::run_menu_impl,
        }
    }

    #[rune::split("shell_assist")]
    pub(crate) async fn load_shell_assist_module() -> ShellAssistModule { build_module() }

    /// Interactive snooze action queued while `shell_assist` is still downloading.
    pub(crate) enum PendingSnooze {
        Snooze { origin: TabOrigin, until_ms: i64 },
        RunMenu { origin: TabOrigin, id: &'static str },
        Wake { uid: String, server: ServerStamp, how: How },
    }

    struct PendingBatch { restore: Option<Arc<str>>, actions: VecDeque<PendingSnooze>, forgets: VecDeque<(ServerKey, Vec<String>)> }

    struct ShellAssistSplit { slot: SplitSlot<ShellAssistModule>, lazy: State, phase: LoadPhase }
    impl Default for ShellAssistSplit {
        fn default() -> Self {
            Self { slot: slot(load_shell_assist_module).with_wake_key(SHELL_ASSIST_WAKE_KEY), lazy: State::default(), phase: LoadPhase::Idle }
        }
    }

    #[derive(Default)]
    struct State {
        schedule_poll: Option<Waker>,
        wake_gate: Arc<WakeGate>,
        speech_wanted: bool,
        snooze_lab_wanted: bool,
        restore_attempted: bool,
        explicit_snooze_pending: bool,
        failure_toast_shown: bool,
        stale_toast_shown: bool,
        needs_cancel_wake: bool,
        speech_retry_at: Option<f64>,
        speech_retry_attempt: u32,
        pending_restore: Option<Arc<str>>,
        pending_forgets: VecDeque<(ServerKey, Vec<String>)>,
        pending_snooze: VecDeque<PendingSnooze>,
    }
    impl State {
        fn has_snooze_work(&self) -> bool { self.pending_restore.is_some() || !self.pending_snooze.is_empty() }
        fn has_restore_demand(&self) -> bool { self.pending_restore.is_some() && !self.restore_attempted }
        fn has_snooze_demand(&self) -> bool { self.has_restore_demand() || !self.pending_snooze.is_empty() }
        fn has_demand(&self, snooze_active: bool) -> bool { self.speech_wanted || snooze_active || self.has_snooze_demand() }
        fn wanted(&self, is_speech: bool) -> bool { if is_speech { self.speech_wanted } else { self.snooze_lab_wanted } }
        fn clear_flags(&mut self) {
            (self.failure_toast_shown, self.stale_toast_shown, self.explicit_snooze_pending, self.restore_attempted, self.needs_cancel_wake) = (false, false, false, false, false);
            (self.speech_retry_at, self.speech_retry_attempt) = (None, 0);
        }
        fn push_forget(&mut self, server: ServerKey, ids: Vec<String>) {
            let append = |dst: &mut Vec<String>, src: Vec<String>| for id in src {
                if dst.contains(&id) { continue; }
                if dst.len() >= MAX_FORGET_IDS_PER_SERVER { dst.remove(0); }
                dst.push(id);
            };
            if let Some((_, existing)) = self.pending_forgets.iter_mut().find(|(k, _)| *k == server) { append(existing, ids); return; }
            let mut dedup = Vec::with_capacity(ids.len().min(MAX_FORGET_IDS_PER_SERVER));
            append(&mut dedup, ids);
            if !dedup.is_empty() { let _evicted = push_bounded(&mut self.pending_forgets, (server, dedup)); }
        }
    }

    enum Outcome {
        Pending { loading: bool },
        Failed { stale: bool, show_toast: bool, retry_at: Option<f64> },
        Ready { module: ShellAssistModule, became_ready: bool, pending: PendingBatch },
    }

    #[inline] fn slot_ref(s: &App) -> Option<&ShellAssistSplit> { s.kernel.slots.try_untracked(&SHELL_ASSIST_SPLIT) }
    #[inline] fn slot_tracked(s: &App) -> Option<&ShellAssistSplit> { s.kernel.slots.try_get(&SHELL_ASSIST_SPLIT) }
    #[inline] fn slot_mut(s: &mut App) -> Option<&mut ShellAssistSplit> { s.kernel.slots.try_get_mut_untracked(&SHELL_ASSIST_SPLIT) }
    #[inline] fn slot_init(s: &mut App) -> &mut ShellAssistSplit { s.kernel.slots.get_or_default_mut_untracked(&SHELL_ASSIST_SPLIT) }
    #[inline] fn ready_of(st: Option<&ShellAssistSplit>) -> Option<ShellAssistModule> {
        let st = st?;
        (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
    }
    #[inline] pub(crate) fn ready_module(s: &App) -> Option<ShellAssistModule> { ready_of(slot_ref(s)) }
    #[inline] pub(crate) fn ready_tracked(s: &App) -> Option<ShellAssistModule> { ready_of(slot_tracked(s)) }
    #[inline] fn snooze_enabled(s: &App) -> bool { Tracked::untracked(&s.settings).snooze_tabs() }
    #[inline] fn is_slot_stale(st: &ShellAssistSplit) -> bool {
        matches!(st.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&st.slot) == Some(true)
    }
    #[inline] pub(crate) fn has_pending_snooze_work(s: &App) -> bool { slot_ref(s).is_some_and(|st| st.lazy.has_snooze_work()) }
    #[inline] pub(crate) fn has_pending_snooze_demand(s: &App) -> bool { slot_ref(s).is_some_and(|st| st.lazy.has_snooze_demand()) }
    #[inline] pub(crate) fn has_pending_snooze_restore(s: &App) -> bool { slot_tracked(s).is_some_and(|st| st.lazy.pending_restore.is_some()) }
    #[inline] pub(in crate::workspace::system::speech) fn is_speech_loading(s: &App) -> bool {
        slot_ref(s).is_some_and(|st| st.lazy.speech_wanted && !matches!(st.phase, LoadPhase::Initialized | LoadPhase::Failed { stale: true }))
    }

    #[derive(Default)]
    struct WakeGate { next_gen: AtomicU64, armed_gen: AtomicU64, bits: AtomicU64, failed: AtomicBool }
    impl WakeGate {
        fn arm(&self, bits: u64, now_past_due: bool) -> Option<u64> {
            let same = self.bits.load(Ordering::Acquire) == bits;
            if same && (self.armed_gen.load(Ordering::Acquire) != 0 || (self.failed.load(Ordering::Acquire) && !now_past_due)) {
                return None;
            }
            let mut id = self.next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
            if id == 0 { id = self.next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1); }
            self.bits.store(bits, Ordering::Release);
            self.failed.store(false, Ordering::Release);
            self.armed_gen.store(id, Ordering::Release);
            Some(id)
        }
        fn mark_failed(&self, id: u64) { if self.take_fired(id) { self.failed.store(true, Ordering::Release); } }
        fn disarm(&self) { self.armed_gen.store(0, Ordering::Release); self.failed.store(false, Ordering::Release); }
        fn take_fired(&self, id: u64) -> bool { self.armed_gen.compare_exchange(id, 0, Ordering::AcqRel, Ordering::Acquire).is_ok() }
    }
    fn build_poll_waker(s: &App, on_poll: fn(&mut App, &mut Tx) -> bool) -> Waker {
        let queued = Arc::new(AtomicBool::new(false));
        let deliver = Mutex::new(s.deliverer());
        Arc::new(move || {
            if queued.swap(true, Ordering::AcqRel) { return; }
            let clear = Arc::clone(&queued);
            let job: Apply = Box::new(move |app: &mut App, tx: &mut Tx| {
                clear.store(false, Ordering::Release);
                let _polled = on_poll(app, tx);
            });
            match deliver.lock() { Ok(send) => send(job), Err(poisoned) => (poisoned.into_inner())(job) }
        })
    }
    fn arm_deadline(gate: &Arc<WakeGate>, schedule: &Waker, due: Option<f64>, now: f64) {
        let Some(due) = due.filter(|d| d.is_finite()) else { gate.disarm(); return; };
        if !now.is_finite() { return; }
        let Some(window) = web_sys::window() else { return };
        let Some(id) = gate.arm(due.to_bits(), now >= due) else { return };
        let (gate_clone, schedule) = (Arc::clone(gate), Arc::clone(schedule));
        let delay_ms = ((due - now).max(0.0) * 1000.0).ceil().clamp(1.0, 300_000.0);
        let mut scheduled = false;
        let promise = js_sys::Promise::new(&mut |resolve, _| {
            if let Ok(val) = js_sys::Reflect::get(&window, &wasm_bindgen::JsValue::from_str("setTimeout"))
                && let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(val)
                && func.call2(&window, &resolve, &wasm_bindgen::JsValue::from_f64(delay_ms)).is_ok()
            {
                scheduled = true;
                return;
            }
            let _resolved = resolve.call0(&wasm_bindgen::JsValue::UNDEFINED);
        });
        if !scheduled { gate.mark_failed(id); return; }
        wasm_bindgen_futures::spawn_local(async move {
            let _waited = wasm_bindgen_futures::JsFuture::from(promise).await;
            if gate_clone.take_fired(id) { schedule(); }
        });
    }
    fn ensure_waker(s: &mut App) {
        if slot_ref(s).is_some_and(|st| st.lazy.schedule_poll.is_some()) { return; }
        // Defer caching until `s.waker` is attached so early `App::load_live` calls
        // (such as `snooze::restore`) do not capture a permanently empty wake closure.
        let Some(window_waker) = Tracked::untracked(&s.waker).clone() else { return };
        rune::split::set_stale_build_waker(window_waker);
        let schedule = build_poll_waker(s, poll_slot);
        let st = slot_init(s);
        st.lazy.schedule_poll = Some(Arc::clone(&schedule));
        st.slot.set_waker(schedule);
    }
    fn schedule_poll_now(s: &App) {
        if let Some(schedule) = slot_ref(s).and_then(|st| st.lazy.schedule_poll.clone()) { schedule(); return; }
        s.later(Box::new(|app: &mut App, tx: &mut Tx| { let _polled = poll_slot(app, tx); }));
    }
    fn schedule_cancel_wake(s: &App) { s.later(Box::new(drain_cancel_wake)); }
    #[inline] fn drain_cancel_wake(s: &mut App, tx: &mut Tx) {
        if slot_ref(s).is_none_or(|st| !st.lazy.needs_cancel_wake) { return; }
        if let Some(st) = slot_mut(s) { st.lazy.needs_cancel_wake = false; st.lazy.wake_gate.disarm(); }
        tx.cancel_wake(SHELL_ASSIST_WAKE_KEY);
    }
    fn sync_wake(s: &App, tx: &mut Tx, due: Option<f64>, now: f64) {
        let valid = due.filter(|d| d.is_finite());
        if let Some(st) = slot_ref(s) {
            match st.lazy.schedule_poll.as_ref() {
                Some(schedule) => arm_deadline(&st.lazy.wake_gate, schedule, valid, now),
                None => st.lazy.wake_gate.disarm(),
            }
        }
        if let Some(d) = valid { tx.wake_at_key(SHELL_ASSIST_WAKE_KEY, d); } else { tx.cancel_wake(SHELL_ASSIST_WAKE_KEY); }
    }
    fn restore_phase_if_idle(st: &mut ShellAssistSplit, active: bool) {
        if !active { st.lazy.wake_gate.disarm(); }
        if active || st.phase == LoadPhase::Initialized || matches!(st.phase, LoadPhase::Failed { stale: true }) { return; }
        if !st.slot.is_loading() && !st.slot.is_waiting_retry() {
            st.phase = match slot_failed_stale(&st.slot) {
                Some(true) => LoadPhase::Failed { stale: true },
                Some(false) | None => { st.lazy.failure_toast_shown = false; LoadPhase::Idle }
            };
        } else if st.phase.is_requested() {
            st.phase = LoadPhase::Idle;
        }
    }
    fn mark_stale(st: &mut ShellAssistSplit) -> bool {
        let was_stale = matches!(st.phase, LoadPhase::Failed { stale: true });
        st.phase = LoadPhase::Failed { stale: true };
        st.lazy.wake_gate.disarm();
        st.lazy.explicit_snooze_pending = false;
        st.lazy.restore_attempted = false;
        (st.lazy.speech_retry_at, st.lazy.speech_retry_attempt) = (None, 0);
        let cleared_restore = st.lazy.pending_restore.take().is_some();
        let cleared_actions = !st.lazy.pending_snooze.is_empty() || !st.lazy.pending_forgets.is_empty();
        st.lazy.pending_snooze.clear();
        st.lazy.pending_forgets.clear();
        !was_stale || cleared_restore || cleared_actions
    }
    fn drive_requested(st: &mut ShellAssistSplit, tx: &mut Tx) -> bool {
        let LoadPhase::Requested { retry } = st.phase else { return false };
        if st.slot.is_idle() { st.phase = LoadPhase::Requested { retry: false }; return st.slot.load(tx); }
        if retry && slot_failed_stale(&st.slot) == Some(false) { st.phase = LoadPhase::Requested { retry: false }; return st.slot.retry(tx); }
        false
    }

    fn replay_on_ready(s: &mut App, tx: &mut Tx, module: ShellAssistModule, pending: PendingBatch) -> bool {
        if let Some(raw) = pending.restore { (module.snooze_restore_raw)(s, &raw); }
        let enabled = snooze_enabled(s);
        for action in pending.actions {
            match action {
                PendingSnooze::Snooze { origin, until_ms } => { if enabled && origin.still_open(s) { (module.snooze_tab)(s, &origin.uid, until_ms, tx); } }
                PendingSnooze::RunMenu { origin, id } => { if enabled && origin.still_open(s) { let _handled = (module.snooze_run_menu)(s, &origin.uid, id, tx); } }
                PendingSnooze::Wake { uid, server, how } => {
                    if snooze::has_away_uid_on(s, &uid, &server.key) && server.with_live(s, |_| ()).is_some() {
                        (module.snooze_wake)(s, &uid, how, tx);
                    }
                }
            }
        }
        for (server, ids) in pending.forgets {
            if !ids.is_empty() { (module.snooze_forget)(s, &server, &ids); }
        }
        let snooze_changed = snooze::has_away(s) && (module.snooze_poll)(s, tx);
        if tx.assistive_technology() { (module.speech_poll_active)(s, tx, *s.clock); }
        snooze_changed
    }

    fn request_load(s: &mut App, mut tx: Option<&mut Tx>, explicit: bool) -> bool {
        if ready_module(s).is_some() { return false; }
        ensure_waker(s);
        let (changed, settled, became_stale, show_stale_toast) = {
            let st = slot_init(s);
            let (mut changed, mut became_stale, mut show_stale_toast) = (false, false, false);
            if is_slot_stale(st) {
                became_stale = true;
                changed |= mark_stale(st);
                if explicit && !st.lazy.stale_toast_shown { st.lazy.stale_toast_shown = true; show_stale_toast = true; }
            } else {
                let slot_failed = slot_failed_stale(&st.slot) == Some(false);
                let retry_now = if slot_failed
                    && matches!(st.phase, LoadPhase::Idle | LoadPhase::Failed { stale: false } | LoadPhase::Requested { .. })
                {
                    Some(true)
                } else if st.phase == LoadPhase::Idle {
                    Some(false)
                } else {
                    None
                };
                if explicit { st.lazy.failure_toast_shown = false; }
                if let Some(retry) = retry_now {
                    if retry { st.lazy.speech_retry_at = None; st.lazy.wake_gate.disarm(); st.lazy.failure_toast_shown = false; }
                    st.phase = LoadPhase::Requested { retry };
                    changed = true;
                }
                if let Some(tx_ref) = tx.as_deref_mut() { changed |= drive_requested(st, tx_ref); }
            }
            (changed, st.slot.value().is_some() || st.slot.is_failed(), became_stale, show_stale_toast)
        };
        if changed { s.kernel.slots.touch(&SHELL_ASSIST_SPLIT); }
        if became_stale {
            super::super::clear_loading_events(s);
            if let Some(tx_ref) = tx {
                if let Some(st) = slot_mut(s) { st.lazy.needs_cancel_wake = false; }
                tx_ref.cancel_wake(SHELL_ASSIST_WAKE_KEY);
            } else if slot_mut(s).is_some_and(|st| !std::mem::replace(&mut st.lazy.needs_cancel_wake, true)) {
                schedule_cancel_wake(s);
            }
            if show_stale_toast { toast_load_failure(s, SURFACE_NAME, true); }
            return false;
        }
        let snooze_active = snooze_enabled(s) || snooze::has_away(s);
        let intent = slot_ref(s).is_some_and(|st| st.lazy.has_demand(snooze_active));
        let stay_idle = slot_ref(s).is_some_and(|st| st.phase == LoadPhase::Idle);
        if let Some(tx_ref) = tx {
            if settled && !stay_idle { return poll_slot(s, tx_ref); }
            let due = intent.then(|| slot_ref(s).and_then(|st| st.slot.next_wake_at())).flatten();
            sync_wake(s, tx_ref, due, tx_ref.clock());
            if changed { wake_app(s); }
        } else if changed || (settled && !stay_idle) {
            schedule_poll_now(s);
            wake_app(s);
        }
        false
    }

    fn poll_slot(s: &mut App, tx: &mut Tx) -> bool {
        drain_cancel_wake(s, tx);
        let (now, snooze_active) = (tx.clock(), snooze_enabled(s) || snooze::has_away(s));
        let Some((needs_step, needs_waker, speech_retry_due)) = slot_ref(s).map(|st| {
            let intent = st.lazy.has_demand(snooze_active);
            let active_load = st.slot.is_loading() && !st.slot.is_waiting_retry();
            let backoff_due = st.slot.is_waiting_retry()
                && st.slot.next_wake_at().is_none_or(|d| !d.is_finite() || (now.is_finite() && now >= d));
            let speech_retry_due = st.lazy.speech_wanted && matches!(st.phase, LoadPhase::Failed { stale: false })
                && now.is_finite() && st.lazy.speech_retry_at.is_some_and(|d| !d.is_finite() || now >= d);
            let needs_drive = st.phase.is_requested() && (st.slot.is_idle() || st.slot.is_failed());
            let needs_step = (intent && (needs_drive || active_load || backoff_due)) || speech_retry_due
                || (st.phase != LoadPhase::Initialized && st.slot.value().is_some());
            (needs_step, st.lazy.schedule_poll.is_none(), speech_retry_due)
        }) else { return false };
        if !needs_step {
            let rearm = slot_ref(s).filter(|st| st.lazy.has_demand(snooze_active)).and_then(|st| {
                if st.slot.is_waiting_retry() { st.slot.next_wake_at() }
                else if st.lazy.speech_wanted && matches!(st.phase, LoadPhase::Failed { stale: false }) { st.lazy.speech_retry_at }
                else { None }
            });
            sync_wake(s, tx, rearm, now);
            return false;
        }
        if needs_waker { ensure_waker(s); }
        let (changed, outcome) = {
            let st = slot_init(s);
            let mut changed = false;
            if speech_retry_due && st.lazy.speech_wanted && matches!(st.phase, LoadPhase::Failed { stale: false }) {
                st.lazy.speech_retry_at = None; st.lazy.failure_toast_shown = false; st.lazy.wake_gate.disarm();
                st.phase = LoadPhase::Requested { retry: true }; changed = true;
            }
            if st.phase != LoadPhase::Initialized {
                changed |= drive_requested(st, tx);
                changed |= st.slot.poll(tx);
            }
            if let Some(module) = st.slot.value().copied() {
                let became_ready = st.phase != LoadPhase::Initialized;
                if became_ready {
                    st.phase = LoadPhase::Initialized;
                    st.lazy.clear_flags();
                    st.lazy.wake_gate.disarm();
                }
                let pending = PendingBatch {
                    restore: st.lazy.pending_restore.take(),
                    actions: std::mem::take(&mut st.lazy.pending_snooze),
                    forgets: std::mem::take(&mut st.lazy.pending_forgets),
                };
                let any = changed || became_ready || pending.restore.is_some() || !pending.actions.is_empty() || !pending.forgets.is_empty();
                (any, Outcome::Ready { module, became_ready, pending })
            } else if let Some(stale) = slot_failed_stale(&st.slot) {
                st.lazy.wake_gate.disarm();
                st.lazy.needs_cancel_wake = false;
                let transitioned = !matches!(st.phase, LoadPhase::Failed { stale: prev } if prev == stale);
                let explicit = std::mem::take(&mut st.lazy.explicit_snooze_pending);
                let (show_toast, cleared, retry_at) = if stale {
                    let show = explicit && !st.lazy.stale_toast_shown;
                    if show { st.lazy.stale_toast_shown = true; }
                    (show, mark_stale(st), None)
                } else {
                    let show = explicit && !st.lazy.failure_toast_shown;
                    if show { st.lazy.failure_toast_shown = true; }
                    st.phase = LoadPhase::Failed { stale: false };
                    if st.lazy.pending_restore.is_some() { st.lazy.restore_attempted = true; }
                    let had_actions = !st.lazy.pending_snooze.is_empty();
                    st.lazy.pending_snooze.clear();
                    let had_forgets = st.lazy.pending_restore.is_none() && !st.lazy.pending_forgets.is_empty();
                    if had_forgets { st.lazy.pending_forgets.clear(); }
                    let retry_at = if st.lazy.speech_wanted && now.is_finite() {
                        let due = now + speech_backoff_secs(st.lazy.speech_retry_attempt);
                        st.lazy.speech_retry_attempt = st.lazy.speech_retry_attempt.saturating_add(1);
                        due.is_finite().then_some(due)
                    } else { None };
                    st.lazy.speech_retry_at = retry_at;
                    (show, had_actions || had_forgets, retry_at)
                };
                (changed || transitioned || cleared, Outcome::Failed { stale, show_toast, retry_at })
            } else {
                let intent = st.lazy.has_demand(snooze_active);
                let loading = intent && (st.slot.is_loading() || st.slot.is_waiting_retry() || st.slot.next_wake_at().is_some());
                (changed, Outcome::Pending { loading })
            }
        };
        if changed { s.kernel.slots.touch(&SHELL_ASSIST_SPLIT); }
        match outcome {
            Outcome::Pending { loading } => {
                let still_snooze = snooze_enabled(s) || snooze::has_away(s);
                let due = loading
                    .then(|| slot_ref(s).filter(|st| st.lazy.has_demand(still_snooze)).and_then(|st| st.slot.next_wake_at()))
                    .flatten();
                sync_wake(s, tx, due, tx.clock());
                false
            }
            Outcome::Failed { stale, show_toast, retry_at } => {
                if stale { super::super::clear_loading_events(s); }
                sync_wake(s, tx, retry_at, tx.clock());
                if show_toast { toast_load_failure(s, SURFACE_NAME, stale); }
                false
            }
            Outcome::Ready { module, became_ready, pending } => {
                if became_ready { tx.cancel_wake(SHELL_ASSIST_WAKE_KEY); }
                let snooze_changed = replay_on_ready(s, tx, module, pending);
                if became_ready { wake_app(s); }
                snooze_changed
            }
        }
    }

    fn drive_consumer(s: &mut App, tx: &mut Tx, is_speech: bool) -> bool {
        drain_cancel_wake(s, tx);
        let now = tx.clock();
        let failed_skip = slot_ref(s).filter(|st| st.phase.is_failed()).map(|st| {
            if matches!(st.phase, LoadPhase::Failed { stale: true }) { return true; }
            if !st.lazy.wanted(is_speech) { return false; }
            if !is_speech { return true; }
            !(now.is_finite() && st.lazy.speech_retry_at.is_none_or(|d| !d.is_finite() || now >= d))
        });
        if let Some(skip) = failed_skip {
            if skip { return false; }
            let st = slot_init(s);
            if is_speech { st.lazy.speech_wanted = true; st.lazy.speech_retry_at = None; } else { st.lazy.snooze_lab_wanted = true; }
            return request_load(s, Some(tx), false);
        }
        let needs_req = {
            let st = slot_init(s);
            let flag = if is_speech { &mut st.lazy.speech_wanted } else { &mut st.lazy.snooze_lab_wanted };
            let was = std::mem::replace(flag, true);
            st.phase == LoadPhase::Idle || (!was && st.phase.is_failed())
        };
        if needs_req { return request_load(s, Some(tx), false); }
        poll_slot(s, tx)
    }

    pub(in crate::workspace::system::speech) fn drive_speech(s: &mut App, tx: &mut Tx) { let _polled = drive_consumer(s, tx, true); }
    pub(crate) fn drive_snooze(s: &mut App, tx: &mut Tx) -> bool { drive_consumer(s, tx, false) }

    pub(in crate::workspace::system::speech) fn on_speech_inactive(s: &mut App, tx: &mut Tx) {
        drain_cancel_wake(s, tx);
        if slot_ref(s).is_none_or(|st| st.phase == LoadPhase::Initialized) { return; }
        let snooze_active = snooze_enabled(s) || snooze::has_away(s);
        let (changed, cancel) = slot_mut(s).map_or((false, false), |st| {
            let prev = st.phase;
            let was_wanted = std::mem::replace(&mut st.lazy.speech_wanted, false);
            let had_retry = st.lazy.speech_retry_at.take().is_some();
            st.lazy.speech_retry_attempt = 0;
            let active = snooze_active || st.lazy.has_snooze_demand();
            if !active { restore_phase_if_idle(st, false); }
            let stop_retry = had_retry && st.phase.is_failed();
            if stop_retry { st.lazy.wake_gate.disarm(); }
            let cancel = stop_retry || (!active && (was_wanted || st.slot.next_wake_at().is_some()));
            if cancel { st.lazy.needs_cancel_wake = false; }
            (st.phase != prev, cancel)
        });
        if changed { s.kernel.slots.touch(&SHELL_ASSIST_SPLIT); }
        if cancel { tx.cancel_wake(SHELL_ASSIST_WAKE_KEY); }
    }

    pub(crate) fn on_snooze_idle(s: &mut App, tx: &mut Tx) -> bool {
        drain_cancel_wake(s, tx);
        if slot_ref(s).is_none_or(|st| st.phase == LoadPhase::Initialized) { return false; }
        let (has_bg_work, changed, cancel) = slot_mut(s).map_or((false, false, false), |st| {
            let prev = st.phase;
            let was_lab = std::mem::replace(&mut st.lazy.snooze_lab_wanted, false);
            // Drop queued Snooze/RunMenu actions once the lab turns off while unloaded;
            // keep Wake, pending_restore, and (while pending_restore remains) pending_forgets.
            st.lazy.pending_snooze.retain(|act| matches!(act, PendingSnooze::Wake { .. }));
            if st.lazy.pending_snooze.is_empty() { st.lazy.explicit_snooze_pending = false; }
            if !st.lazy.has_snooze_work() { st.lazy.pending_forgets.clear(); }
            let bg_work = st.lazy.has_snooze_demand();
            let active = st.lazy.speech_wanted || bg_work;
            if !active { restore_phase_if_idle(st, false); }
            let cancel = !active && (was_lab || st.slot.next_wake_at().is_some());
            if cancel { st.lazy.needs_cancel_wake = false; }
            (bg_work, st.phase != prev, cancel)
        });
        if changed { s.kernel.slots.touch(&SHELL_ASSIST_SPLIT); }
        if !has_bg_work {
            if cancel { tx.cancel_wake(SHELL_ASSIST_WAKE_KEY); }
            return false;
        }
        if slot_ref(s).is_some_and(|st| st.phase == LoadPhase::Idle) { return request_load(s, Some(tx), false); }
        poll_slot(s, tx)
    }

    pub(crate) fn request_snooze_restore(s: &mut App, raw: Arc<str>) {
        let (should_load, touch, cancel_later) = {
            let st = slot_init(s);
            if st.phase != LoadPhase::Initialized && is_slot_stale(st) {
                (false, mark_stale(st), !std::mem::replace(&mut st.lazy.needs_cancel_wake, true))
            } else {
                st.lazy.pending_restore = Some(raw);
                st.lazy.restore_attempted = false;
                (true, true, false)
            }
        };
        if touch { s.kernel.slots.touch(&SHELL_ASSIST_SPLIT); }
        if cancel_later { super::super::clear_loading_events(s); schedule_cancel_wake(s); return; }
        if should_load { let _polled = request_load(s, None, false); }
    }
    pub(crate) fn enqueue_snooze_forget(s: &mut App, server: ServerKey, ids: Vec<String>) {
        let has_away = snooze::has_away(s);
        if slot_ref(s).is_none() && !has_away { return; }
        let (should_load, touch, cancel_later) = {
            let st = slot_init(s);
            if st.phase != LoadPhase::Initialized && is_slot_stale(st) {
                (false, mark_stale(st), !std::mem::replace(&mut st.lazy.needs_cancel_wake, true))
            } else if st.lazy.has_snooze_work() || has_away {
                st.lazy.push_forget(server, ids);
                let load = st.phase == LoadPhase::Idle && (has_away || st.lazy.has_snooze_demand());
                (load, true, false)
            } else {
                (false, false, false)
            }
        };
        if touch { s.kernel.slots.touch(&SHELL_ASSIST_SPLIT); }
        if cancel_later { super::super::clear_loading_events(s); schedule_cancel_wake(s); return; }
        if should_load { let _polled = request_load(s, None, false); }
    }
    pub(crate) fn request_snooze_from_view(s: &App) {
        let split = slot_tracked(s);
        if split.is_none_or(|st| st.phase == LoadPhase::Idle && st.slot.is_idle()) {
            s.later(Box::new(|app: &mut App, tx: &mut Tx| {
                if snooze_enabled(app) || snooze::has_away(app) { let _changed = drive_snooze(app, tx); }
            }));
        } else if split.is_some_and(|st| st.phase != LoadPhase::Initialized && st.slot.value().is_some()) {
            schedule_poll_now(s);
        }
    }
    pub(crate) fn enqueue_snooze_wake(s: &mut App, uid: String, how: How, tx: &mut Tx) {
        let server = if let Some(key) = snooze::find_away_server(s, &uid) {
            let Some(stamp) = ServerStamp::capture_for(s, &key) else { return };
            stamp
        } else if let Some(queued) = slot_ref(s).and_then(|st| {
            st.lazy.pending_snooze.iter().rev().find_map(|act| match act {
                PendingSnooze::Snooze { origin, .. } | PendingSnooze::RunMenu { origin, .. } if origin.uid == uid => Some(origin.server.clone()),
                _ => None,
            })
        }) {
            queued
        } else {
            if slot_ref(s).is_none_or(|st| st.lazy.pending_restore.is_none()) { return; }
            let active = s.checkout.active_untracked().clone();
            let Some(stamp) = ServerStamp::capture_for(s, &active) else { return };
            stamp
        };
        enqueue_snooze(s, PendingSnooze::Wake { uid, server, how }, tx);
    }
    pub(crate) fn enqueue_snooze(s: &mut App, action: PendingSnooze, tx: &mut Tx) {
        let (stale_toast, touch) = {
            let st = slot_init(s);
            if st.phase != LoadPhase::Initialized && is_slot_stale(st) {
                let changed = mark_stale(st);
                st.lazy.needs_cancel_wake = false;
                (Some(!std::mem::replace(&mut st.lazy.stale_toast_shown, true)), changed)
            } else {
                let _evicted = push_bounded(&mut st.lazy.pending_snooze, action);
                st.lazy.explicit_snooze_pending = true;
                (None, true)
            }
        };
        if touch { s.kernel.slots.touch(&SHELL_ASSIST_SPLIT); }
        if let Some(show) = stale_toast {
            super::super::clear_loading_events(s);
            tx.cancel_wake(SHELL_ASSIST_WAKE_KEY);
            if show { toast_load_failure(s, SURFACE_NAME, true); }
            return;
        }
        let _polled = request_load(s, Some(tx), true);
    }
}
