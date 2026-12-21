//! Attach local paths and run remote file transfers for the composer.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use opencode_kit::async_task::spawn_async;
use opencode_kit::client::{PathAttachment, Server, UploadError};
use rune::time::Instant;
use rune::{Tx, WakeKey, Waker};
use rune::machine::{Attempt, Effects};
use session_view::composer::attachments::audio;

use super::{
    AttachmentsHost, Copied, FailKind, Failed, MAX_BYTES, UploadRun, from_path, head, mime_for,
    name_of, native_mime_for, uploads,
};

/// How often a moving body's progress reaches the window.
const PROGRESS_EVERY: std::time::Duration = std::time::Duration::from_millis(50);
/// Unique even ASCII `WakeKey` (`b"attc_xfr"`, LSB `0`) for active upload stall-timeout wakes.
const ATTACH_TRANSFER_WAKE_KEY: WakeKey = WakeKey::new(0x6174_7463_5f78_6672);
/// Cap on tracked runtimes and per-runtime runners so closed windows never grow unboundedly.
const MAX_ARMED: usize = 64;
const MAX_WAKE_SECS: f64 = 31_536_000.0;

type WakerWeak = Weak<dyn Fn() + Send + Sync>;

struct WindowWake { waker: WakerWeak, last_clock: f64, armed: Option<f64>, overflow: Option<(f64, f64)>, inst: (Instant, Instant), runners: Vec<(usize, f64)> }
struct ArmedWakes { windows: Vec<WindowWake>, overflow: Option<(Instant, Instant)>, anon_until: Option<Instant> }
enum WakeAction { Keep, Arm(f64), Cancel }

thread_local! {
    static HAS_ARMED: Cell<bool> = const { Cell::new(false) };
    static ARMED_WAKES: RefCell<ArmedWakes> = const { RefCell::new(ArmedWakes { windows: Vec::new(), overflow: None, anon_until: None }) };
}

