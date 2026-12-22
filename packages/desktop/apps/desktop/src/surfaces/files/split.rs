//! Lazy WebAssembly code-splitting boundary (`#[rune::split("workspace_code")]`) for
//! `opencode-feature-files` (UI/viewer/markdown/html/video), `opencode-feature-review`
//! (including `#72027` retained Review cooling), `opencode-code-view`, and
//! `rune_kit::diff::{DiffView, DiffState, PreparedDiff}`.
//!
//! Lightweight timeline helpers (`links::classify`, `code_paths::{path_line_suffix, reads_as_path}`,
//! `data::{is_virtual, is_outside, is_machine_file, file_tab_key, file_tab_path, normalize_path,
//! document_path, relative_path, OPEN_TAB_ID, OPEN_TAB_KEY}`, `trace`, `review::{REVIEW_KEY,
//! dir_key, data::encode_fs_path, Anchor, Located, locate}`) stay in `main.wasm` so timeline
//! rendering has zero Frame-0 delay. On split `wasm32` builds, `FILES` and `CUSTOM_DIFFS` are
//! inserted once this chunk loads, while `REVIEW` and the Review/diff vtable load lazily behind
//! `#[rune::split("workspace_review")]` inside [`review_split`]. On native desktop
//! and unsplit `-Dev` web builds, [`ready_module`] returns the eagerly built `Copy` vtable
//! synchronously in zero frames.

mod custom_diff;
mod pending;
mod review_split;
mod vtable;

pub(crate) use self::custom_diff::{
    PendingCustomDiff, close_pending_custom_diff, focus_pending_custom_diff,
    has_pending_custom_diff, insert_pending_custom_diff, is_failed_custom_diff,
    pending_custom_diff_active, render_custom_diff_failed,
    pending_custom_diff_files, pending_custom_diff_paths, pending_custom_diff_stamp,
    pending_custom_diff_totals, pending_custom_diff_version, pending_custom_diff_watched_stamp,
    reap_pending_custom_diffs,
};
use self::custom_diff::PendingCustomDiffStore;
pub(crate) use self::pending::{
    click_reply_link, custom_diff_focus, diff_focus, diff_retry, ensure_file_loaded,
    ensure_session_review, ensure_session_review_bg, ensure_workspace_files,
    enter_reply_fullscreen, expand_review_dir, filter_open_review, load_script_file,
    on_open_picker, open_change, open_file_at, open_file_for_session, open_file_or_page,
    open_file_source, open_file_viewer, open_link, open_reply_link, open_review,
    open_review_for_session, prepare_route, read_file, refresh_review_on_open,
    refresh_workspace_tree, reload_file, request_file_search, request_sidebar_file_search,
    set_session_change_mode, set_session_change_mode_bg, show_html_source, show_review,
    submit_files_filter, toggle_workspace_dir, tree_expand_workspace, tree_reveal,
};
use self::pending::PendingWorkspaceAction;
pub(crate) use self::review_split::{
    WorkspaceReviewModule, is_review_failed, ready_review_module, render_lazy_review,
    request_review_load_from_render, review_attach_tree_width, review_change_letter,
    review_page_tree, review_status_label, review_tree_file_icon, review_tree_row,
    review_tree_scroll, review_tree_width_bits,
};
pub(crate) use self::vtable::WorkspaceCodeModule;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::OnceLock;

use opencode_code_view::ExpandMode;
use opencode_feature_files::{self as files_feat, FilesHost};
use opencode_kernel::Slot;
use opencode_kit::servers::ServerKey;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune::lazy::LazyView;
use rune::split::{SplitSlot, slot};
use rune::{El, Tx, Waker};
use rune_kit::diff::{DiffMode, FileStatus};
use session_view::palette::Pal;

use super::app_link_directory;
use crate::App;
use crate::surfaces::split::{LoadPhase, push_bounded};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use crate::surfaces::split::{failed_pane, loading_pane, slot_failed_stale, toast_load_failure, wake_app};

/// Per-window split slot and queued actions for the `workspace_code` Wasm chunk (`0` new `App` fields).
pub(crate) static WORKSPACE_CODE_SPLIT: Slot<WorkspaceCodeSplit> = Slot::new_untracked_mut();

