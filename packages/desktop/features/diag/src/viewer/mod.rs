//! Offline `.runecap` v1 time-travel viewer drawer (`diag.open_capture`).
//!
//! Opens any saved or dropped `.runecap` v1 file inside Desktop's standard `DialogSize::XLarge`
//! modal drawer without blocking UI input:
//! - Bounded `16 MiB` regular-file read plus off-UI `CaptureViewer::from_bytes` decode and
//!   checkpoint indexing via a single active `"runecap-viewer"` worker with latest-request
//!   generation fencing (`io.rs`).
//! - Explicit [`CaptureDrawerState`] machine (`machine.rs`) stored in a per-window kernel
//!   [`opencode_kernel::Slot`] (`0` new `struct App` fields, `0` idle threads or timers, full
//!   memory release on close).
//! - Pure-memory [`open_bytes`] entry point works on both native and `wasm32`.

#[cfg(not(target_arch = "wasm32"))]
mod io;
mod keys;
mod machine;
#[cfg(feature = "perf-monitor")]
mod memory;
#[cfg(not(target_arch = "wasm32"))]
mod paths;
mod view;

#[cfg(not(target_arch = "wasm32"))]
use std::sync::mpsc::TryRecvError;

#[cfg(not(target_arch = "wasm32"))]
use opencode_i18n::t;
use rune::rewind::capture::viewer::{CaptureViewer, PlaybackState};
#[cfg(not(target_arch = "wasm32"))]
use rune::{FileDialogOptions, FileDialogResult};
use rune::{Tx, WakeKey};

pub use self::keys::key;
#[cfg(not(target_arch = "wasm32"))]
use self::machine::PickerPickedPayload;
use self::machine::{CaptureDrawerState, Effect, Event, OpenBytesPayload, step};
#[cfg(not(target_arch = "wasm32"))]
use self::paths::on_drop_files;
#[cfg(not(target_arch = "wasm32"))]
pub use self::paths::{
    is_single_external_runecap_for, on_open_files, open_picker, try_open_dropped_paths,
};
pub use self::view::layer;
use super::host::DiagHost;

/// Registered overlay identifier for the offline `.runecap` viewer drawer.
pub const OVERLAY_ID: &str = "dialog.diag_capture_viewer";

/// Keyed timer wake for exact `f64` playback deadlines across 240/120/60/30 Hz and captured cadences.
const VIEWER_PLAYBACK_WAKE_KEY: WakeKey = WakeKey::new(0x5243_4150_504C_4130);

#[derive(Default)]
pub struct CaptureViewerSlot {
    #[cfg(not(target_arch = "wasm32"))]
    next_seq: u64,
    state: CaptureDrawerState,
    #[cfg(not(target_arch = "wasm32"))]
    worker: io::CaptureWorker,
    /// Empty fallback viewer returned by `CaptureViewer::view`'s non-fallible lens if a stale UI
    /// callback ever fires after closing. Holds `ViewerState::Empty` (zero heap allocations).
    closed_sink: CaptureViewer,
}

/// Opens an in-memory `.runecap` buffer in the offline viewer drawer (native and `wasm32`).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub fn open_bytes(s: &mut dyn DiagHost, bytes: Vec<u8>, source_label: String, tx: &mut Tx) {
    let return_focus = tx.focused().map(str::to_owned);
    open_bytes_inner(s, bytes, source_label, return_focus, tx);
}

/// Opens an in-memory `.runecap` buffer in the offline viewer drawer, restoring focus to
/// `return_focus` (falling back to the currently focused element when `None`) on close.
#[cfg(not(target_arch = "wasm32"))]
pub fn open_bytes_with_focus(
    s: &mut dyn DiagHost,
    bytes: Vec<u8>,
    source_label: String,
    return_focus: Option<String>,
    tx: &mut Tx,
) {
    let return_focus = return_focus.or_else(|| tx.focused().map(str::to_owned));
    open_bytes_inner(s, bytes, source_label, return_focus, tx);
}

fn open_bytes_inner(
    s: &mut dyn DiagHost,
    bytes: Vec<u8>,
    source_label: String,
    return_focus: Option<String>,
    tx: &mut Tx,
) {
    let _ = dispatch(
        s,
        Event::OpenBytes(Box::new(OpenBytesPayload {
            bytes,
            source_label,
            return_focus,
        })),
        Some(tx),
    );
}

