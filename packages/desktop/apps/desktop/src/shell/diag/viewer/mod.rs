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
mod machine;
mod view;

#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::mpsc::TryRecvError;

#[cfg(not(target_arch = "wasm32"))]
use opencode_i18n::t;
use opencode_kernel::{AppOverlays as _, Feature, KernelBuilder, OverlayRegistration, Slot};
#[cfg(not(target_arch = "wasm32"))]
use opencode_kernel::{CommandEntry, EscapeLayer};
use rune::rewind::capture::viewer::{
    CaptureViewer, ElementDelta, ElementState, PlaybackState, ViewerEvent,
};
use rune::rewind::capture::{
    FrameIntervalSample, SemanticNode, TimelineDelta, TimelineElement, TimelineFrame,
};
#[cfg(not(target_arch = "wasm32"))]
use rune::{FileDialogOptions, FileDialogResult};
use rune::{Key, KeyEvent, Tx, WakeKey};

#[cfg(not(target_arch = "wasm32"))]
use self::machine::{OpenPathPayload, PickerPickedPayload};
use self::machine::{CaptureDrawerState, Effect, Event, OpenBytesPayload, step};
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

impl CaptureViewerSlot {
    /// Approximate heap bytes retained by the currently loaded `.runecap` viewer (`0` when closed).
    pub(crate) fn estimated_bytes(&self) -> usize {
        match &self.state {
            CaptureDrawerState::Closed => 0,
            #[cfg(not(target_arch = "wasm32"))]
            CaptureDrawerState::Picking(picking) => {
                let prev = match picking.previous.as_deref() {
                    Some(machine::OpenContent::Open {
                        source_label,
                        viewer,
                    }) => size_of::<machine::OpenContent>()
                        .saturating_add(source_label.capacity())
                        .saturating_add(viewer_bytes(viewer)),
                    Some(machine::OpenContent::Failed {
                        source_label,
                        message,
                    }) => size_of::<machine::OpenContent>()
                        .saturating_add(source_label.capacity())
                        .saturating_add(message.capacity()),
                    None => 0,
                };
                size_of::<machine::PickingState>().saturating_add(prev)
            }
            #[cfg(not(target_arch = "wasm32"))]
            CaptureDrawerState::Loading(loading) => {
                size_of::<machine::LoadingState>().saturating_add(loading.source_label.capacity())
            }
            CaptureDrawerState::Open(open) => size_of::<machine::OpenState>()
                .saturating_add(open.source_label.capacity())
                .saturating_add(viewer_bytes(&open.viewer)),
            CaptureDrawerState::Failed(failed) => size_of::<machine::FailedState>()
                .saturating_add(failed.source_label.capacity())
                .saturating_add(failed.message.capacity()),
        }
    }
}

fn viewer_bytes(viewer: &CaptureViewer) -> usize {
    let mut total = size_of::<CaptureViewer>();
    let Some(loaded) = viewer.loaded() else {
        return total;
    };
    let analysis = &loaded.analysis;
    let cap = analysis.runecap();
    let frame_deltas_bytes = cap.timeline_frames.iter().fold(0usize, |acc, frame| {
        acc.saturating_add(
            frame
                .deltas
                .capacity()
                .saturating_mul(size_of::<TimelineDelta>()),
        )
    });
    total = total
        .saturating_add(analysis.checkpoint_bytes())
        .saturating_add(
            cap.timeline_frames
                .capacity()
                .saturating_mul(size_of::<TimelineFrame>()),
        )
        .saturating_add(frame_deltas_bytes)
        .saturating_add(
            cap.timeline_elements
                .capacity()
                .saturating_mul(size_of::<TimelineElement>()),
        )
        .saturating_add(
            cap.semantic
                .nodes
                .capacity()
                .saturating_mul(size_of::<SemanticNode>()),
        )
        .saturating_add(
            cap.frame_intervals
                .capacity()
                .saturating_mul(size_of::<FrameIntervalSample>()),
        )
        .saturating_add(
            loaded
                .cached_elements()
                .len()
                .saturating_mul(size_of::<ElementState>()),
        )
        .saturating_add(
            loaded
                .cached_deltas()
                .len()
                .saturating_mul(size_of::<ElementDelta>()),
        )
        .saturating_add(
            loaded
                .overlap_candidates
                .capacity()
                .saturating_mul(size_of::<u32>()),
        );
    total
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

/// Whether `path` has a `.runecap` extension (case-insensitive).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn is_runecap_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("runecap"))
}

/// Whether a file drag consists of a single external `.runecap` file (excluding internal timeline
/// image drags and mixed/multi-file drops).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn is_single_external_runecap(paths: &[PathBuf]) -> bool {
    paths.len() == 1 && is_runecap_path(&paths[0]) && !session_view::images::drag::is_own(&paths[0])
}