fn weak_addr(w: &WakerWeak) -> usize { w.as_ptr().cast::<()>().addr() }
fn sync_has_armed(s: &ArmedWakes) { HAS_ARMED.set(!s.windows.is_empty() || s.overflow.is_some() || s.anon_until.is_some()); }
fn deadline_inst(now: Instant, delta: f64) -> Instant {
    let secs = if delta.is_finite() { delta.clamp(0.0, MAX_WAKE_SECS) } else { 0.0 };
    now.checked_add(Duration::try_from_secs_f64(secs).unwrap_or(Duration::ZERO)).unwrap_or(now)
}
fn expire<T: PartialOrd + Copy>(r: &mut Option<(T, T)>, now: T) {
    if let Some((lo, hi)) = *r { *r = if now >= hi { None } else if now >= lo { Some((hi, hi)) } else { Some((lo, hi)) }; }
}
fn fold_f64(r: &mut Option<(f64, f64)>, d: f64, now: f64) {
    if d.is_finite() && d > now { *r = Some(r.map_or((d, d), |(lo, hi)| (lo.min(d), hi.max(d)))); }
}
fn insert_runner(win: &mut WindowWake, runner: usize, at: f64, clock: f64) {
    if win.runners.len() < MAX_ARMED { win.runners.push((runner, at)); return; }
    let Some((i, due)) = win.runners.iter().enumerate().map(|(i, (_, d))| (i, *d)).max_by(|a, b| a.1.total_cmp(&b.1)) else { return };
    if at >= due { fold_f64(&mut win.overflow, at, clock); } else { fold_f64(&mut win.overflow, due, clock); win.runners[i] = (runner, at); }
}
fn update_wake(s: &mut ArmedWakes, waker: &Waker, runner: usize, due: Option<f64>, clock: f64, now: Instant) -> WakeAction {
    let addr = Arc::as_ptr(waker).cast::<()>().addr();
    expire(&mut s.overflow, now);
    if s.anon_until.is_some_and(|m| now >= m) { s.anon_until = None; }
    s.windows.retain(|w| w.waker.strong_count() > 0 && (weak_addr(&w.waker) == addr || w.inst.1 > now));
    if let Some(wi) = s.windows.iter().position(|w| weak_addr(&w.waker) == addr) {
        let win = &mut s.windows[wi];
        let reset = clock < win.last_clock;
        win.last_clock = clock;
        if reset { win.runners.clear(); win.overflow = None; } else { expire(&mut win.overflow, clock); }
        let mut updated = false;
        win.runners.retain_mut(|(id, d)| {
            if *id != runner { return *d > clock; }
            updated = true;
            if let Some(at) = due { *d = at; true } else { false }
        });
        if !updated && let Some(at) = due { insert_runner(win, runner, at, clock); }
        if let Some(at) = win.runners.iter().map(|(_, d)| *d).chain(win.overflow.map(|(lo, _)| lo)).reduce(f64::min) {
            let latest = win.runners.iter().map(|(_, d)| *d).chain(win.overflow.map(|(_, hi)| hi)).reduce(f64::max).unwrap_or(at);
            win.inst = (deadline_inst(now, at - clock), deadline_inst(now, latest - clock));
            if !reset && win.armed.is_some_and(|prev| prev > clock && prev.to_bits() == at.to_bits()) { return WakeAction::Keep; }
            win.armed = Some(at);
            return WakeAction::Arm(at);
        }
        let cancel = win.armed.take().is_some();
        s.windows.swap_remove(wi);
        sync_has_armed(s);
        return if cancel { WakeAction::Cancel } else { WakeAction::Keep };
    }
    let Some(at) = due else { sync_has_armed(s); return WakeAction::Keep; };
    let ov = s.overflow.and_then(|(lo, hi)| {
        let (a, b) = (clock + lo.saturating_duration_since(now).as_secs_f64(), clock + hi.saturating_duration_since(now).as_secs_f64());
        (a.is_finite() && b.is_finite()).then_some((a, b))
    });
    let (target, latest) = ov.map_or((at, at), |(lo, hi)| (lo.min(at), hi.max(at)));
    let ev_i = (s.windows.len() >= MAX_ARMED).then(|| s.windows.iter().enumerate().min_by_key(|(_, w)| w.inst.1).map(|(i, _)| i)).flatten();
    if let Some(i) = ev_i {
        let (lo, hi) = s.windows.swap_remove(i).inst;
        if hi > now { let lo = if lo > now { lo } else { hi }; s.overflow = Some(s.overflow.map_or((lo, hi), |(a, b)| (a.min(lo), b.max(hi)))); }
    }
    let inst = (deadline_inst(now, target - clock), deadline_inst(now, latest - clock));
    let mut win = WindowWake { waker: Arc::downgrade(waker), last_clock: clock, armed: Some(target), overflow: ov, inst, runners: Vec::with_capacity(1) };
    insert_runner(&mut win, runner, at, clock);
    s.windows.push(win);
    sync_has_armed(s);
    WakeAction::Arm(target)
}
fn sync_wake(waker: Option<&Waker>, runner: usize, due: Option<f64>, tx: &mut Tx) {
    let clock = tx.clock();
    let due = if clock.is_finite() { due.filter(|d| d.is_finite()) } else { None };
    if due.is_none() && !HAS_ARMED.get() { return; }
    let now_inst = Instant::now();
    let action = match waker {
        Some(w) => ARMED_WAKES.with_borrow_mut(|s| update_wake(s, w, runner, due, clock, now_inst)),
        None => ARMED_WAKES.with_borrow_mut(|s| {
            expire(&mut s.overflow, now_inst);
            if s.anon_until.is_some_and(|m| now_inst >= m) { s.anon_until = None; }
            s.windows.retain(|w| w.waker.strong_count() > 0 && w.inst.1 > now_inst);
            let act = if let Some(at) = due {
                if at > clock { let u = deadline_inst(now_inst, at - clock); s.anon_until = Some(s.anon_until.map_or(u, |m| m.max(u))); }
                WakeAction::Arm(at)
            } else if s.anon_until.is_some() { WakeAction::Cancel } else { WakeAction::Keep };
            sync_has_armed(s);
            act
        }),
    };
    match action { WakeAction::Keep => {} WakeAction::Arm(at) => tx.wake_at_key(ATTACH_TRANSFER_WAKE_KEY, at), WakeAction::Cancel => tx.cancel_wake(ATTACH_TRANSFER_WAKE_KEY) }
}

