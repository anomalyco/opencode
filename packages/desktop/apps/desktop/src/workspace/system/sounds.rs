//! Desktop's sound effects (`shell/notifications/sound.ts`, `@opencode/ui/assets/audio`): the
//! sound Settings › Notifications › Sound effects picks for each event, played when the agent
//! finishes or fails in a session with an open tab (or a listed session in list-based navigation layouts), or asks
//! a permission or a question, and as
//! a preview when picked. The clips ship as 44.1 kHz mono WAV (`assets/sounds`, converted from
//! Desktop's MP3s). Only a window with a person at it plays (`App::persists`). In a browser the
//! clips aren't in the module: the page plays them from `sounds/` beside it (`scripts/web.ps1`).
//! A packaged macOS app plays them from its bundle (`bundle`).


use crate::App;

#[cfg(all(not(target_arch = "wasm32"), not(bundle_assets)))]
macro_rules! clips {
    ($($id:literal),+ $(,)?) => {
        &[$(($id, include_bytes!(concat!("../../../assets/sounds/", $id, ".wav")))),+]
    };
}

#[cfg(any(target_arch = "wasm32", bundle_assets))]
macro_rules! clips {
    ($($id:literal),+ $(,)?) => {
        &[$(($id, &[])),+]
    };
}

static CLIPS: &[(&str, &[u8])] = clips![
    "alert-01", "alert-02", "alert-03", "alert-04", "alert-05", "alert-06", "alert-07", "alert-08", "alert-09", "alert-10",
    "bip-bop-01", "bip-bop-02", "bip-bop-03", "bip-bop-04", "bip-bop-05", "bip-bop-06", "bip-bop-07", "bip-bop-08", "bip-bop-09", "bip-bop-10",
    "staplebops-01", "staplebops-02", "staplebops-03", "staplebops-04", "staplebops-05", "staplebops-06", "staplebops-07",
    "nope-01", "nope-02", "nope-03", "nope-04", "nope-05", "nope-06", "nope-07", "nope-08", "nope-09", "nope-10", "nope-11", "nope-12",
    "yup-01", "yup-02", "yup-03", "yup-04", "yup-05", "yup-06",
];

