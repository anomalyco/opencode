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
use opencode_kernel::{AppOverlays as _, Feature, KernelBuilder, OverlayRegistration, Slot};
#[cfg(not(target_arch = "wasm32"))]
use opencode_kernel::{CommandEntry, EscapeLayer};
use rune::rewind::capture::viewer::{CaptureViewer, PlaybackState};
#[cfg(not(target_arch = "wasm32"))]
use rune::{FileDialogOptions, FileDialogResult};
use rune::{Tx, WakeKey};

use self::keys::key;
use self::machine::{CaptureDrawerState, Effect, Event, OpenBytesPayload, step};
#[cfg(not(target_arch = "wasm32"))]
use self::machine::PickerPickedPayload;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use self::paths::{is_single_external_runecap_for, on_open_files, open_picker, try_open_dropped_paths};
#[cfg(not(target_arch = "wasm32"))]
use self::paths::on_drop_files;
use crate::App;

/// Registered overlay identifier for the offline `.runecap` viewer drawer.
pub(crate) const OVERLAY_ID: &str = "dialog.diag_capture_viewer";

/// Keyed timer wake for exact `f64` playback deadlines across 240/120/60/30 Hz and captured cadences.
const VIEWER_PLAYBACK_WAKE_KEY: WakeKey = WakeKey::new(0x5243_4150_504C_4159);

/// Per-window `.runecap` viewer state slot.
pub(crate) static CAPTURE_VIEWER: Slot<CaptureViewerSlot> = Slot::new();

#[derive(Default)]
pub(crate) struct CaptureViewerSlot {
    #[cfg(not(target_arch = "wasm32"))]
    next_seq: u64,
    state: CaptureDrawerState,
    #[cfg(not(target_arch = "wasm32"))]
    worker: io::CaptureWorker,
    /// Empty fallback viewer returned by `CaptureViewer::view`'s non-fallible lens if a stale UI
    /// callback ever fires after closing. Holds `ViewerState::Empty` (zero heap allocations).
    closed_sink: CaptureViewer,
}

/// Kernel feature registration for the offline `.runecap` time-travel viewer drawer.
pub(crate) struct CaptureViewerFeature;

impl Feature<App> for CaptureViewerFeature {
    fn id(&self) -> &'static str {
        "feature.diag_viewer"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&CAPTURE_VIEWER);
        builder.add_close("diag_viewer.closing", on_close);
        #[cfg(not(target_arch = "wasm32"))]
        builder.add_command(
            CommandEntry::<App>::from_key(
                "diag.open_capture",
                opencode_i18n::key!("rune.command.diag.openCapture"),
                crate::commands::order::DIAG_OPEN_CAPTURE,
                open_picker,
            )
            .describe(opencode_i18n::key!(
                "rune.command.diag.openCapture.description"
            )),
        );
        builder.register_overlay(
            OverlayRegistration::<App>::new(OVERLAY_ID)
                .with_render(crate::overlays::layer::DIALOG, |s, cx| {
                    let p = &crate::palette::pal(s.dark(cx));
                    view::layer(s, p, cx)
                })
                .with_key(key)
                .with_dismiss(close),
        );
        #[cfg(not(target_arch = "wasm32"))]
        builder.register_escape_layer(EscapeLayer::<App>::new(
            "escape.diag_capture_inspect",
            crate::overlays::escape_band::CHROME,
            crate::diag_capture::has_active_inspect,
            |s, _, tx| crate::diag_capture::cancel_inspect(s, tx),
        ));
        // Formats load failures through `I18N` and advances active viewer playback timers.
        builder
            .schedule(crate::tick::stage::INGEST_LOCAL, "diag_viewer.poll", poll)
            .after("language.poll");
    }
}

/// Opens an in-memory `.runecap` buffer in the offline viewer drawer (native and `wasm32`).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn open_bytes(s: &mut App, bytes: Vec<u8>, source_label: String, tx: &mut Tx) {
    let return_focus = tx.focused().map(str::to_owned);
    open_bytes_inner(s, bytes, source_label, return_focus, tx);
}

/// Opens an in-memory `.runecap` buffer in the offline viewer drawer, restoring focus to
/// `return_focus` (falling back to the currently focused element when `None`) on close.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn open_bytes_with_focus(
    s: &mut App,
    bytes: Vec<u8>,
    source_label: String,
    return_focus: Option<String>,
    tx: &mut Tx,
) {
    let return_focus = return_focus.or_else(|| tx.focused().map(str::to_owned));
    open_bytes_inner(s, bytes, source_label, return_focus, tx);
}

fn open_bytes_inner(
    s: &mut App,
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
pub(crate) fn close(s: &mut App, tx: &mut Tx) {
    let _ = dispatch(s, Event::Close, Some(tx));
}

/// Cancels pending loads and releases all decoded memory when a window closes.
pub(crate) fn on_close(s: &mut App) {
    let Some(slot) = s.kernel.slots.try_get_mut(&CAPTURE_VIEWER) else {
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
pub(crate) fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let action = {
        let slot = s.kernel.slots.untracked(&CAPTURE_VIEWER);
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
            let slot = s.kernel.slots.get_mut(&CAPTURE_VIEWER);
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

pub(super) fn viewer_lens(s: &mut App) -> &mut CaptureViewer {
    let slot = s.kernel.slots.get_mut(&CAPTURE_VIEWER);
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

fn dispatch(s: &mut App, event: Event, mut tx: Option<&mut Tx>) -> bool {
    let effects = {
        let slot = s.kernel.slots.get_mut(&CAPTURE_VIEWER);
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
                s.kernel
                    .slots
                    .untracked(&CAPTURE_VIEWER)
                    .worker
                    .cancel(min_seq);
            }
            #[cfg(not(target_arch = "wasm32"))]
            Effect::OpenPicker { seq } => {
                if let Some(t) = tx.as_deref_mut() {
                    t.cancel_wake(VIEWER_PLAYBACK_WAKE_KEY);
                    let options = FileDialogOptions {
                        title: t!("rune.diagViewer.openTitle").to_owned(),
                        directory: crate::dirs::downloads().or_else(crate::dirs::logs),
                        filters: vec![(
                            t!("rune.diagCapture.filterLabel").to_owned(),
                            vec!["runecap".to_owned()],
                        )],
                        add_to_recent: false,
                        ..Default::default()
                    };
                    t.open_file(
                        options,
                        move |s: &mut App, answer: FileDialogResult, tx: &mut Tx| {
                            on_picker_answer(s, seq, answer, tx);
                        },
                    );
                }
            }
            #[cfg(not(target_arch = "wasm32"))]
            Effect::SpawnLoad {
                seq,
                source,
                source_label,
            } => {
                let waker = (*s.waker).clone();
                let res = s.kernel.slots.untracked(&CAPTURE_VIEWER).worker.enqueue(
                    seq,
                    source,
                    source_label,
                    waker,
                );
                match res {
                    Ok(rx) => {
                        let follow = {
                            let slot = s.kernel.slots.get_mut(&CAPTURE_VIEWER);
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
                s.composer.focused = false;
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
fn on_picker_answer(s: &mut App, seq: u64, answer: FileDialogResult, tx: &mut Tx) {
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