fn push_path_attachment(host: &mut dyn AttachmentsHost, attachment: PathAttachment) {
    if !host.attach_mut().add_path(attachment) {
        host.toast_say(opencode_i18n::t!("prompt.toast.attachmentDuplicate.title").into(), String::new());
    }
}

/// Attaches a file or directory from disk: directories attach by path on local servers
/// (`application/x-directory`, `opencode#68426`) and are rejected on remote servers that require
/// file uploads; files go inline when the model reads them natively and they fit, else by path,
/// uploading a copy first when the server is on another machine.
pub fn attach_path(host: &mut dyn AttachmentsHost, path: &Path) {
    host.on_draft_edited();
    let name = name_of(path);
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) => {
            host.toast_fail(
                opencode_i18n::t!("rune.attach.failed").into(),
                format!("{name}: {}", opencode_ui::toast::plain(&e.to_string())),
            );
            return;
        }
    };
    if meta.is_dir() {
        // Collapse trailing/duplicate separators so `/dir` and `/dir/` deduplicate cleanly
        // without resolving symlinks or stripping root prefixes (`/` or `C:\`).
        let normalized: PathBuf = path.components().collect();
        let path_str = normalized.to_string_lossy().into_owned();
        let dir_name = normalized
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path_str.clone());
        if host.live_server().is_some_and(|s| !s.is_local()) {
            host.toast_say(
                opencode_i18n::t!("rune.attach.failed").into(),
                opencode_i18n::t!("rune.attach.folder", name = dir_name),
            );
            return;
        }
        push_path_attachment(
            host,
            PathAttachment {
                name: dir_name,
                mime: opencode_kit::prompt::DIRECTORY_MIME.to_owned(),
                path: path_str,
                mentions: Vec::new(),
            },
        );
        return;
    }
    if !meta.is_file() {
        host.toast_fail(
            opencode_i18n::t!("rune.attach.failed").into(),
            format!("{name}: {}", opencode_i18n::t!("common.requestFailed")),
        );
        return;
    }
    let size = meta.len() as usize;
    if native_mime_for(path, host.attachment_input()).is_some() && size <= MAX_BYTES {
        match from_path(path) {
            // A mislabeled recording is still a file, not audio input for the model.
            Ok(a) if a.mime.starts_with("audio/") && !audio::has_magic(&a.mime, &a.bytes) => {}
            Ok(a) => {
                if !host.attach_mut().add(a) {
                    host.toast_say(opencode_i18n::t!("prompt.toast.attachmentDuplicate.title").into(), String::new());
                }
                return;
            }
            Err(e) => {
                host.toast_fail(opencode_i18n::t!("rune.attach.failed").into(), opencode_ui::toast::plain(&e));
                return;
            }
        }
    }
    let mime = match head(path) {
        Ok(h) => mime_for(path, &h).to_owned(),
        Err(e) => {
            host.toast_fail(opencode_i18n::t!("rune.attach.failed").into(), opencode_ui::toast::plain(&e));
            return;
        }
    };
    let Some(server) = host.live_server().filter(|s| !s.is_local()) else {
        push_path_attachment(
            host,
            PathAttachment {
                name,
                mime,
                path: path.to_string_lossy().into_owned(),
                mentions: Vec::new(),
            },
        );
        return;
    };
    upload(host, server, name, mime, size as u64, UploadSource::File(path.to_owned()));
}

/// A pasteboard payload has no source path even with a local server. Stage it exactly like
/// a remote file (`packages/app/src/composer/attachments/attachments.ts` `add` / `stage`).
pub fn upload_clipboard(host: &mut dyn AttachmentsHost, name: String, mime: &str, bytes: Vec<u8>) {
    let Some(server) = host.live_server() else {
        host.toast_fail(opencode_i18n::t!("rune.attach.failed").into(), opencode_i18n::t!("common.requestFailed").into());
        return;
    };
    host.on_draft_edited();
    upload(host, server, name, mime.to_owned(), bytes.len() as u64, UploadSource::Clipboard(bytes));
}

