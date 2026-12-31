//! Desktop's sound effects (`shell/notifications/sound.ts`, `@opencode/ui/assets/audio`): the
//! sound Settings › Notifications › Sound effects picks for each event, played when the agent
//! finishes or fails in a session with an open tab (or a listed session in list-based navigation layouts), or asks
//! a permission or a question, and as
//! a preview when picked. The clips ship as 44.1 kHz mono WAV (`assets/sounds`, converted from
//! Desktop's MP3s). Only a window with a person at it plays (`App::persists`), and alerts for the
//! session already on screen in the focused window stay quiet. In a browser the
//! clips aren't in the module: the page plays them from `sounds/` beside it (`scripts/web.ps1`).
//! Native builds decode losslessly compressed clips on demand from `opencode-platform`
//! (embedded on Windows/Linux/unbundled macOS, or from `sounds.pack` in `bundle` on packaged
//! macOS): at most one buffer on Windows, evicted on sweeps/rest; transient disk cache elsewhere.

use std::collections::HashSet;

use crate::App;

#[cfg(not(target_arch = "wasm32"))]
mod packed;

/// Plays sound `id` now, stopping any sound still playing. Unknown ids play nothing.
pub fn play(id: &str) {
    if crate::headless() {
        return;
    }
    let Some(idx) = opencode_platform::packed_sounds::NAMES.split('\0').position(|clip| clip == id) else { return };
    platform::play(id, idx);
}

/// Evicts the single retained decoded Windows playback buffer (`<= 163,884 B`).
#[cfg(target_os = "windows")]
pub(crate) fn trim_decoded(force: bool) { platform::trim(force); }

/// Heap bytes currently retained by the single active decoded Windows playback buffer.
#[cfg(all(target_os = "windows", feature = "perf-monitor"))]
pub(crate) fn estimated_decoded_bytes() -> usize { platform::estimated_bytes() }

/// Bounded claim set for sounds already played this run (`MAX_CLAIMED` in
/// `packages/app/src/shell/notifications/coordinator.ts:9`).
const MAX_CLAIMED: usize = 500;

thread_local! {
    static CLAIMED: std::cell::RefCell<std::collections::VecDeque<String>> =
        const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
}

fn claim_key(key: &str) -> bool {
    CLAIMED.with_borrow_mut(|claimed| {
        if claimed.iter().any(|k| k == key) {
            return false;
        }
        if claimed.len() >= MAX_CLAIMED {
            claimed.pop_front();
        }
        claimed.push_back(key.to_owned());
        true
    })
}

/// The sound event `e` calls for, when its event's sound is on (from `App::react`): each
/// window with the session's tab decides, and the sound plays once for the event.
/// Matches `packages/app/src/shell/notifications/notification.tsx` (`handleSessionIdle`,
/// `handleSessionError`, `handleRequest`) and `coordinator.ts` (`coordinator.sound`).
fn completion_turn_key(server: &opencode_kit::servers::ServerKey, ty: &str, sid: &str, idle_ms: i64) -> String {
    format!("{}\0turn:{ty}:{sid}:{idle_ms}", server.as_str())
}

fn form_kind_sound<'a>(sounds: &'a crate::settings::Sounds, kind: &str) -> Option<&'a str> {
    match kind {
        "question" | "mcp-elicitation" => sounds.questions.as_deref(),
        "websearch.provider" => sounds.permissions.as_deref(),
        _ => None,
    }
}

fn request_sound_key(server: &opencode_kit::servers::ServerKey, kind: &str, req_id: &str) -> String {
    format!("{}\0{kind}:{req_id}", server.as_str())
}

pub fn event(app: &App, e: &crate::events::StreamEvent, sid: &str) {
    if !app.persists() {
        return;
    }
    let ty = e.ty.as_ref();
    let Some((id, dedup_key, alert_session)) = decide(app, ty, &e.data, sid, e.done.running_child) else {
        return;
    };
    if !crate::events::StreamEvent::take(&e.sound, true) {
        return;
    }
    let turn_key = matches!(ty, "session.execution.succeeded" | "session.execution.failed")
        .then(|| {
            let idle = e.data["eventCreated"]
                .as_i64()
                .or_else(|| app.session(sid).and_then(|s| s.idle.get()))?;
            Some(completion_turn_key(crate::servers::runtime::active(app), ty, sid, idle))
        })
        .flatten();
    let fresh_exec = dedup_key.as_deref().is_none_or(claim_key);
    let fresh_turn = turn_key.as_deref().is_none_or(claim_key);
    if !fresh_exec || !fresh_turn || alert_visible_here(app, &alert_session) {
        return;
    }
    play(id);
}