static LINK_TIP_HOOKS: OnceLock<(fn(&str, &str) -> Option<String>, fn() -> u64)> = OnceLock::new();
static CODE_NODE_TRIM: OnceLock<fn(bool) -> bool> = OnceLock::new();
#[cfg(feature = "perf-monitor")]
static CODE_NODE_BYTES: OnceLock<fn() -> usize> = OnceLock::new();

thread_local! {
    static BASIC_TIP_SCOPE: RefCell<(String, String, u64)> = RefCell::default();
}

/// Decoupled fixture-mode Review summary used by `location_card.rs`.
pub(crate) enum ReviewFixtureSummary {
    Loading,
    Empty,
    Ready { count: usize, added: u32, removed: u32 },
}

/// Decoupled inline `ui.code` render arguments parsed in `plugin_host/ui/code_node.rs`.
pub(crate) struct CodeNodeArgs<'a> {
    pub(crate) content: &'a str,
    pub(crate) language: Option<&'a str>,
    pub(crate) wrap: bool,
    pub(crate) line_numbers: bool,
    pub(crate) max_lines: Option<u32>,
    pub(crate) key: Option<String>,
    pub(crate) plugin: &'a str,
}

/// Decoupled `ui.diffView` session render arguments parsed in `plugin_host/native/diff/ui_view.rs`.
pub(crate) struct DiffViewArgs {
    pub(crate) sid: String,
    pub(crate) mode: DiffMode,
    pub(crate) expand: ExpandMode,
    pub(crate) file: Option<String>,
    pub(crate) list: bool,
    pub(crate) title: El,
    pub(crate) is_bundled_review: bool,
}

/// Decoupled `ui.diffView` custom-diff render arguments.
pub(crate) struct CustomDiffViewArgs {
    pub(crate) id: u64,
    pub(crate) plugin: String,
    pub(crate) mode: Option<DiffMode>,
    pub(crate) expand: Option<ExpandMode>,
    pub(crate) file: Option<String>,
}

/// Attaches a plugin `Press` callback to a rendered tree row without pulling `rune_psychoscript` into `workspace_code`.
pub(crate) type TreePickAttach = Rc<dyn Fn(El, String) -> El>;

/// Decoupled `ui.fileTree` render arguments parsed in `plugin_host/native/tree.rs`.
pub(crate) struct FileTreeArgs {
    pub(crate) sid: String,
    pub(crate) narrow: bool,
    pub(crate) width: f32,
    pub(crate) kinds: Rc<HashMap<String, String>>,
    pub(crate) selected: Option<String>,
    pub(crate) highlighted: Option<String>,
    pub(crate) filter: String,
    pub(crate) pick: Option<TreePickAttach>,
}

/// Plain custom-diff file row returned across the split boundary without pulling `opencode_plugin_runtime`.
pub(crate) struct CustomDiffFileRow {
    pub(crate) path: String,
    pub(crate) status: FileStatus,
    pub(crate) additions: usize,
    pub(crate) deletions: usize,
}

/// Per-window loader slot and queued actions stored in [`WORKSPACE_CODE_SPLIT`].
pub(crate) struct WorkspaceCodeSplit {
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    pub(crate) slot: SplitSlot<WorkspaceCodeModule>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    review: review_split::WorkspaceReviewSplit,
    waker: Option<Waker>,
    pending: VecDeque<PendingWorkspaceAction>,
    pending_custom_diffs: PendingCustomDiffStore,
    pending_diff_mode: Option<DiffMode>,
    pending_expand_mode: Option<ExpandMode>,
    needs_full_bump: Cell<bool>,
    failure_toast_shown: bool,
    phase: LoadPhase,
}

impl Default for WorkspaceCodeSplit {
    fn default() -> Self {
        Self {
            slot: slot(load_workspace_code_module),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            review: review_split::WorkspaceReviewSplit::default(),
            waker: None,
            pending: VecDeque::new(),
            pending_custom_diffs: PendingCustomDiffStore::default(),
            pending_diff_mode: None,
            pending_expand_mode: None,
            needs_full_bump: Cell::new(false),
            failure_toast_shown: false,
            phase: LoadPhase::Idle,
        }
    }
}

impl WorkspaceCodeSplit {
    pub(crate) fn set_waker(&mut self, waker: Waker) {
        self.waker = Some(waker.clone());
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        self.review.slot.set_waker(waker.clone());
        self.slot.set_waker(waker);
    }

    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    fn needs_poll(&self) -> bool {
        self.slot.is_loading()
            || self.slot.is_waiting_retry()
            || self.phase.is_requested()
            || (matches!(self.phase, LoadPhase::Idle | LoadPhase::Requested { .. }) && self.slot.value().is_some())
            || self.review.needs_poll()
    }