/// A picker change can leave native audio in a draft whose new model cannot read it.
/// Keep the original through cancellation/failure. Submission checks again for restored drafts.
pub fn stage_incompatible_audio(host: &mut dyn AttachmentsHost) -> bool {
    let a = host.attach_ref();
    let mut clips = a.files.iter().filter(|f| f.mime.starts_with("audio/") && f.media.is_none() && !f.bytes.is_empty()).peekable();
    if clips.peek().is_none() || host.attachment_input().audio {
        return false;
    }
    let Some(server) = host.live_server() else { return false };
    let pending: Vec<_> = clips.filter(|f| {
        !a.runner.runs.values().any(|run| matches!(&*run.source, UploadSource::Inline(bytes) if Arc::ptr_eq(bytes, &f.bytes)))
    }).cloned().collect();
    for clip in pending {
        // A restored attachment may have a display name supplied by the server, not a basename.
        let name = match clip.name.rsplit(['/', '\\']).next() {
            Some("" | "." | "..") | None => "recording",
            Some(name) => name,
        };
        upload(host, server.clone(), name.to_owned(), clip.mime, clip.bytes.len() as u64, UploadSource::Inline(clip.bytes));
    }
    true
}

pub(super) enum UploadSource {
    File(PathBuf),
    Clipboard(Vec<u8>),
    Inline(Arc<[u8]>),
    Handle {
        handle: rune::FileHandle,
        /// `Some` when MIME was already resolved from extension or `handle.mime()`;
        /// `None` when the upload worker should sniff the first 4 KB via `mime_for`.
        known_mime: Option<String>,
    },
}

pub(super) struct PreparedUpload {
    pub(super) attempt: Attempt,
    pub(super) name: String,
    pub(super) mime: String,
    pub(super) size: u64,
    pub(super) source: Arc<UploadSource>,
    pub(super) stop: Arc<AtomicBool>,
    pub(super) tag: String,
}

pub(super) fn prepare_upload(
    host: &mut dyn AttachmentsHost,
    name: String,
    mime: String,
    size: u64,
    source: UploadSource,
) -> Option<PreparedUpload> {
    // Each upload is its own (`attachments.ts:132`, a fresh id), so the same file twice
    // copies twice and lands once (`add_path` keeps one per path).
    let id = opencode_kit::client::message_id();
    let attempt = {
        let a = host.attach_mut();
        uploads::step(
            &mut a.runner.seq,
            a.uploads,
            uploads::Event::Started { id: &id, name: &name, mime: &mime, size },
        )
        .into_iter()
        .find_map(|e| match e {
            uploads::Effect::Run(attempt) => Some(attempt),
            _ => None,
        })
    }?;
    // The upload toast comes up with the first upload (`UploadToast`).
    host.on_uploads_shown();
    let server_key = host.active_server();
    let draft = host.draft_key();
    let stop = Arc::new(AtomicBool::new(false));
    let tag = format!("upload:{id}");
    let source = Arc::new(source);
    host.attach_mut().runner.runs.insert(
        attempt,
        UploadRun {
            source: source.clone(),
            stop: stop.clone(),
            tag: tag.clone(),
            server: server_key,
            draft,
        },
    );
    Some(PreparedUpload { attempt, name, mime, size, source, stop, tag })
}

pub(super) fn fail_prepared_upload(host: &mut dyn AttachmentsHost, attempt: Attempt, error: String) {
    let done = Err(Some(Failed { error, kind: FailKind::Other }));
    let effects = {
        let a = host.attach_mut();
        uploads::step(&mut a.runner.seq, a.uploads, uploads::Event::Failed { attempt })
    };
    let mut tx = Tx::default();
    upload_effects(host, effects, Some(done), &mut tx);
}

