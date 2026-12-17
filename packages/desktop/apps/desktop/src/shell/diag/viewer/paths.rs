//! Native entry points that open a `.runecap` from a path: the picker, drops and OS file opens.

use std::path::{Path, PathBuf};

use rune::Tx;

use super::machine::{Event, OpenPathPayload};
use super::{dispatch, io};
use crate::App;

/// Whether `path` has a `.runecap` extension (case-insensitive).
pub(crate) fn is_runecap_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("runecap"))
}

/// Whether a file drag consists of a single external `.runecap` file (excluding internal timeline
/// image drags and mixed/multi-file drops).
pub(crate) fn is_single_external_runecap(paths: &[PathBuf]) -> bool {
    paths.len() == 1 && is_runecap_path(&paths[0]) && !session_view::images::drag::is_own(&paths[0])
}

/// Non-destructive drag predicate for root/modal `accepts_drag`: matches a single external
/// `.runecap` while leaving internal Files/Review tree drags on their mention route.
pub(crate) fn is_single_external_runecap_for(s: &App, paths: &[PathBuf]) -> bool {
    is_single_external_runecap(paths)
        && !s
            .kernel
            .slots
            .untracked(&crate::open_in::OPEN_IN)
            .is_dragged_path(&paths[0])
}

/// Routes a single external `.runecap` drop to the offline viewer; returns `true` when consumed.
pub(crate) fn try_open_dropped_paths(s: &mut App, paths: &[PathBuf], tx: &mut Tx) -> bool {
    if !is_single_external_runecap(paths) {
        return false;
    }
    open_path(s, paths[0].clone(), tx);
    true
}

/// Handles a single `.runecap` dropped directly onto the open viewer drawer.
pub(super) fn on_drop_files(s: &mut App, paths: &[PathBuf], tx: &mut Tx) {
    let _ = try_open_dropped_paths(s, paths, tx);
}

/// Handles OS file-open / headless `open_files` payloads carrying a `.runecap` bundle.
pub(crate) fn on_open_files(s: &mut App, paths: &[PathBuf], tx: &mut Tx) {
    if let Some(path) = paths.iter().find(|path| is_runecap_path(path)) {
        open_path(s, path.clone(), tx);
    }
}

/// Opens the native file picker filtered to `.runecap` diagnostic captures.
pub(crate) fn open_picker(s: &mut App, tx: &mut Tx) {
    let return_focus = tx.focused().map(str::to_owned);
    let _ = dispatch(s, Event::RequestPicker { return_focus }, Some(tx));
}

/// Opens a local `.runecap` file in the offline viewer drawer via the bounded off-UI worker.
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