    fn clear_requested_if_idle(&mut self) {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if self.review.needs_code_chunk() { return; }
        if self.phase.is_requested()
            && self.pending.is_empty()
            && self.pending_custom_diffs.is_empty()
            && !self.slot.is_loading()
        {
            self.phase = LoadPhase::Idle;
        }
    }
}

#[rune::split("workspace_code")]
pub(crate) async fn load_workspace_code_module() -> WorkspaceCodeModule {
    vtable::build()
}

pub(super) fn register_global_hooks() {
    let _ = LINK_TIP_HOOKS.set((files_feat::link_tip::tip, files_feat::link_tip::version));
    let _ = CODE_NODE_TRIM.set(crate::plugin_host::ui::code_node::trim_cache_impl);
    #[cfg(feature = "perf-monitor")]
    let _ = CODE_NODE_BYTES.set(crate::plugin_host::ui::code_node::estimated_bytes_impl);
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
fn eager_module() -> WorkspaceCodeModule {
    static MOD: OnceLock<WorkspaceCodeModule> = OnceLock::new();
    *MOD.get_or_init(vtable::build)
}

/// Synchronously initializes hooks, syntax/feature wakers, and state on native and unsplit `-Dev`.
#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(crate) fn init_eager(s: &mut App, waker: Waker) {
    let m = eager_module();
    (m.init_state)(s, Some(waker.clone()), Vec::new());
    (review_split::eager_module().init_state)(s, Some(waker), None, None);
    s.kernel.slots.get_or_default_mut_untracked(&WORKSPACE_CODE_SPLIT).phase = LoadPhase::Initialized;
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(crate) fn ready_module(s: &App) -> Option<WorkspaceCodeModule> {
    let st = s.kernel.slots.try_untracked(&WORKSPACE_CODE_SPLIT)?;
    (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
pub(crate) fn ready_module(_s: &App) -> Option<WorkspaceCodeModule> {
    Some(eager_module())
}

#[inline]
pub(crate) fn is_failed(s: &App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { let _ = s; return false; }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    s.kernel.slots.try_untracked(&WORKSPACE_CODE_SPLIT).is_some_and(|st| st.phase.is_failed())
}

pub(crate) fn split_needs_poll(s: &App) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { let _ = s; return false; }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    s.kernel.slots.try_untracked(&WORKSPACE_CODE_SPLIT).is_some_and(WorkspaceCodeSplit::needs_poll)
}

#[inline]
pub(crate) fn split_version(s: &App) -> u64 { s.kernel.slots.version(&WORKSPACE_CODE_SPLIT) }

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn drain_with_opt_tx(s: &mut App, tx: Option<&mut Tx>) {
    // Never drain against a disposable `Tx::default()` or deadline/retry wakes are dropped.
    match tx {
        Some(tx) => { let _changed = poll(s, tx); }
        None => wake_app(s),
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn ensure_code_requested(s: &mut App, allow_retry: bool, tx: Option<&mut Tx>) -> bool {
    let st = s.kernel.slots.get_or_default_mut_untracked(&WORKSPACE_CODE_SPLIT);
    let mut changed = false;
    match st.phase {
        LoadPhase::Idle => {
            st.phase = LoadPhase::Requested { retry: false };
            changed = true;
        }
        LoadPhase::Failed { .. } if allow_retry => {
            st.failure_toast_shown = false;
            st.phase = LoadPhase::Requested { retry: true };
            changed = true;
        }
        _ => {}
    }
    if let (LoadPhase::Requested { retry }, Some(tx)) = (st.phase, tx) && !st.slot.is_waiting_retry() {
        if st.slot.is_idle() {
            st.phase = LoadPhase::Requested { retry: false };
            changed |= st.slot.load(tx);
        } else if retry && st.slot.is_failed() {
            st.phase = LoadPhase::Requested { retry: false };
            changed |= st.slot.retry(tx);
        }
    }
    changed
}

fn enqueue(s: &mut App, action: Option<PendingWorkspaceAction>, allow_retry: bool, mut tx: Option<&mut Tx>) {
    let changed = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&WORKSPACE_CODE_SPLIT);
        if st.phase.is_failed() && !allow_retry {
            return;
        }
        if let Some(act) = action { let _ = push_bounded(&mut st.pending, act); }
        let mut changed = false;
        match st.phase {
            LoadPhase::Idle => {
                st.phase = LoadPhase::Requested { retry: false };
                changed = true;
            }
            LoadPhase::Failed { .. } if allow_retry => {
                st.failure_toast_shown = false;
                st.phase = LoadPhase::Requested { retry: true };
                changed = true;
            }
            _ => {}
        }
        if let (LoadPhase::Requested { retry }, Some(tx)) = (st.phase, tx.as_deref_mut()) {
            if st.slot.is_idle() {
                changed |= st.slot.load(tx);
            } else if retry && st.slot.is_failed() {
                st.phase = LoadPhase::Requested { retry: false };
                changed |= st.slot.retry(tx);
            }
        }
        changed
    };
    if changed { s.kernel.slots.touch(&WORKSPACE_CODE_SPLIT); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let settled = s.kernel.slots.try_untracked(&WORKSPACE_CODE_SPLIT)
            .is_some_and(|st| st.slot.value().is_some() || st.slot.is_failed());
        if settled { drain_with_opt_tx(s, tx); } else if changed { wake_app(s); }
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    let _ = tx;
}

pub(crate) fn ensure_loaded(s: &mut App, tx: &mut Tx) {
    if ready_module(s).is_none() { enqueue(s, None, false, Some(tx)); }
}

pub(crate) fn request_load_from_render(s: &App, full_bump: bool) {
    if ready_module(s).is_some() { return; }
    if full_bump && let Some(st) = s.kernel.slots.try_untracked(&WORKSPACE_CODE_SPLIT) {
        st.needs_full_bump.set(true);
    }
    let should = s.kernel.slots.try_untracked(&WORKSPACE_CODE_SPLIT)
        .is_none_or(|st| st.phase == LoadPhase::Idle && st.slot.is_idle());
    if should { s.later(Box::new(|app: &mut App, tx: &mut Tx| ensure_loaded(app, tx))); }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn retry_load(s: &mut App, tx: &mut Tx) {
    enqueue(s, None, true, Some(tx));
}

pub(super) fn clear_requested_if_empty(s: &mut App) {
    if let Some(st) = s.kernel.slots.try_get_mut_untracked(&WORKSPACE_CODE_SPLIT) {
        let was = st.phase;
        st.clear_requested_if_idle();
        if st.phase != was { s.kernel.slots.touch(&WORKSPACE_CODE_SPLIT); }
    }
}

fn retain_pending(s: &mut App, mut keep: impl FnMut(&PendingWorkspaceAction) -> bool) -> bool {
    let changed = s.kernel.slots.try_get_mut_untracked(&WORKSPACE_CODE_SPLIT).is_some_and(|st| {
        let before = st.pending.len();
        st.pending.retain(|a| keep(a));
        let removed = st.pending.len() != before;
        if removed { st.clear_requested_if_idle(); }
        removed
    });
    if changed { s.kernel.slots.touch(&WORKSPACE_CODE_SPLIT); }
    changed
}

pub(crate) fn cancel_foreground_for_navigation(s: &mut App) {
    let _changed = retain_pending(s, |a| !a.is_foreground());
    review_split::cancel_foreground_for_navigation(s);
}

pub(crate) fn cancel_review_opens(s: &mut App) {
    review_split::cancel_review_opens(s);
}

pub(crate) fn cancel_file_opens(s: &mut App, path: Option<&str>) {
    let _changed = retain_pending(s, |a| !a.matches_file_close(path));
}

pub(crate) fn cancel_on_escape(s: &mut App) -> bool {
    if retain_pending(s, |a| !matches!(a, PendingWorkspaceAction::EnterReplyFullscreen { .. })) {
        return true;
    }
    let files = retain_pending(s, |a| !a.is_foreground_open());
    let review = review_split::cancel_foreground_opens(s);
    files || review
}

pub(crate) fn cancel_for_server(s: &mut App, key: &ServerKey) {
    let _changed = retain_pending(s, |a| !a.origin().is_some_and(|o| o.belongs_to_server(key)));
    review_split::cancel_for_server(s, key);
}

pub(crate) fn prune_stale_pending(s: &mut App) {
    let Some(mut pending) = s.kernel.slots.try_get_mut_untracked(&WORKSPACE_CODE_SPLIT).map(|st| std::mem::take(&mut st.pending)) else { return; };
    let before = pending.len();
    pending.retain(|a| a.origin().is_none_or(|o| o.matches_server(s)));
    let removed = pending.len() != before;
    if let Some(st) = s.kernel.slots.try_get_mut_untracked(&WORKSPACE_CODE_SPLIT) {
        st.pending = pending;
        if removed { st.clear_requested_if_idle(); }
    }
    if removed { s.kernel.slots.touch(&WORKSPACE_CODE_SPLIT); }
    review_split::prune_stale_pending(s);
}

/// Polls the split loader, settles permanent failures, initializes slots, and drains valid queued actions.
pub(crate) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { let _ = (s, tx); return false; }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        enum Outcome {
            Pending,
            Failed { stale: bool, show_toast: bool, full_bump: bool },
            Ready {
                became_ready: bool,
                module: WorkspaceCodeModule,
                waker: Option<Waker>,
                pending_custom: Vec<PendingCustomDiff>,
                full_bump: bool,
                actions: Vec<PendingWorkspaceAction>,
            },
        }
        let (changed, outcome) = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&WORKSPACE_CODE_SPLIT);
            let mut changed = false;
            if let LoadPhase::Requested { retry } = st.phase {
                if st.slot.is_idle() {
                    changed |= st.slot.load(tx);
                } else if retry && st.slot.is_failed() {
                    st.phase = LoadPhase::Requested { retry: false };
                    changed |= st.slot.retry(tx);
                }
            }
            changed |= st.slot.poll(tx);
            if let Some(module) = st.slot.value().copied() {
                let became_ready = st.phase != LoadPhase::Initialized;
                if became_ready {
                    st.phase = LoadPhase::Initialized;
                    st.failure_toast_shown = false;
                }
                let mut pending_custom = st.pending_custom_diffs.take_all();
                pending_custom.sort_by_key(|e| e.id);
                let out = Outcome::Ready {
                    became_ready,
                    module,
                    waker: if became_ready { st.waker.clone() } else { None },
                    pending_custom,
                    full_bump: st.needs_full_bump.replace(false),
                    actions: st.pending.drain(..).collect(),
                };
                (changed || became_ready, out)
            } else if let Some(stale) = slot_failed_stale(&st.slot) {
                let had_pending = !st.pending.is_empty() || !st.pending_custom_diffs.is_empty();
                let newly_failed = st.phase != LoadPhase::Failed { stale } || had_pending;
                if !newly_failed {
                    (changed, Outcome::Pending)
                } else {
                    st.phase = LoadPhase::Failed { stale };
                    let dropped: Vec<_> = st.pending.drain(..).collect();
                    st.pending_custom_diffs.mark_all_failed();
                    let had_explicit = dropped.iter().any(PendingWorkspaceAction::is_explicit_user);
                    let show_toast = had_explicit && !st.failure_toast_shown;
                    if show_toast { st.failure_toast_shown = true; }
                    let full_bump = st.needs_full_bump.replace(false);
                    (true, Outcome::Failed { stale, show_toast, full_bump })
                }
            } else {
                st.pending.retain(|a| a.origin().is_none_or(|o| o.token_alive()));
                st.clear_requested_if_idle();
                (changed, Outcome::Pending)
            }
        };
        if changed { s.kernel.slots.touch(&WORKSPACE_CODE_SPLIT); }
        let code_changed = match outcome {
            Outcome::Pending => changed,
            Outcome::Failed { stale, show_toast, full_bump } => {
                if show_toast { toast_load_failure(s, "Files", stale); }
                if full_bump { crate::plugin_host::bump(); } else { crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels); }
                true
            }
            Outcome::Ready { became_ready, module: m, waker, pending_custom, full_bump, actions } => {
                if became_ready {
                    (m.init_state)(s, waker, pending_custom);
                    if full_bump { crate::plugin_host::bump(); } else { crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels); }
                } else if !pending_custom.is_empty() {
                    for item in pending_custom {
                        let (plugin, id, focused) = (item.plugin.clone(), item.id, item.focused_path);
                        let _res = (m.custom_diff_create)(s, item.plugin, item.vm, item.id, item.file_diffs, item.input_bytes);
                        (m.custom_diff_flush)(s);
                        if let Some(path) = focused { (m.custom_diff_focus)(s, &plugin, id, &path); }
                    }
                }
                let drained = !actions.is_empty();
                for action in actions {
                    pending::replay(s, m, action, tx);
                }
                changed || became_ready || drained
            }
        };
        let review_changed = review_split::poll(s, tx);
        code_changed || review_changed
    }
}