/// Whether the person is already looking at `session` (its root's family) in this focused
/// window: alert sounds stay quiet then, while background sessions and unfocused windows still
/// sound. Settings covers the route, so alerts sound there as they do on a background session.
fn alert_visible_here(app: &App, session: &str) -> bool {
    if !crate::windows::app_focused(app) || app.settings_open() || app.window.is_settings() {
        return false;
    }
    let crate::Route::Session { server, id } = &*app.route else { return false };
    crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(app))
        && app.root_of(id) == app.root_of(session)
}

/// Priority ordering when settling multiple alerts after a sleep/unfocus resync
/// (`Permission`/`Question` > `Error` > `Agent`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ResyncSoundPriority {
    Agent = 1,
    Error = 2,
    Request = 3,
}

/// Candidate alert settled after a gap resync.
#[derive(Clone, Copy)]
pub enum ResyncSoundKind<'a> {
    Session { sid: &'a str, failed: bool, stamp: i64 },
    Pending(&'a opencode_kit::model::Pending),
}

fn is_pending<'a>(
    app: &'a App,
    req_id: &str,
    slice: &mut Option<&'a [opencode_kit::model::Pending]>,
    ids: &mut Option<HashSet<&'a str>>,
    lookups: &mut usize,
) -> bool {
    let pending = *slice.get_or_insert_with(|| app.pending.as_slice());
    *lookups += 1;
    if *lookups == crate::session::meta::status::PENDING_INDEX_LOOKUP
        && pending.len() > crate::session::meta::status::PENDING_INDEX_MIN
    {
        *ids = Some(pending.iter().map(opencode_kit::model::Pending::id).collect());
    }
    match ids.as_ref() {
        Some(set) => set.contains(req_id),
        None => pending.iter().any(|p| p.id() == req_id),
    }
}

/// Decides whether `kind` should sound using the same rules as [`decide`] and claims its dedup
/// key via [`claim_key`] (sharing the live completion turn key so the same finished turn never
/// triggers both a live sound and a reconciled sound).
pub fn claim_and_decide_resync<'a>(
    app: &'a App,
    kind: ResyncSoundKind<'_>,
) -> Option<(ResyncSoundPriority, &'a str)> {
    claim_and_decide_resync_with(app, kind, &mut None, &mut None, &mut 0)
}

fn claim_and_decide_resync_with<'a>(
    app: &'a App,
    kind: ResyncSoundKind<'_>,
    pending_slice: &mut Option<&'a [opencode_kit::model::Pending]>,
    pending_ids: &mut Option<HashSet<&'a str>>,
    pending_lookups: &mut usize,
) -> Option<(ResyncSoundPriority, &'a str)> {
    if !app.persists() {
        return None;
    }
    let server = crate::servers::runtime::active(app);
    if crate::servers::registry::is_hidden(app, server) {
        return None;
    }
    match kind {
        ResyncSoundKind::Session { sid, failed, stamp } => {
            let ty = if failed { "session.execution.failed" } else { "session.execution.succeeded" };
            let (clip, _, alert_session) = decide(app, ty, &serde_json::Value::Null, sid, false)?;
            if alert_visible_here(app, &alert_session) { return None; }
            let key = completion_turn_key(server, ty, sid, stamp);
            if !claim_key(&key) {
                return None;
            }
            let prio = if failed { ResyncSoundPriority::Error } else { ResyncSoundPriority::Agent };
            Some((prio, clip))
        }
        ResyncSoundKind::Pending(pending) => {
            let sounds = &app.settings.sounds;
            let (kind_tag, asker, req_id, clip) = match pending {
                opencode_kit::model::Pending::Permission { id, session, required, .. } => {
                    if !*required && app.auto_accepts(session) {
                        return None;
                    }
                    ("permission", session.as_str(), id.as_str(), sounds.permissions.as_deref()?)
                }
                opencode_kit::model::Pending::Form { id, session, kind, .. } => {
                    let kind = kind.as_deref()?;
                    (kind, session.as_str(), id.as_str(), form_kind_sound(sounds, kind)?)
                }
            };
            if req_id.is_empty()
                || crate::session_menu::preferences::silenced(app, server, asker)
                || !(app.session_alert_title(asker).is_some()
                    || app.session_alert_title(app.root_of(asker)).is_some())
                || !is_pending(app, req_id, pending_slice, pending_ids, pending_lookups)
                || alert_visible_here(app, asker)
            {
                return None;
            }
            let key = request_sound_key(server, kind_tag, req_id);
            if !claim_key(&key) {
                return None;
            }
            Some((ResyncSoundPriority::Request, clip))
        }
    }
}