/// Closes the viewer drawer, cancels any in-flight load, stops playback, and releases decoded data.
pub fn close(s: &mut dyn DiagHost, tx: &mut Tx) {
    let _ = dispatch(s, Event::Close, Some(tx));
}

/// Cancels pending loads and releases all decoded memory when a window closes.
pub fn on_close(s: &mut dyn DiagHost) {
    let Some(slot) = s.viewer_try_mut() else {
        return;
    };
    #[cfg(not(target_arch = "wasm32"))]
    let effects = step(&mut slot.next_seq, &mut slot.state, Event::Close);
    #[cfg(target_arch = "wasm32")]
    let effects = step(&mut slot.state, Event::Close);
    #[cfg(not(target_arch = "wasm32"))]
    for effect in effects {
        if let Effect::CancelWorker { min_seq } = effect {
            slot.worker.cancel(min_seq);
        }
    }
    #[cfg(target_arch = "wasm32")]
    let _ = effects;
}

/// Polls in-flight off-UI load completion and active playback timers with an O(1) idle fast path.
pub fn poll(s: &mut dyn DiagHost, now: f64, tx: &mut Tx) -> bool {
    let action = {
        let slot = s.viewer_untracked();
        match &slot.state {
            CaptureDrawerState::Closed | CaptureDrawerState::Failed(_) => return false,
            #[cfg(not(target_arch = "wasm32"))]
            CaptureDrawerState::Picking(_) => return false,
            #[cfg(not(target_arch = "wasm32"))]
            CaptureDrawerState::Loading(loading) => {
                let Some(rx) = loading.rx.as_ref() else {
                    return false;
                };
                match rx.try_recv() {
                    Ok(outcome) => PollAction::Event(Event::LoadFinished(Box::new(outcome))),
                    Err(TryRecvError::Empty) => return false,
                    Err(TryRecvError::Disconnected) => {
                        PollAction::Event(Event::LoadChannelClosed { seq: loading.seq })
                    }
                }
            }
            CaptureDrawerState::Open(open) => match open.viewer.loaded().map(|v| v.playback) {
                Some(PlaybackState::Playing { next_due, .. }) => {
                    if now >= next_due {
                        PollAction::ViewerTick
                    } else {
                        tx.wake_at_key(VIEWER_PLAYBACK_WAKE_KEY, next_due);
                        return false;
                    }
                }
                _ => return false,
            },
        }
    };

    match action {
        #[cfg(not(target_arch = "wasm32"))]
        PollAction::Event(event) => dispatch(s, event, Some(tx)),
        PollAction::ViewerTick => {
            let slot = s.viewer_mut();
            match &mut slot.state {
                CaptureDrawerState::Open(open) => {
                    let changed = open.viewer.poll(now, tx);
                    sync_playback_wake(&open.viewer, tx);
                    changed
                }
                _ => false,
            }
        }
    }
}

fn sync_playback_wake(viewer: &CaptureViewer, tx: &mut Tx) {
    match viewer.loaded().map(|v| v.playback) {
        Some(PlaybackState::Playing { next_due, .. }) => {
            tx.wake_at_key(VIEWER_PLAYBACK_WAKE_KEY, next_due);
        }
        _ => tx.cancel_wake(VIEWER_PLAYBACK_WAKE_KEY),
    }
}

enum PollAction {
    #[cfg(not(target_arch = "wasm32"))]
    Event(Event),
    ViewerTick,
}

#[inline(never)]
fn viewer_lens_in(s: &mut dyn DiagHost) -> &mut CaptureViewer {
    let slot = s.viewer_mut();
    match &mut slot.state {
        CaptureDrawerState::Open(open) => &mut open.viewer,
        #[cfg(not(target_arch = "wasm32"))]
        CaptureDrawerState::Picking(picking) => match picking.previous.as_deref_mut() {
            Some(machine::OpenContent::Open { viewer, .. }) => viewer,
            Some(machine::OpenContent::Failed { .. }) | None => &mut slot.closed_sink,
        },
        _ => &mut slot.closed_sink,
    }
}