pub(crate) fn render_lazy(s: &App, p: &Pal, key: &str, label: &'static str, compact: bool, f: impl FnOnce(WorkspaceCodeModule) -> El) -> El {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { let _ = (s, p, key, label, compact); return f(eager_module()); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let split = s.kernel.slots.get(&WORKSPACE_CODE_SPLIT);
        let initialized = split.phase == LoadPhase::Initialized;
        LazyView::new(&split.slot)
            .region(key.to_owned(), label)
            .placeholder(|| loading_pane(p, key, compact))
            .failed(|err| failed_pane(p, "workspace-code-split", label, err, retry_load))
            .ready(|m| if initialized { f(*m) } else { loading_pane(p, key, compact) })
            .finish()
            .w_full().h_full().grow(1.0).shrink().min_h(0.0)
    }
}

pub(crate) fn prepare_link_tip(s: &App) {
    if let Some(m) = ready_module(s) { (m.link_tip_prepare)(s); return; }
    let sid = opencode_kernel::AppEnv::active_session_id(s);
    let dir = sid.map_or_else(|| s.draft_dir().to_owned(), |id| app_link_directory(s, id));
    let home = FilesHost::home_directory(s);
    BASIC_TIP_SCOPE.with_borrow_mut(|sc| {
        if sc.0 != dir || sc.1 != home.as_ref() {
            sc.0 = dir;
            sc.1 = home.into_owned();
            sc.2 = sc.2.wrapping_add(1);
        }
    });
}