#[allow(clippy::too_many_arguments)]
async fn send_body(
    server: &Server,
    tag: &str,
    directory: &str,
    name: &str,
    attempt: Attempt,
    stop: &AtomicBool,
    out: std::sync::mpsc::Sender<Copied>,
    wake: Option<rune::Waker>,
    body: &mut (dyn std::io::Read + Send),
    total: u64,
) -> Result<String, UploadError> {
    // The body's progress reaches the window about as often as an XHR's does (every 50 ms
    // while it moves), and once all of it has gone.
    let mut last: Option<rune::time::Instant> = None;
    let mut sent = move |n: u64| {
        if last.is_none_or(|t| t.elapsed() >= PROGRESS_EVERY) || n >= total {
            last = Some(rune::time::Instant::now());
            out.send(Copied::Progress(attempt, n, total)).ok();
            if let Some(w) = &wake {
                w();
            }
        }
        !stop.load(Ordering::Relaxed)
    };
    server.upload_tagged(tag, directory, name, body, total, &mut sent).await
}

pub(super) async fn execute_upload(
    server: &Server,
    directory: &str,
    prepared: PreparedUpload,
    out: std::sync::mpsc::Sender<Copied>,
    wake: Option<rune::Waker>,
) {
    let PreparedUpload { attempt, name, mime, size, source, stop, tag } = prepared;
    let woke = || {
        if let Some(w) = &wake {
            w();
        }
    };
    let mut final_mime = mime;
    let copied = match &*source {
        UploadSource::File(path) => match std::fs::File::open(path) {
            Ok(mut file) => send_body(server, &tag, directory, &name, attempt, &stop, out.clone(), wake.clone(), &mut file, size).await,
            Err(e) => Err(UploadError::failed(format!("{name}: {e}"))),
        },
        UploadSource::Clipboard(bytes) => {
            send_body(server, &tag, directory, &name, attempt, &stop, out.clone(), wake.clone(), &mut bytes.as_slice(), size).await
        }
        UploadSource::Inline(bytes) => {
            send_body(server, &tag, directory, &name, attempt, &stop, out.clone(), wake.clone(), &mut bytes.as_ref(), size).await
        }
        UploadSource::Handle { handle, known_mime } => {
            if stop.load(Ordering::Relaxed) {
                Err(UploadError::Aborted)
            } else if let Some(known_size) = handle.size() {
                let head_mime = match known_mime {
                    Some(_) => Ok(None),
                    None => handle
                        .read_range(0, 4096)
                        .await
                        .map(|head_bytes| Some(mime_for(Path::new(&name), &head_bytes).to_owned()))
                        .map_err(|e| UploadError::failed(format!("{name}: {e}"))),
                };
                match head_mime {
                    Ok(resolved) => {
                        if let Some(m) = resolved {
                            final_mime = m;
                        }
                        if stop.load(Ordering::Relaxed) {
                            Err(UploadError::Aborted)
                        } else {
                            #[cfg(not(target_arch = "wasm32"))]
                            match handle.reader() {
                                Ok(mut reader) => {
                                    send_body(server, &tag, directory, &name, attempt, &stop, out.clone(), wake.clone(), &mut reader, known_size).await
                                }
                                Err(e) => Err(UploadError::failed(format!("{name}: {e}"))),
                            }
                            #[cfg(target_arch = "wasm32")]
                            {
                                let _ = known_size;
                                match handle.read().await {
                                    Ok(_) if stop.load(Ordering::Relaxed) => Err(UploadError::Aborted),
                                    Ok(bytes) => {
                                        let actual_size = bytes.len() as u64;
                                        let mut cursor = std::io::Cursor::new(bytes);
                                        send_body(server, &tag, directory, &name, attempt, &stop, out.clone(), wake.clone(), &mut cursor, actual_size).await
                                    }
                                    Err(e) => Err(UploadError::failed(format!("{name}: {e}"))),
                                }
                            }
                        }
                    }
                    Err(err) => Err(err),
                }
            } else {
                match handle
                    .read()
                    .await
                    .map_err(|e| UploadError::failed(format!("{name}: {e}")))
                {
                    Ok(bytes) => {
                        if known_mime.is_none() {
                            let head_len = bytes.len().min(4096);
                            final_mime = mime_for(Path::new(&name), &bytes[..head_len]).to_owned();
                        }
                        if stop.load(Ordering::Relaxed) {
                            Err(UploadError::Aborted)
                        } else {
                            let actual_size = bytes.len() as u64;
                            if actual_size > 0 {
                                out.send(Copied::Progress(attempt, 0, actual_size)).ok();
                                woke();
                            }
                            send_body(server, &tag, directory, &name, attempt, &stop, out.clone(), wake.clone(), &mut bytes.as_slice(), actual_size).await
                        }
                    }
                    Err(err) => Err(err),
                }
            }
        }
    };
    let done = match copied {
        Ok(at) => Ok(PathAttachment { name, mime: final_mime, path: at, mentions: Vec::new() }),
        Err(UploadError::Aborted) => Err(None),
        Err(UploadError::Unauthorized(status)) => Err(Some(Failed {
            error: format!("Upload failed with status {status}"),
            kind: FailKind::Unauthorized(status),
        })),
        Err(UploadError::Redirected(status)) => Err(Some(Failed {
            error: format!("Upload interrupted by sign-in redirect ({status})"),
            kind: FailKind::Redirected(status),
        })),
        Err(UploadError::Failed(error)) => Err(Some(Failed { error: *error, kind: FailKind::Other })),
    };
    out.send(Copied::Done(attempt, done)).ok();
    woke();
}