/// Claims dedup keys for every settled candidate and returns the highest-priority clip
/// (`Permission`/`Question` > `Error` > `Agent`) so callers can coalesce across servers per tick.
pub fn pick_resync_alert<'a>(
    app: &'a App,
    candidates: &[ResyncSoundKind<'_>],
) -> Option<(ResyncSoundPriority, &'a str)> {
    if let [cand] = candidates {
        return claim_and_decide_resync(app, *cand);
    }
    let mut best: Option<(ResyncSoundPriority, &str)> = None;
    let (mut pending_slice, mut pending_ids, mut pending_lookups) = (None, None, 0);
    for &cand in candidates {
        if let Some((prio, clip)) = claim_and_decide_resync_with(
            app,
            cand,
            &mut pending_slice,
            &mut pending_ids,
            &mut pending_lookups,
        ) && best.is_none_or(|(cur, _)| prio > cur)
        {
            best = Some((prio, clip));
        }
    }
    best
}

/// Claims dedup keys for every settled candidate and plays at most one audio clip.
#[allow(dead_code)]
pub fn play_resync_alert(app: &App, candidates: &[ResyncSoundKind<'_>]) -> bool {
    let Some((_, clip)) = pick_resync_alert(app, candidates) else { return false };
    play(clip);
    true
}

fn decide<'a>(app: &'a App, ty: &str, data: &serde_json::Value, sid: &str, running_child: bool) -> Option<(&'a str, Option<String>, String)> {
    let sounds = &app.settings.sounds;
    // A tab (or listed session in list-based navigation layouts) on the event's server: the window is checked out
    // on it while it reacts.
    let server = crate::servers::runtime::active(app);
    if crate::servers::registry::is_hidden(app, server) {
        return None;
    }
    let eligible = |id: &str| app.session_alert_title(id).is_some();
    let silenced = |id: &str| crate::session_menu::preferences::silenced(app, server, id);
    let exec_key = || {
        data["executionEventID"]
            .as_str()
            .or_else(|| data["eventID"].as_str())
            .filter(|id| !id.is_empty())
            .map(|id| format!("{}\0{id}", server.as_str()))
    };
    match ty {
        // `handleSessionIdle` (`packages/app/src/shell/notifications/notification.tsx:275-289`):
        // skip while any direct child subagent was running at event time, while the session still
        // shows its working indicator (background jobs, resuming inbox, running family), for
        // unknown or child sessions (`if (!session || session.parentID) return`), when muted, or
        // when untracked (no open tab in tabbed layouts, or not listed in list-based navigation layouts).
        "session.execution.succeeded" => {
            let known_root = app
                .session(sid)
                .or_else(|| app.inbox_archived().iter().find(|a| a.id == sid))
                .is_some_and(|s| s.parent.is_none());
            if running_child || silenced(sid) || !known_root || !eligible(sid) || app.marks(sid).busy {
                return None;
            }
            Some((sounds.agent.as_deref()?, exec_key(), sid.to_owned()))
        }
        // `handleSessionError` (`packages/app/src/shell/notifications/notification.tsx:304-315`):
        // skip for subagents (`if (session?.parentID) return`), when muted, or when untracked.
        "session.execution.failed" => {
            let not_child = app.session(sid).is_none_or(|s| s.parent.is_none());
            if silenced(sid) || !not_child || !eligible(sid) {
                return None;
            }
            Some((sounds.errors.as_deref()?, exec_key(), sid.to_owned()))
        }
        // `handleRequest` (`packages/app/src/shell/notifications/notification.tsx:330-358, 382-396`):
        // permissions and forms (`question`, `mcp-elicitation`, `websearch.provider` only),
        // skipping muted, auto-approved permissions, resolved requests, and sessions untracked on
        // themselves and their root.
        "permission.asked" | "form.created" => {
            let (kind, asker, request_id, sound) = if ty == "permission.asked" {
                let asker = data["sessionID"].as_str().unwrap_or(sid);
                let required = data["metadata"]["required"].as_bool() == Some(true);
                if !required && app.auto_accepts(asker) {
                    return None;
                }
                ("permission", asker, data["id"].as_str().unwrap_or(""), sounds.permissions.as_deref())
            } else {
                let form = if data["form"].is_object() { &data["form"] } else { data };
                let kind = form["metadata"]["kind"].as_str()?;
                let sound = form_kind_sound(sounds, kind);
                let asker = form["sessionID"].as_str().or(data["sessionID"].as_str()).unwrap_or(sid);
                (kind, asker, form["id"].as_str().unwrap_or(""), sound)
            };
            if request_id.is_empty()
                || silenced(asker)
                || !(eligible(asker) || eligible(app.root_of(asker)))
                || !app.pending.iter().any(|p| p.id() == request_id)
            {
                return None;
            }
            Some((sound?, Some(request_sound_key(server, kind, request_id)), asker.to_owned()))
        }
        _ => None,
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod platform {
    use std::ffi::c_void;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use rune::time::Instant;

    const SND_ASYNC: u32 = 0x0001;
    const SND_NODEFAULT: u32 = 0x0002;
    const SND_MEMORY: u32 = 0x0004;
    /// Longest clip (`staplebops-07.wav`, 163,884 B) is 1.858 s at 44.1 kHz mono.
    const SOFT_TRIM_AFTER: Duration = Duration::from_secs(5);

    type ActiveSound = (Box<[u8]>, Instant);

    static ACTIVE: Mutex<Option<ActiveSound>> = Mutex::new(None);
    static ACTIVE_BYTES: AtomicUsize = AtomicUsize::new(0);

    #[link(name = "winmm")]
    unsafe extern "system" {
        fn PlaySoundW(sound: *const u16, module: *mut c_void, flags: u32) -> i32;
    }

    fn stop_sound() -> bool {
        // SAFETY: Null `sound` with `flags == 0` stops any async `PlaySoundW` playback
        // synchronously before returning; prior `SND_MEMORY` buffers are safe to drop when `!= 0`.
        unsafe { PlaySoundW(std::ptr::null(), std::ptr::null_mut(), 0) != 0 }
    }

    /// `PlaySound` from one decoded clip (`<= 163,884 B` retained; `<= 327,768 B` across swap).
    pub fn play(_: &str, idx: usize) {
        let Some(bytes) = super::packed::decode(idx) else { return };
        let len = bytes.len();
        let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        let prev = active.replace((bytes, Instant::now()));
        let ptr: *const u16 = active.as_ref().map_or(std::ptr::null(), |(buf, _)| buf.as_ptr().cast());
        // SAFETY: `ptr` borrows the non-empty heap WAV already moved into `ACTIVE`, `prev` stays
        // alive until `PlaySoundW` succeeds or `stop_sound()` returns `true` (else restored), and
        // `ACTIVE` stays locked until the call completes. Null module is valid for `SND_MEMORY`.
        let ok = unsafe { PlaySoundW(ptr, std::ptr::null_mut(), SND_ASYNC | SND_NODEFAULT | SND_MEMORY) != 0 };
        let (drop_prev, rejected) = if ok {
            ACTIVE_BYTES.store(len, Ordering::Release);
            (prev, None)
        } else if let Some(old) = prev {
            if stop_sound() {
                ACTIVE_BYTES.store(0, Ordering::Release);
                (Some(old), active.take())
            } else {
                ACTIVE_BYTES.store(old.0.len(), Ordering::Release);
                (None, active.replace(old))
            }
        } else {
            ACTIVE_BYTES.store(0, Ordering::Release);
            (None, active.take())
        };
        drop(active);
        drop(drop_prev);
        drop(rejected);
    }

    /// Evicts the retained buffer only after `PlaySoundW` stops playback (`!= 0`).
    pub fn trim(force: bool) {
        if ACTIVE_BYTES.load(Ordering::Acquire) == 0 { return; }
        let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        if !active.as_ref().is_some_and(|(_, at)| force || at.elapsed() >= SOFT_TRIM_AFTER) { return; }
        if !stop_sound() { return; }
        ACTIVE_BYTES.store(0, Ordering::Release);
        let prev = active.take();
        drop(active);
        drop(prev);
    }

    #[cfg(feature = "perf-monitor")]
    pub fn estimated_bytes() -> usize { ACTIVE_BYTES.load(Ordering::Relaxed) }
}

/// The page's own audio, from the clip served beside it.
#[cfg(target_arch = "wasm32")]
mod platform {
    use std::cell::RefCell;

    use wasm_bindgen::JsValue;
    use wasm_bindgen::closure::Closure;

    thread_local! {
        /// The clip playing, which the next one stops, as `PlaySound` replaces.
        static PLAYING: RefCell<Option<web_sys::HtmlAudioElement>> = const { RefCell::new(None) };
        /// Shared rejection sink so browser autoplay refusals do not surface as unhandled rejections.
        static NOOP_CATCH: Closure<dyn FnMut(JsValue)> = Closure::new(|_: JsValue| {});
    }

    pub fn play(id: &str, _: usize) {
        let Ok(audio) = web_sys::HtmlAudioElement::new_with_src(&format!("sounds/{id}.wav")) else { return };
        // A page may play sound only after the person has used it; until then the browser refuses,
        // and the refusal is no error of ours.
        if let Ok(playing) = audio.play() {
            NOOP_CATCH.with(|f| drop(playing.catch(f)));
        }
        if let Some(last) = PLAYING.replace(Some(audio)) {
            let _ = last.pause();
        }
    }
}

#[cfg(not(any(target_os = "windows", target_arch = "wasm32")))]
mod platform {
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    struct Request {
        dir: PathBuf,
        path: PathBuf,
        idx: usize,
    }

    /// Explicit lifecycle for the single on-demand playback worker (zero threads at rest).
    ///
    /// A spawned `Child` stays stored inside `Playing` or `Stopping` until the worker returns from
    /// `wait_unreaped` and takes ownership to call `Child::wait`. Only the worker ever reaps a
    /// child, so the OS keeps the child's PID reserved across both `SIGKILL` and `waitid`.
    enum State {
        Idle,
        /// A worker is spawning or active and will pick up `next` once its current step finishes.
        Queued(Request),
        /// The worker is caching or spawning its current clip with no active child or newer clip.
        Preparing,
        /// The worker is blocked in `wait_unreaped` for this unreaped child.
        Playing(Child),
        /// `SIGKILL` has been sent to `child` because `next` superseded it; `child` stays unreaped
        /// here until the worker wakes from `wait_unreaped` and reaps it.
        Stopping { child: Child, next: Request },
    }

    enum Event {
        Play(Request),
        SpawnFailed,
        TakeNext,
        Spawned(Child),
        Exited,
        Abort,
    }

    enum Effect {
        None,
        SpawnWorker,
        KillActive,
        Run(Request),
        Wait(u32),
        Discard(Child),
        Reap { child: Child, superseded: bool },
    }

    static STATE: Mutex<State> = Mutex::new(State::Idle);
    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    fn step(state: &mut State, event: Event) -> Effect {
        let prev = std::mem::replace(state, State::Idle);
        match (prev, event) {
            (State::Idle, Event::Play(next)) => {
                *state = State::Queued(next);
                Effect::SpawnWorker
            }
            (State::Queued(_) | State::Preparing, Event::Play(next)) => {
                *state = State::Queued(next);
                Effect::None
            }
            (State::Playing(child), Event::Play(next)) => {
                *state = State::Stopping { child, next };
                Effect::KillActive
            }
            (State::Stopping { child, .. }, Event::Play(next)) => {
                *state = State::Stopping { child, next };
                Effect::None
            }
            (State::Queued(_), Event::SpawnFailed) | (State::Preparing, Event::TakeNext) => {
                Effect::None
            }
            (State::Queued(next), Event::TakeNext) => {
                *state = State::Preparing;
                Effect::Run(next)
            }
            (State::Preparing, Event::Spawned(child)) => {
                let pid = child.id();
                *state = State::Playing(child);
                Effect::Wait(pid)
            }
            (State::Queued(next), Event::Spawned(child)) => {
                *state = State::Queued(next);
                Effect::Discard(child)
            }
            (State::Playing(child), Event::Exited) => {
                *state = State::Preparing;
                Effect::Reap { child, superseded: false }
            }
            (State::Stopping { child, next }, Event::Exited) => {
                *state = State::Queued(next);
                Effect::Reap { child, superseded: true }
            }
            (State::Playing(child) | State::Stopping { child, .. }, Event::Abort) => {
                Effect::Discard(child)
            }
            (State::Idle | State::Queued(_) | State::Preparing, Event::Abort) => Effect::None,
            (prev, Event::Spawned(child)) => {
                *state = prev;
                Effect::Discard(child)
            }
            (prev, _) => {
                *state = prev;
                Effect::None
            }
        }
    }

    /// Ensures `STATE` returns to `Idle` and any tracked child is reaped if the worker unwinds.
    struct WorkerGuard;

    impl Drop for WorkerGuard {
        fn drop(&mut self) {
            let abort = {
                let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
                step(&mut state, Event::Abort)
            };
            if let Effect::Discard(child) = abort {
                reap(child);
            }
        }
    }

    fn enqueue(req: Request) {
        let spawn = {
            let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
            match step(&mut state, Event::Play(req)) {
                Effect::SpawnWorker => true,
                Effect::KillActive => {
                    // Signal while holding `STATE` so the worker cannot take and reap `child`
                    // (releasing its PID) before `SIGKILL` is delivered; `kill` is non-blocking.
                    if let State::Stopping { child, .. } = &mut *state {
                        child.kill().ok();
                    }
                    false
                }
                _ => false,
            }
        };
        if spawn
            && std::thread::Builder::new()
                .name("opencode-sound".into())
                .spawn(worker)
                .is_err()
        {
            let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
            step(&mut state, Event::SpawnFailed);
        }
    }

    /// The clip through the system's player: `afplay` on macOS, PipeWire's `pw-play`,
    /// PulseAudio's `paplay`, or ALSA's `aplay` elsewhere, decoded into the cache folder on first
    /// use (falling back to raw `sounds/<id>.wav` in unbundled dev macOS bundles).
    pub fn play(id: &str, idx: usize) {
        let Some(dir) = crate::dirs::data().map(|d| d.join("sounds")) else { return };
        let path = dir.join(format!("{id}.wav"));
        enqueue(Request { dir, path, idx });
    }

    /// Decodes clip `idx` transiently and writes it to `path` atomically via a sibling temp file
    /// and `rename`, retaining zero persistent heap bytes once written (or when already cached).
    fn ensure_cached(dir: &Path, path: &Path, idx: usize) -> bool {
        let Some(expected_len) = super::packed::decoded_len(idx) else { return false };
        if std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == expected_len as u64) {
            return true;
        }
        if std::fs::create_dir_all(dir).is_err() {
            return false;
        }
        let Some(wav) = super::packed::decode(idx) else { return false };
        let wav_len = wav.len() as u64;
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("clip.wav");
        let tmp = dir.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
        if std::fs::write(&tmp, wav).is_err() {
            std::fs::remove_file(&tmp).ok();
            return false;
        }
        if std::fs::rename(&tmp, path).is_err() {
            std::fs::remove_file(&tmp).ok();
            return std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == wav_len);
        }
        true
    }

    fn reap(mut child: Child) {
        child.kill().ok();
        child.wait().ok();
    }

    fn is_superseded() -> bool {
        let state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        matches!(*state, State::Queued(_))
    }

    enum WaitOutcome {
        Exited,
        Failed,
    }

    /// Blocks until child `pid` has exited without reaping it (`WNOWAIT`), keeping its PID
    /// reserved by the kernel until the worker removes `Child` from `STATE` and calls
    /// `Child::wait` (matching `browser_pane::transport::os_proc::wait_unreaped`, assuming
    /// standard child-reaping semantics where `SIGCHLD` is not `SIG_IGN`).
    #[allow(unsafe_code)]
    fn wait_unreaped(pid: u32) -> WaitOutcome {
        loop {
            // SAFETY: `siginfo_t` is a C POD struct filled by `waitid`; `pid` belongs to our live,
            // unreaped `Child` stored in `STATE` (only this worker ever calls `Child::wait`), and
            // `P_PID` with `WEXITED | WNOWAIT` only observes exit without reaping it.
            let rc = unsafe {
                let mut info: libc::siginfo_t = std::mem::zeroed();
                libc::waitid(
                    libc::P_PID,
                    libc::id_t::from(pid),
                    &raw mut info,
                    libc::WEXITED | libc::WNOWAIT,
                )
            };
            if rc == 0 {
                return WaitOutcome::Exited;
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if err.raw_os_error() == Some(libc::ECHILD) {
                return WaitOutcome::Exited;
            }
            return WaitOutcome::Failed;
        }
    }

    enum PollOutcome {
        Status(ExitStatus),
        Gone(io::Error),
        KillAndWait(io::Error),
    }

    /// Fallback when `waitid` fails with an unexpected error (for example `EPERM`, `EINVAL`, or
    /// `ENOSYS` in a restricted sandbox): keeps `Child` inside `STATE` so a superseding `play` can
    /// still signal it, sleeping outside the lock between `try_wait` polls until it exits or errors.
    fn poll_until_exited() -> Option<(io::Result<ExitStatus>, bool)> {
        loop {
            let (outcome, exited) = {
                let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
                let child = match &mut *state {
                    State::Playing(child) | State::Stopping { child, .. } => child,
                    State::Idle | State::Queued(_) | State::Preparing => return None,
                };
                let outcome = match child.try_wait() {
                    Ok(Some(status)) => PollOutcome::Status(status),
                    Ok(None) => {
                        drop(state);
                        std::thread::sleep(Duration::from_millis(25));
                        continue;
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) if err.raw_os_error() == Some(libc::ECHILD) => PollOutcome::Gone(err),
                    Err(err) => PollOutcome::KillAndWait(err),
                };
                (outcome, step(&mut state, Event::Exited))
            };
            let Effect::Reap { child, superseded } = exited else {
                return None;
            };
            return match outcome {
                PollOutcome::Status(status) => Some((Ok(status), superseded)),
                PollOutcome::Gone(err) => Some((Err(err), superseded)),
                PollOutcome::KillAndWait(err) => {
                    reap(child);
                    Some((Err(err), superseded))
                }
            };
        }
    }

    fn worker() {
        let guard = WorkerGuard;
        loop {
            let next = {
                let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
                step(&mut state, Event::TakeNext)
            };
            let Effect::Run(req) = next else {
                // `TakeNext` already transitioned `STATE` to `Idle`; skip the unwind drop lock.
                std::mem::forget(guard);
                return;
            };
            if !ensure_cached(&req.dir, &req.path, req.idx) {
                #[cfg(bundle_assets)]
                if let Some(raw) = super::packed::raw_bundle_path(req.idx) {
                    run(&raw);
                }
                continue;
            }
            run(&req.path);
        }
    }

    fn run(path: &Path) {
        let players: &[&str] = if cfg!(target_os = "macos") {
            &["afplay"]
        } else {
            &["pw-play", "paplay", "aplay"]
        };
        for player in players {
            if is_superseded() {
                break;
            }
            let Ok(child) = Command::new(player)
                .arg(path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            else {
                continue;
            };
            let spawned = {
                let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
                step(&mut state, Event::Spawned(child))
            };
            let pid = match spawned {
                Effect::Wait(pid) => pid,
                Effect::Discard(child) => {
                    reap(child);
                    break;
                }
                _ => break,
            };
            let (status, superseded) = match wait_unreaped(pid) {
                WaitOutcome::Exited => {
                    let exited = {
                        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
                        step(&mut state, Event::Exited)
                    };
                    let Effect::Reap { mut child, superseded } = exited else {
                        break;
                    };
                    (child.wait(), superseded)
                }
                WaitOutcome::Failed => {
                    let Some(result) = poll_until_exited() else {
                        break;
                    };
                    result
                }
            };
            // Only fall back to the next player after a confirmed non-zero/signaled exit (not
            // `Err`, such as `ECHILD` when `SIGCHLD` is `SIG_IGN` and auto-reaped the player).
            let failed = matches!(status, Ok(s) if !s.success());
            if superseded || !failed {
                break;
            }
        }
    }
}