pub(crate) fn link_tip(href: &str) -> Option<String> {
    if let Some((tip, _)) = LINK_TIP_HOOKS.get() { return tip(href, ""); }
    BASIC_TIP_SCOPE.with_borrow(|sc| files_feat::link_tip::label(href, "", &sc.0, &sc.1, None))
}

pub(crate) fn link_tip_version() -> u64 {
    if let Some((_, ver)) = LINK_TIP_HOOKS.get() { return ver(); }
    BASIC_TIP_SCOPE.with_borrow(|sc| sc.2)
}

pub(crate) fn code_node_trim_cache(clear_all: bool) -> bool { CODE_NODE_TRIM.get().is_some_and(|f| f(clear_all)) }
#[cfg(feature = "perf-monitor")]
pub(crate) fn code_node_estimated_bytes() -> usize { CODE_NODE_BYTES.get().map_or(0, |f| f()) }

pub(crate) fn diff_mode(s: &App) -> DiffMode {
    if let Some(m) = ready_review_module(s) { return (m.diff_mode)(s); }
    s.kernel.slots.try_untracked(&WORKSPACE_CODE_SPLIT).and_then(|st| st.pending_diff_mode).unwrap_or(DiffMode::Split)
}

pub(crate) fn set_review_diff_mode(s: &mut App, mode: DiffMode) {
    if let Some(m) = ready_review_module(s) { (m.set_review_diff_mode)(s, mode); return; }
    let st = s.kernel.slots.get_or_default_mut_untracked(&WORKSPACE_CODE_SPLIT);
    if st.pending_diff_mode != Some(mode) {
        st.pending_diff_mode = Some(mode);
        s.kernel.slots.touch(&WORKSPACE_CODE_SPLIT);
    }
}

pub(crate) fn set_review_expand_mode(s: &mut App, mode: ExpandMode) {
    if let Some(m) = ready_review_module(s) { (m.set_review_expand_mode)(s, mode); return; }
    s.kernel.slots.get_or_default_mut_untracked(&WORKSPACE_CODE_SPLIT).pending_expand_mode = Some(mode);
}

/// Pure inline-code path check (matching `code_paths::candidates`) so live replies containing
/// file-path spans request `workspace_code` on demand without waking it for plain chat replies.
pub(crate) fn has_code_path_candidate(body: &str) -> bool {
    if !body.contains('`') { return false; }
    let mut fenced = false;
    for line in body.lines() {
        let lead = line.trim_start();
        if lead.starts_with("```") || lead.starts_with("~~~") { fenced = !fenced; continue; }
        if fenced { continue; }
        let mut parts = line.split('`');
        parts.next();
        while let (Some(code), Some(_)) = (parts.next(), parts.next()) {
            if files_feat::code_paths::reads_as_path(code.trim()) { return true; }
        }
    }
    false
}