/// Plays sound `id` now, stopping any sound still playing. Unknown ids play nothing.
pub fn play(id: &str) {
    if crate::headless() {
        return;
    }
    if let Some((_, wav)) = CLIPS.iter().find(|(c, _)| *c == id) {
        platform::play(id, wav);
    }
}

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
    let Some((id, dedup_key)) = decide(app, ty, &e.data, sid, e.done.running_child) else {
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
    if !fresh_exec || !fresh_turn {
        return;
    }
    play(id);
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

/// Decides whether `kind` should sound using the same rules as [`decide`] and claims its dedup
/// key via [`claim_key`] (sharing the live completion turn key so the same finished turn never
/// triggers both a live sound and a reconciled sound).
pub fn claim_and_decide_resync<'a>(
    app: &'a App,
    kind: ResyncSoundKind<'_>,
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
            let (clip, _) = decide(app, ty, &serde_json::Value::Null, sid, false)?;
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
                || !app.pending.iter().any(|p| p.id() == req_id)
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
    let mut best: Option<(ResyncSoundPriority, &str)> = None;
    for &cand in candidates {
        if let Some((prio, clip)) = claim_and_decide_resync(app, cand)
            && best.is_none_or(|(cur, _)| prio > cur)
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

fn decide<'a>(app: &'a App, ty: &str, data: &serde_json::Value, sid: &str, running_child: bool) -> Option<(&'a str, Option<String>)> {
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
        // skip while any direct child subagent was running at event time, for unknown or child
        // sessions (`if (!session || session.parentID) return`), when muted, or when untracked
        // (no open tab in tabbed layouts, or not listed in list-based navigation layouts).
        "session.execution.succeeded" => {
            let known_root = app
                .session(sid)
                .or_else(|| app.inbox_archived().iter().find(|a| a.id == sid))
                .is_some_and(|s| s.parent.is_none());
            if running_child || silenced(sid) || !known_root || !eligible(sid) {
                return None;
            }
            Some((sounds.agent.as_deref()?, exec_key()))
        }
        // `handleSessionError` (`packages/app/src/shell/notifications/notification.tsx:304-315`):
        // skip for subagents (`if (session?.parentID) return`), when muted, or when untracked.
        "session.execution.failed" => {
            let not_child = app.session(sid).is_none_or(|s| s.parent.is_none());
            if silenced(sid) || !not_child || !eligible(sid) {
                return None;
            }
            Some((sounds.errors.as_deref()?, exec_key()))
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
            Some((sound?, Some(request_sound_key(server, kind, request_id))))
        }
        _ => None,
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod platform {
    use std::ffi::c_void;

    const SND_ASYNC: u32 = 0x0001;
    const SND_NODEFAULT: u32 = 0x0002;
    const SND_MEMORY: u32 = 0x0004;

    #[link(name = "winmm")]
    unsafe extern "system" {
        fn PlaySoundW(sound: *const u16, module: *mut c_void, flags: u32) -> i32;
    }

    /// `PlaySound` straight from the clip in memory: asynchronous, replacing what plays.
    pub fn play(_: &str, wav: &'static [u8]) {
        // SAFETY: `wav` is a whole WAV file that lives for the program, as SND_MEMORY with
        // SND_ASYNC needs; a null module is allowed with SND_MEMORY.
        unsafe {
            PlaySoundW(wav.as_ptr().cast(), std::ptr::null_mut(), SND_ASYNC | SND_NODEFAULT | SND_MEMORY);
        }
    }
}

/// The page's own audio, from the clip served beside it.
#[cfg(target_arch = "wasm32")]
mod platform {
    use std::cell::RefCell;

    thread_local! {
        /// The clip playing, which the next one stops, as `PlaySound` replaces.
        static PLAYING: RefCell<Option<web_sys::HtmlAudioElement>> = const { RefCell::new(None) };
    }

    pub fn play(id: &str, _: &'static [u8]) {
        let Ok(audio) = web_sys::HtmlAudioElement::new_with_src(&format!("sounds/{id}.wav")) else { return };
        // A page may play sound only after the person has used it; until then the browser refuses,
        // and the refusal is no error of ours.
        if let Ok(playing) = audio.play() {
            wasm_bindgen_futures::spawn_local(async move { let _ = wasm_bindgen_futures::JsFuture::from(playing).await; });
        }
        if let Some(last) = PLAYING.replace(Some(audio)) {
            let _ = last.pause();
        }
    }
}

#[cfg(not(any(target_os = "windows", target_arch = "wasm32")))]
mod platform {
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Condvar, Mutex};
    use std::time::Duration;

    /// Serializes kill-previous + spawn-next so two workers never overlap audio playback.
    /// Lock ordering: always acquire `SPAWN_LOCK` before `ACTIVE`.
    static SPAWN_LOCK: Mutex<()> = Mutex::new(());
    static ACTIVE: Mutex<Option<(u64, Child)>> = Mutex::new(None);
    static WAKE: Condvar = Condvar::new();
    static GENERATION: AtomicU64 = AtomicU64::new(0);
    #[cfg(not(bundle_assets))]
    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    /// The clip through the system's player: `afplay` on macOS, PipeWire's `pw-play`,
    /// PulseAudio's `paplay`, or ALSA's `aplay` elsewhere. It plays from the app's cache folder,
    /// written there atomically on first use; a packaged macOS app plays the file in its bundle.
    #[cfg(not(bundle_assets))]
    pub fn play(id: &str, wav: &'static [u8]) {
        let Some(dir) = crate::dirs::data().map(|d| d.join("sounds")) else { return };
        let path = dir.join(format!("{id}.wav"));
        let ticket = GENERATION.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        WAKE.notify_all();
        std::thread::Builder::new()
            .name("opencode-sound".into())
            .spawn(move || {
                if GENERATION.load(Ordering::Acquire) != ticket || !ensure_cached(&dir, &path, wav) {
                    return;
                }
                run(&path, ticket);
            })
            .ok();
    }

    #[cfg(bundle_assets)]
    pub fn play(id: &str, _: &'static [u8]) {
        let Some(path) = crate::bundle::path(&format!("sounds/{id}.wav")) else { return };
        let ticket = GENERATION.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        WAKE.notify_all();
        std::thread::Builder::new()
            .name("opencode-sound".into())
            .spawn(move || {
                if GENERATION.load(Ordering::Acquire) != ticket {
                    return;
                }
                run(&path, ticket);
            })
            .ok();
    }

    /// Writes `wav` to `path` atomically via a unique sibling temp file and `rename`, so
    /// concurrent previews or interrupted writes never leave a truncated WAV in the cache.
    #[cfg(not(bundle_assets))]
    fn ensure_cached(dir: &Path, path: &Path, wav: &[u8]) -> bool {
        if std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == wav.len() as u64) {
            return true;
        }
        if std::fs::create_dir_all(dir).is_err() {
            return false;
        }
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("clip.wav");
        let tmp = dir.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
        if std::fs::write(&tmp, wav).is_err() {
            std::fs::remove_file(&tmp).ok();
            return false;
        }
        if std::fs::rename(&tmp, path).is_err() {
            std::fs::remove_file(&tmp).ok();
            return std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == wav.len() as u64);
        }
        true
    }

    fn reap(mut child: Child) {
        child.kill().ok();
        child.wait().ok();
    }

    /// Kills and reaps the child owned by `ticket` under `SPAWN_LOCK` so no newer worker can
    /// spawn before the prior child stops.
    fn reap_owned(ticket: u64) {
        let _spawn = SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mine = {
            let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
            active.take_if(|(t, _)| *t == ticket)
        };
        if let Some((_, child)) = mine {
            reap(child);
        }
    }

    /// Reaps the child owned by `ticket` when it exits (returning whether it exited with status 0),
    /// or kills and reaps it immediately if a newer `play` superseded `ticket`.
    fn wait_and_reap(ticket: u64) -> bool {
        let mut guard = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if GENERATION.load(Ordering::Acquire) != ticket {
                drop(guard);
                reap_owned(ticket);
                return false;
            }
            let Some((t, child)) = guard.as_mut() else {
                return false;
            };
            if *t != ticket {
                return false;
            }
            match child.try_wait() {
                Ok(Some(status)) => {
                    guard.take();
                    return status.success();
                }
                Ok(None) => {
                    let (next, _) = WAKE
                        .wait_timeout(guard, Duration::from_millis(25))
                        .unwrap_or_else(|e| e.into_inner());
                    guard = next;
                }
                Err(_) => {
                    drop(guard);
                    reap_owned(ticket);
                    return false;
                }
            }
        }
    }

    fn run(path: &Path, ticket: u64) {
        let players: &[&str] = if cfg!(target_os = "macos") {
            &["afplay"]
        } else {
            &["pw-play", "paplay", "aplay"]
        };
        for player in players {
            {
                let _spawn = SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                if GENERATION.load(Ordering::Acquire) != ticket {
                    return;
                }
                let prev = ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).take();
                if let Some((_, child)) = prev {
                    reap(child);
                }
                if GENERATION.load(Ordering::Acquire) != ticket {
                    return;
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
                let displaced = {
                    let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
                    if GENERATION.load(Ordering::Acquire) != ticket {
                        Some(child)
                    } else {
                        active.replace((ticket, child)).map(|(_, old)| old)
                    }
                };
                if let Some(old) = displaced {
                    reap(old);
                    if GENERATION.load(Ordering::Acquire) != ticket {
                        return;
                    }
                }
            }
            if wait_and_reap(ticket) || GENERATION.load(Ordering::Acquire) != ticket {
                return;
            }
        }
    }
}