#[inline]
pub(super) fn viewer_lens<H: DiagHost + 'static>(s: &mut H) -> &mut CaptureViewer {
    viewer_lens_in(s)
}

fn dispatch(s: &mut dyn DiagHost, event: Event, mut tx: Option<&mut Tx>) -> bool {
    let effects = {
        let slot = s.viewer_mut();
        #[cfg(not(target_arch = "wasm32"))]
        {
            step(&mut slot.next_seq, &mut slot.state, event)
        }
        #[cfg(target_arch = "wasm32")]
        {
            step(&mut slot.state, event)
        }
    };
    let mut redraw = false;
    for effect in effects {
        match effect {
            #[cfg(not(target_arch = "wasm32"))]
            Effect::CancelWorker { min_seq } => {
                if let Some(t) = tx.as_deref_mut() {
                    t.cancel_wake(VIEWER_PLAYBACK_WAKE_KEY);
                }
                s.viewer_untracked().worker.cancel(min_seq);
            }
            #[cfg(not(target_arch = "wasm32"))]
            Effect::OpenPicker { seq } => {
                if let Some(t) = tx.as_deref_mut() {
                    t.cancel_wake(VIEWER_PLAYBACK_WAKE_KEY);
                    let options = FileDialogOptions {
                        title: t!("rune.diagViewer.openTitle").to_owned(),
                        directory: s.capture_dialog_dir(),
                        filters: vec![(
                            t!("rune.diagCapture.filterLabel").to_owned(),
                            vec!["runecap".to_owned()],
                        )],
                        add_to_recent: false,
                        ..Default::default()
                    };
                    s.open_file_dialog(
                        options,
                        t,
                        Box::new(move |s, answer, tx| {
                            on_picker_answer(s, seq, answer, tx);
                        }),
                    );
                }
            }
            #[cfg(not(target_arch = "wasm32"))]
            Effect::SpawnLoad {
                seq,
                source,
                source_label,
            } => {
                let waker = s.diag_waker();
                let res = s
                    .viewer_untracked()
                    .worker
                    .enqueue(seq, source, source_label, waker);
                match res {
                    Ok(rx) => {
                        let follow = {
                            let slot = s.viewer_mut();
                            step(
                                &mut slot.next_seq,
                                &mut slot.state,
                                Event::LoadStarted { seq, rx },
                            )
                        };
                        if !follow.is_empty() {
                            redraw = true;
                        }
                    }
                    Err(message) => {
                        redraw |= dispatch(
                            s,
                            Event::LoadSpawnFailed { seq, message },
                            tx.as_deref_mut(),
                        );
                    }
                }
            }
            Effect::OverlayOpened { return_focus } => {
                s.blur_composer();
                s.on_overlay_opened(OVERLAY_ID, return_focus);
                // Blur background focus without focusing the Close button so `Space` toggles
                // playback immediately when the capture opens.
                if let Some(t) = tx.as_deref_mut() {
                    t.blur();
                }
            }
            Effect::OverlayClosed { return_focus } => {
                s.on_overlay_closed(OVERLAY_ID);
                if let Some(t) = tx.as_deref_mut() {
                    t.cancel_wake(VIEWER_PLAYBACK_WAKE_KEY);
                    if let Some(focus) = return_focus {
                        t.return_focus(focus, t.focus_visible());
                    } else {
                        t.blur();
                    }
                }
            }
            Effect::Redraw => {
                redraw = true;
                if let Some(t) = tx.as_deref_mut() {
                    t.instant();
                }
            }
        }
    }
    redraw
}

#[cfg(not(target_arch = "wasm32"))]
fn on_picker_answer(s: &mut dyn DiagHost, seq: u64, answer: FileDialogResult, tx: &mut Tx) {
    let event = match answer {
        Ok(Some(path)) => {
            let source_label = io::label_for_path(&path);
            Event::PickerPicked(Box::new(PickerPickedPayload {
                seq,
                path,
                source_label,
            }))
        }
        Ok(None) => Event::PickerCancelled { seq },
        Err(err) => Event::PickerFailed {
            seq,
            message: err.to_string(),
        },
    };
    let _ = dispatch(s, event, Some(tx));
}