fn upload(host: &mut dyn AttachmentsHost, server: Server, name: String, mime: String, size: u64, source: UploadSource) {
    let Some(prepared) = prepare_upload(host, name, mime, size, source) else {
        return;
    };
    let attempt = prepared.attempt;
    let spawn_name = prepared.name.clone();
    let directory = host.composer_directory();
    let (out, wake) = {
        let a = host.attach_ref();
        (a.runner.uploads_tx.clone(), a.store.waker.clone())
    };
    let spawned = spawn_async("attachment-upload", async move {
        execute_upload(&server, &directory, prepared, out, wake).await;
    });
    if let Err(err) = spawned {
        fail_prepared_upload(host, attempt, format!("{spawn_name}: {err}"));
    }
}

/// Takes in the uploads' progress and answers, and stalls that came due; an upload cancelled
/// or stalled since lands nowhere.
pub fn poll_uploads(host: &mut dyn AttachmentsHost, tx: &mut Tx) -> bool {
    let now = tx.clock();
    let (runner_id, events, next_stall) = {
        let a = host.attach_ref();
        let mut events = Vec::new();
        while let Ok(copied) = a.runner.uploads_rx.try_recv() {
            events.push(copied);
        }
        (std::ptr::from_ref(a.runner).addr(), events, a.uploads.next_stall())
    };
    let stall_due = next_stall.is_some_and(|due| now + 1e-9 >= due);
    if events.is_empty() && !stall_due {
        if next_stall.is_some() || HAS_ARMED.get() {
            sync_wake(host.attach_ref().store.waker.as_ref(), runner_id, next_stall, tx);
        }
        return false;
    }
    let mut changed = false;
    for copied in events {
        match copied {
            Copied::HandlePhase(read_id, phase) => {
                host.attach_mut().runner.pending_handles.set_phase(read_id, phase);
            }
            Copied::InlineReady { read_id, server, draft, attachment } => {
                host.attach_mut().runner.pending_handles.settle(read_id);
                if host.land_inline(&server, draft.as_deref(), attachment) {
                    tx.animated();
                    tx.follow_edge();
                }
                changed = true;
            }
            Copied::BeginUpload { attempt, id, name, mime, size, stop, tag, server, draft } => {
                let same_draft = host.active_server() == server && host.draft_key() == draft;
                if same_draft {
                    host.on_draft_edited();
                }
                let registered = {
                    let a = host.attach_mut();
                    uploads::step(
                        &mut a.runner.seq,
                        a.uploads,
                        uploads::Event::StartedWithAttempt {
                            attempt,
                            id: &id,
                            name: &name,
                            mime: &mime,
                            size,
                        },
                    )
                    .into_iter()
                    .any(|e| matches!(e, uploads::Effect::Run(_)))
                };
                if registered {
                    host.on_uploads_shown();
                    host.attach_mut().runner.runs.insert(
                        attempt,
                        UploadRun {
                            source: Arc::new(UploadSource::Clipboard(Vec::new())),
                            stop,
                            tag,
                            server,
                            draft,
                        },
                    );
                    if same_draft {
                        tx.animated();
                        tx.follow_edge();
                    }
                }
                changed = true;
            }
            Copied::UploadUnavailable { read_id } => {
                host.attach_mut().runner.pending_handles.settle(read_id);
                host.toast_fail(
                    opencode_i18n::t!("rune.attach.failed").into(),
                    opencode_i18n::t!("common.requestFailed").into(),
                );
                changed = true;
            }
            Copied::ReadFailed { read_id, name, error } => {
                host.attach_mut().runner.pending_handles.settle(read_id);
                host.toast_fail(
                    opencode_i18n::t!("rune.attach.failed").into(),
                    format!("{name}: {}", opencode_ui::toast::plain(&error)),
                );
                changed = true;
            }
            Copied::BatchSettled(ids) => {
                host.attach_mut().runner.pending_handles.settle_all(&ids);
                changed = true;
            }
            Copied::Progress(attempt, loaded, total) => {
                let event = uploads::Event::Progress { attempt, loaded, total, now };
                let (effects, step_changed) = {
                    let a = host.attach_mut();
                    // `uploads::progress` can mutate `size`/`loaded` while returning `Effects::none()`
                    // when an already-`Sent` zero-size upload reports its final byte count, so
                    // compare the single matching entry's mutable fields instead of cloning all.
                    let before = a.uploads.list().iter().enumerate().find_map(|(i, u)| {
                        (u.attempt == attempt).then_some((i, u.size, u.loaded, u.transfer))
                    });
                    let effects = uploads::step(&mut a.runner.seq, a.uploads, event);
                    let step_changed = before.is_some_and(|(i, size, loaded, transfer)| {
                        a.uploads
                            .list()
                            .get(i)
                            .is_some_and(|u| (u.size, u.loaded, u.transfer) != (size, loaded, transfer))
                    });
                    (effects, step_changed)
                };
                changed |= step_changed;
                upload_effects(host, effects, None, tx);
            }
            Copied::Done(attempt, done) => {
                let event = if done.is_ok() {
                    uploads::Event::Succeeded { attempt }
                } else {
                    uploads::Event::Failed { attempt }
                };
                let (effects, step_changed) = {
                    let a = host.attach_mut();
                    let before = a.uploads.clone();
                    let effects = uploads::step(&mut a.runner.seq, a.uploads, event);
                    (effects, *a.uploads != before)
                };
                changed |= step_changed;
                upload_effects(host, effects, Some(done), tx);
            }
        }
    }
    if host.attach_ref().uploads.next_stall().is_some_and(|due| now + 1e-9 >= due) {
        let effects = {
            let a = host.attach_mut();
            uploads::step(&mut a.runner.seq, a.uploads, uploads::Event::Tick { now })
        };
        changed |= !effects.is_empty();
        upload_effects(host, effects, None, tx);
    }
    let a = host.attach_ref();
    let next_stall = a.uploads.next_stall();
    if next_stall.is_some() || HAS_ARMED.get() {
        sync_wake(a.store.waker.as_ref(), runner_id, next_stall, tx);
    }
    changed
}