/// Non-destructive drag predicate for root/modal `accepts_drag`: matches a single external
/// `.runecap` while leaving internal Files/Review tree drags on their mention route.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn is_single_external_runecap_for(s: &App, paths: &[PathBuf]) -> bool {
    is_single_external_runecap(paths)
        && !s
            .kernel
            .slots
            .untracked(&crate::open_in::OPEN_IN)
            .is_dragged_path(&paths[0])
}

/// Routes a single external `.runecap` drop to the offline viewer; returns `true` when consumed.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn try_open_dropped_paths(s: &mut App, paths: &[PathBuf], tx: &mut Tx) -> bool {
    if !is_single_external_runecap(paths) {
        return false;
    }
    open_path(s, paths[0].clone(), tx);
    true
}

/// Handles a single `.runecap` dropped directly onto the open viewer drawer.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn on_drop_files(s: &mut App, paths: &[PathBuf], tx: &mut Tx) {
    let _ = try_open_dropped_paths(s, paths, tx);
}

/// Handles OS file-open / headless `open_files` payloads carrying a `.runecap` bundle.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn on_open_files(s: &mut App, paths: &[PathBuf], tx: &mut Tx) {
    if let Some(path) = paths.iter().find(|path| is_runecap_path(path)) {
        open_path(s, path.clone(), tx);
    }
}

/// Opens the native file picker filtered to `.runecap` diagnostic captures.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn open_picker(s: &mut App, tx: &mut Tx) {
    let return_focus = tx.focused().map(str::to_owned);
    let _ = dispatch(s, Event::RequestPicker { return_focus }, Some(tx));
}

/// Opens a local `.runecap` file in the offline viewer drawer via the bounded off-UI worker.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn open_path(s: &mut App, path: PathBuf, tx: &mut Tx) {
    let source_label = io::label_for_path(&path);
    let return_focus = tx.focused().map(str::to_owned);
    let _ = dispatch(
        s,
        Event::OpenPath(Box::new(OpenPathPayload {
            path,
            source_label,
            return_focus,
        })),
        Some(tx),
    );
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

/// Scopes keyboard shortcuts and focus to the open `.runecap` viewer drawer so shell and composer
/// shortcuts cannot fire behind the modal.
pub(crate) fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !s
        .kernel
        .slots
        .untracked(&CAPTURE_VIEWER)
        .state
        .is_modal_visible()
    {
        return false;
    }
    if s.kernel
        .overlays
        .top()
        .is_some_and(|top| top.id != OVERLAY_ID)
    {
        return false;
    }

    if ev.key == Key::Escape && !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.shift) {
        let has_selection = s
            .kernel
            .slots
            .untracked(&CAPTURE_VIEWER)
            .state
            .active_viewer()
            .and_then(CaptureViewer::loaded)
            .is_some_and(|loaded| loaded.selected_element.is_some());
        if has_selection {
            let slot = s.kernel.slots.get_mut(&CAPTURE_VIEWER);
            if let CaptureDrawerState::Open(open) = &mut slot.state {
                let _ = open.viewer.dispatch(ViewerEvent::ClearSelection, Some(tx));
                return true;
            }
        }
        close(s, tx);
        return true;
    }

    // Let focused modal and inner CaptureViewer buttons activate on Enter and let Tab traverse
    // modal buttons when there are no overlapping stage boxes to cycle.
    let focused_drawer_control = tx
        .focused()
        .is_some_and(|k| k.starts_with("diag-viewer-") || k.starts_with("runecap-"));
    if ev.key == Key::Enter && focused_drawer_control {
        return false;
    }
    if ev.key == Key::Tab {
        let has_overlap = s
            .kernel
            .slots
            .untracked(&CAPTURE_VIEWER)
            .state
            .active_viewer()
            .and_then(CaptureViewer::loaded)
            .is_some_and(|loaded| loaded.overlap_candidates.len() > 1);
        if !has_overlap {
            return false;
        }
    }

    if !(ev.mods.cmd || ev.mods.ctrl) {
        let is_open = matches!(
            s.kernel.slots.untracked(&CAPTURE_VIEWER).state,
            CaptureDrawerState::Open(_)
        );
        if is_open {
            let slot = s.kernel.slots.get_mut(&CAPTURE_VIEWER);
            if let CaptureDrawerState::Open(open) = &mut slot.state
                && open.viewer.key(ev, tx)
            {
                sync_playback_wake(&open.viewer, tx);
                return true;
            }
        }
    }

    // Consume remaining keys while the modal drawer is topmost so shell/composer shortcuts and
    // type-to-compose cannot act behind the viewer.
    true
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