fn take_same_draft(
    host: &dyn AttachmentsHost,
    attempt: Attempt,
    run: Option<&UploadRun>,
    aborted_same_draft: &mut Vec<(Attempt, bool)>,
) -> bool {
    if let Some(r) = run {
        host.active_server() == r.server && host.draft_key() == r.draft
    } else {
        aborted_same_draft
            .iter()
            .position(|&(a, _)| a == attempt)
            .is_some_and(|i| aborted_same_draft.swap_remove(i).1)
    }
}

fn upload_effects(
    host: &mut dyn AttachmentsHost,
    effects: Effects<uploads::Effect>,
    mut done: Option<Result<PathAttachment, Option<Failed>>>,
    tx: &mut Tx,
) {
    // Timeouts emit Abort right before Reject for the same attempt; remember whether each
    // aborted run belonged to the active draft so Reject does not lose its scope once removed.
    let mut aborted_same_draft: Vec<(Attempt, bool)> = Vec::new();
    for effect in effects {
        match effect {
            uploads::Effect::Run(_) | uploads::Effect::WakeAt(_) => {}
            uploads::Effect::Abort(attempt) => {
                let run = host.attach_mut().runner.runs.remove(&attempt);
                if let Some(run) = run {
                    let same_draft = host.active_server() == run.server && host.draft_key() == run.draft;
                    aborted_same_draft.push((attempt, same_draft));
                    run.stop.store(true, Ordering::Relaxed);
                    opencode_kit::client::Server::abort_upload(&run.tag);
                }
            }
            uploads::Effect::Resolve(attempt) => {
                let run = host.attach_mut().runner.runs.remove(&attempt);
                let same_draft = take_same_draft(host, attempt, run.as_ref(), &mut aborted_same_draft);
                if let (Some(run), Some(Ok(r))) = (run, done.take()) {
                    if let UploadSource::Inline(bytes) = &*run.source {
                        // A switch back, removal or tab change wins over the outstanding copy.
                        if host.active_server() != run.server || host.draft_key() != run.draft || host.attachment_input().audio {
                            continue;
                        }
                        let Some(i) = host.attach_ref().files.iter().position(|f| Arc::ptr_eq(&f.bytes, bytes)) else { continue };
                        let file = host.attach_mut().files.remove(i);
                        host.on_attachment_replaced(&file, &r.path);
                    }
                    host.land_upload(&run.server, run.draft.as_deref(), r);
                }
                // The upload card gives way to the landed chip: only this commit, not the
                // 20 Hz progress ticks above, needs the composer's grow and the lane's lift.
                if same_draft {
                    tx.animated();
                    tx.follow_edge();
                }
            }
            uploads::Effect::Reject(attempt, why) => {
                let run = host.attach_mut().runner.runs.remove(&attempt);
                let same_draft = take_same_draft(host, attempt, run.as_ref(), &mut aborted_same_draft);
                let failed = match done.take() {
                    Some(Err(Some(f))) => Some(f),
                    _ => None,
                };
                if let (Some(run), Some(f)) = (&run, &failed) {
                    match f.kind {
                        FailKind::Unauthorized(status) => host.on_upload_auth_failed(&run.server, status, false),
                        FailKind::Redirected(status) => host.on_upload_auth_failed(&run.server, status, true),
                        FailKind::Other => {}
                    }
                }
                let line = match (why, &failed) {
                    (uploads::Reject::Failed, Some(f)) => opencode_ui::toast::plain(&f.error),
                    _ => opencode_i18n::t!("common.requestFailed").to_owned(),
                };
                // Desktop's `onUploadError` toast: no action, gone after the region's 5 s.
                host.toast_say(opencode_i18n::t!("prompt.toast.uploadFailed.title").into(), line);
                tx.animated();
                if same_draft {
                    tx.follow_edge();
                }
            }
        }
    }
}

/// The upload card's cancel (`upload.cancelled`): it leaves the composer, its copy stops,
/// and what the copy answers later is dropped.
pub fn cancel_upload(host: &mut dyn AttachmentsHost, id: &str) {
    let effects = {
        let a = host.attach_mut();
        uploads::step(&mut a.runner.seq, a.uploads, uploads::Event::Cancelled { id })
    };
    for effect in effects {
        if let uploads::Effect::Abort(attempt) = effect
            && let Some(run) = host.attach_mut().runner.runs.remove(&attempt)
        {
            run.stop.store(true, Ordering::Relaxed);
            opencode_kit::client::Server::abort_upload(&run.tag);
        }
    }
}
