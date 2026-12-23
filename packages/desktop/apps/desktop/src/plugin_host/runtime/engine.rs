//! Lazy WebAssembly code-splitting boundary (`#[rune::split("psychoscript")]`) for the live
//! PsychoScript VM, host services, UI surfaces, overlays, and GC runtime.
//!
//! Frame-0 dormancy (`sources`, `dormant`, `first_screen`, `boot`), `psbc_web` fetch/pending
//! queues, `bridge::{commands::all, command_flags, contrib}`, `stores`, and `scopes` stay in
//! `main.wasm`. On native desktop and unsplit `-Dev` web builds, [`SplitSlot::load`] resolves
//! synchronously in zero frames.

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod theme_icons;

use std::any::Any;
use std::cell::Cell;
#[cfg(feature = "perf-monitor")]
use std::collections::HashSet;
use std::sync::Arc;

use opencode_kernel::Slot;
use opencode_kit::client_mcp::McpCall;
use opencode_plugin_runtime::machines::LiveVm;
use rune::lazy::LazyError;
use rune::split::{SplitError, SplitSlot, slot};
use rune::{Cx, El, KeyEvent, Tx, Waker};
#[cfg(feature = "perf-monitor")]
use rune_psychoscript::AllocatedBytes;
use rune_psychoscript::{Compiled, Data, JsFn, Metrics, Script, ScriptError};

use super::lifecycle::{self, start};
use super::{app_half, memory, poll_state, sources};
use crate::App;
use crate::palette::Pal;
use crate::plugin_host::{commands, console, requests, server_sources, services, ui};

/// Type-erased `rune_psychoscript::Compiled` handle so `Plugin` and `AppHalf` drop glue in
/// `main.wasm` never references `CompiledModule`, `regress`, or `num_bigint`.
pub(crate) type ErasedCompiled = Arc<dyn Any + Send + Sync>;

/// Wrapper keeping `Script`'s `LiveVm` vtable and `Drop` glue strictly inside the `psychoscript`
/// split chunk (never constructed or coerced in `main.wasm`).
struct ScriptVm(Script);

impl LiveVm for ScriptVm {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn vm_id(&self) -> Option<u64> {
        self.0.vm_id()
    }

    fn version(&self) -> u64 {
        self.0.version()
    }

    fn next_deadline(&self) -> Option<f64> {
        self.0.next_deadline()
    }

    fn is_entered(&self) -> bool {
        self.0.is_entered()
    }

    fn memory(&self) -> usize {
        self.0.memory()
    }

    fn metrics(&self) -> Metrics {
        self.0.metrics()
    }

    fn error(&self) -> Option<ScriptError> {
        self.0.error()
    }
}

/// Boxes a live [`Script`] behind [`LiveVm`]; call only from inside the `psychoscript` chunk.
pub(crate) fn box_script(script: Script) -> Box<dyn LiveVm> {
    Box::new(ScriptVm(script))
}

/// Downcasts a [`LiveVm`] back to its concrete [`Script`]; call only inside `psychoscript`.
#[inline]
pub(crate) fn as_script(vm: &dyn LiveVm) -> Option<&Script> {
    vm.as_any().downcast_ref::<ScriptVm>().map(|w| &w.0)
}

/// Erases a [`Compiled`] bundle behind [`ErasedCompiled`].
#[inline]
pub(crate) fn box_compiled(compiled: Compiled) -> ErasedCompiled {
    Arc::new(compiled)
}

/// Clones the underlying [`Compiled`] bundle out of an [`ErasedCompiled`].
#[inline]
pub(crate) fn clone_compiled(erased: &ErasedCompiled) -> Option<Compiled> {
    erased.downcast_ref::<Compiled>().cloned()
}

/// Per-frame snapshot passed across the `psychoscript` vtable into `lifecycle::poll_window_vms`.
pub(crate) struct PollVmsArgs {
    pub(crate) now: f64,
    pub(crate) fresh: bool,
    pub(crate) transcript_fresh: bool,
    pub(crate) pre_loop_dirty: bool,
    pub(crate) entry_wake_seq: u64,
    pub(crate) entry_store_gen: u64,
    pub(crate) loop_entry_epoch: u64,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) proc_limit: Option<usize>,
    pub(crate) events: Vec<(String, String, Arc<serde_json::Value>)>,
    pub(crate) video_changes: Vec<(String, u32)>,
    pub(crate) audio_levels: Vec<opencode_plugin_runtime::audio::CaptureLevel>,
    pub(crate) embed_messages: Vec<(std::rc::Rc<str>, Option<u64>, String, Data)>,
}

/// Explicit coordination phase for loading the lazy `psychoscript` Wasm chunk.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum EnginePhase {
    #[default]
    Idle,
    Requested,
    Ready,
    Failed,
}

/// Per-window loader slot for the `psychoscript` Wasm chunk (`0` new `App` fields).
pub(crate) struct EngineSplit {
    pub(crate) slot: SplitSlot<PsychoscriptEngine>,
    phase: EnginePhase,
    /// Pending Plugin Inspector modal deferred until the `psychoscript` chunk finishes loading.
    pending_inspector: Option<String>,
    /// Whether the current load/retry attempt includes an explicit user activation.
    #[cfg(target_arch = "wasm32")]
    explicit_request: bool,
}

impl Default for EngineSplit {
    fn default() -> Self {
        #[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
        opencode_plugin_runtime::icons::register_theme_icon_lookup(
            opencode_plugin_runtime::icons::lookup_all_theme_icons,
        );
        Self {
            slot: slot(load_psychoscript_engine),
            phase: EnginePhase::Idle,
            pending_inspector: None,
            #[cfg(target_arch = "wasm32")]
            explicit_request: false,
        }
    }
}

impl EngineSplit {
    pub(crate) fn set_waker(&mut self, waker: Waker) {
        self.slot.set_waker(waker);
    }

    fn needs_poll(&self) -> bool {
        self.phase == EnginePhase::Requested
            || self.pending_inspector.is_some()
            || (!self.slot.is_idle() && self.slot.value().is_none() && !self.slot.is_failed())
    }
}

/// Per-window kernel slot storing [`EngineSplit`] (`0` new `App` fields).
pub(crate) static PSYCHOSCRIPT_ENGINE: Slot<EngineSplit> = Slot::new_untracked_mut();

thread_local! {
    /// Cached `Copy` vtable once the `psychoscript` chunk has loaded in any window on this UI
    /// thread, so `&App`-free entrypoints (`app_half::stop`, `menubar_items_in(None)`) avoid
    /// re-fetching or referencing live VM symbols.
    static READY_ENGINE: Cell<Option<PsychoscriptEngine>> = const { Cell::new(None) };
}

pub(crate) type CachedPillLookupFn = fn(
    &App,
    &crate::plugin_host::Plugin,
    &dyn LiveVm,
    ui::slots::pills::ComposerPillKey<'_>,
    &mut dyn FnMut() -> Option<JsFn>,
    &mut dyn FnMut(u64, &ui::slots::CachedPillView),
);

pub(crate) type CodeBlockFn =
    fn(&App, &Pal, usize, &str, &JsFn, ui::surfaces::CodeBlockInput<'_>, El) -> Option<El>;

pub(crate) type MarkdownCodeBlockFn = fn(
    &App,
    Option<&str>,
    &Pal,
    &[ui::surfaces::CodeBlockCandidate],
    ui::surfaces::CodeBlockInput<'_>,
) -> Option<El>;

/// `Copy` vtable of plain function pointers returned across `#[rune::split("psychoscript")]`.
#[derive(Clone, Copy)]
pub(crate) struct PsychoscriptEngine {
    pub(crate) start_loaded: fn(&mut App, usize),
    pub(crate) start_app_half: fn(&mut App, &str) -> bool,
    pub(crate) start_deferred_app_half: fn(&App, &sources::Found, &str),
    pub(crate) stop_vm: fn(&mut App, usize, Box<dyn LiveVm>, bool),
    pub(crate) reload_plugin: fn(&mut App, usize, Option<Box<dyn Any>>),
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) dispose_window_vm: fn(&mut App, usize, opencode_plugin_spec::DisposeReason),
    pub(crate) stop_app_half: fn(&str),
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) app_half_before_quit: fn(Option<&App>),
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) app_half_finish_quit: fn(),
    pub(crate) poll_app_half: fn(&App, f64, &mut Tx) -> bool,
    pub(crate) poll_window_vms: fn(&mut App, PollVmsArgs, &mut Tx) -> bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) poll_watcher: fn(&mut App) -> bool,
    pub(crate) carry_out_requests: fn(&mut App, &mut Tx, Option<usize>),
    pub(crate) fire_named: fn(&App, usize, &str, Data) -> bool,
    pub(crate) sync_editor_watches: fn(&App, usize, usize),
    pub(crate) eval_fn: fn(&dyn LiveVm, &JsFn, &[Data]) -> Option<Data>,
    pub(crate) eval_composer_pill: fn(&dyn LiveVm, &JsFn, &str, &str, bool) -> Option<(opencode_plugin_spec::ComposerPillView, Vec<Option<JsFn>>)>,
    pub(crate) spawn_fn: fn(&dyn LiveVm, &JsFn, &[Data], Option<&mut Tx>),
    pub(crate) run_command_fn: fn(&mut App, usize, &JsFn, Option<&str>, &mut Tx) -> bool,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) message_menu_items: fn(&App, &str, &str, &str, &str) -> Vec<commands::menus::MessageMenuItem>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) run_message_menu_item: fn(&mut App, &str, &str, &str, &str, &str, &mut Tx) -> bool,
    pub(crate) run_mcp_call: fn(&mut App, usize, &JsFn, McpCall, &str, &str, &mut Tx),
    pub(crate) run_server_source:
        fn(&dyn LiveVm, &JsFn, &str, Option<server_sources::Settle>, &mut Tx),
    pub(crate) render_opt_lazy:
        fn(&App, &Pal, usize, &str, &JsFn, u64, &mut dyn FnMut() -> Data) -> Option<El>,
    pub(crate) live_titlebar_pills: fn(&App, &Pal, bool, bool, &mut Vec<El>),
    pub(crate) live_composer_pills: fn(&App, &Pal, &str) -> Vec<El>,
    pub(crate) reconcile_pill_menu: fn(&mut App, &mut Tx) -> bool,
    pub(crate) with_cached_composer_pill: CachedPillLookupFn,
    pub(crate) code_block_in: CodeBlockFn,
    pub(crate) markdown_code_block_in: MarkdownCodeBlockFn,
    pub(crate) window_overlay_slots: fn(&App, &Pal, [f32; 2]) -> Vec<El>,
    pub(crate) popover_view: fn(&App, &Pal) -> Vec<El>,
    pub(crate) dialog_view_in: fn(&App, &Pal, &Cx<App>, opencode_plugin_spec::DialogLayer) -> Vec<El>,
    pub(crate) tooltip_overlay: fn(&App, &Pal) -> Vec<El>,
    pub(crate) tooltip_on_key: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    pub(crate) tooltip_poll: fn(&mut App, &mut Tx) -> bool,
    pub(crate) dnd_overlay: fn(&App, &Pal) -> Vec<El>,
    pub(crate) dnd_on_key: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    pub(crate) dnd_clear_plugin: fn(&mut App, &str),
    pub(crate) frame_layout_poll: fn(&mut App, &mut Tx) -> bool,
    pub(crate) frame_layout_clear_plugin: fn(&App, &str),
    pub(crate) split_pane_dep_version: fn(&App, &str) -> u64,
    pub(crate) split_pane_clear_plugin: fn(&mut App, &str),
    pub(crate) trim_code_node_cache: fn(bool) -> bool,
    pub(crate) console_eval: fn(&App, &str, &str) -> Result<String, String>,
    pub(crate) i18n_clear_vm: fn(&dyn LiveVm),
    pub(crate) collect_garbage: fn(&App),
    pub(crate) collect_garbage_sweep: fn(&mut App, bool, bool) -> bool,
    pub(crate) reset_gc_cursor: fn(&mut App),
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) dormant_note_started: fn(&mut App, usize),
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) dormant_save: fn(&mut App),
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) dormant_sleep_recorded: fn(&mut App, &str) -> bool,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) dormant_sleep_unused: fn(&mut App),
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) dormant_poll_active_sleep: fn(&mut App, &Tx) -> bool,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) dormant_build_started_record:
        fn(&App, usize) -> Option<(String, opencode_plugin_runtime::dormant::Record)>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) dormant_write_records: fn(String, bool),
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) dormant_merge_fresh_records: fn(&mut App),
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) dormant_window_contract_busy: fn(&App, usize, &str) -> bool,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) dormant_mcp_tools_busy: fn(&App, usize) -> bool,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) dormant_has_visible_titlebar_item: fn(&App, usize, &str) -> bool,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) dormant_has_visible_composer_pill:
        fn(&App, usize, &str, &str, &opencode_plugin_runtime::dormant::Record) -> bool,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) dormant_app_half_entries:
        fn(&App, &str) -> Vec<opencode_feature_plugin_dormancy::dormant::host::AppHalfFlags>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) dormant_evict_app_half_compiled: fn(&dyn Fn(&str) -> bool) -> usize,
    #[cfg(feature = "perf-monitor")]
    pub(crate) breakdown_vm_bytes: fn(&dyn LiveVm, &mut HashSet<usize>) -> (AllocatedBytes, usize, usize),
    #[cfg(feature = "perf-monitor")]
    pub(crate) boot_image_bytes: fn(&mut HashSet<usize>) -> usize,
    #[cfg(feature = "perf-monitor")]
    pub(crate) compiled_chunks_bytes: fn(&mut HashSet<usize>) -> usize,
    #[cfg(feature = "perf-monitor")]
    pub(crate) key_pool_bytes: fn() -> usize,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) aux_sync_renders: fn(&mut App, &mut Tx) -> bool,
}

#[rune::split("psychoscript")]
pub(crate) async fn load_psychoscript_engine() -> PsychoscriptEngine {
    PsychoscriptEngine {
        start_loaded: start::start_loaded_impl,
        start_app_half: start::start_app_half_impl,
        start_deferred_app_half: start::start_deferred_app_half_impl,
        stop_vm: lifecycle::stop_impl,
        reload_plugin: reload_plugin_impl,
        #[cfg(not(target_arch = "wasm32"))]
        dispose_window_vm: lifecycle::dispose_window_vm_impl,
        stop_app_half: app_half::stop_impl,
        #[cfg(not(target_arch = "wasm32"))]
        app_half_before_quit: app_half::before_quit_impl,
        #[cfg(not(target_arch = "wasm32"))]
        app_half_finish_quit: || app_half::finish_quit_impl(None),
        poll_app_half: app_half::poll_impl,
        poll_window_vms: lifecycle::poll_window_vms_impl,
        #[cfg(not(target_arch = "wasm32"))]
        poll_watcher: lifecycle::poll_watcher_impl,
        carry_out_requests: requests::carry_out_bounded_impl,
        fire_named: lifecycle::fire_named_impl,
        sync_editor_watches: |app, i, index| {
            if let Some(p) = app.plugins.list.get(i) {
                services::sync_editor_watches(app, p, index);
            }
        },
        eval_fn: |vm, f, args| as_script(vm).and_then(|s| s.eval_fn(f, args).ok()),
        eval_composer_pill: ui::overlays::eval_composer_pill_impl,
        spawn_fn: |vm, f, args, tx| {
            if let Some(s) = as_script(vm) {
                let _ = s.spawn_fn(f, args, tx);
            }
        },
        run_command_fn: commands::run_fn_impl,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        message_menu_items: commands::menus::message_menu_items_impl,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        run_message_menu_item: commands::menus::run_message_menu_item_impl,
        run_mcp_call: commands::run_mcp_call_impl,
        run_server_source: server_sources::run_impl,
        render_opt_lazy: ui::surfaces::render_opt_lazy_impl,
        live_titlebar_pills: ui::slots::pills::live_titlebar_pills_impl,
        live_composer_pills: ui::slots::pills::live_composer_pills_impl,
        reconcile_pill_menu: ui::slots::pills::reconcile_pill_menu_impl,
        with_cached_composer_pill: ui::slots::pills::with_cached_composer_pill_impl,
        code_block_in: ui::surfaces::code_block_impl,
        markdown_code_block_in: ui::surfaces::markdown_code_block_impl,
        window_overlay_slots: ui::slots::window_overlay_slots_impl,
        popover_view: ui::overlays::popover_view_impl,
        dialog_view_in: ui::overlays::dialog_view_in_impl,
        tooltip_overlay: ui::tooltip::overlay_impl,
        tooltip_on_key: ui::tooltip::on_key_impl,
        tooltip_poll: ui::tooltip::poll_impl,
        dnd_overlay: ui::dnd::overlay_impl,
        dnd_on_key: ui::dnd::on_key_impl,
        dnd_clear_plugin: ui::dnd::clear_plugin,
        frame_layout_poll: ui::frame_layout::poll_impl,
        frame_layout_clear_plugin: ui::frame_layout::clear_plugin,
        split_pane_dep_version: ui::split_pane::dep_version_impl,
        split_pane_clear_plugin: ui::split_pane::clear_plugin,
        trim_code_node_cache: ui::code_node::trim_cache,
        console_eval: console::eval_impl,
        i18n_clear_vm: |vm| {
            if let Some(s) = as_script(vm) {
                opencode_plugin_runtime::i18n::clear_vm(s);
            }
        },
        collect_garbage: memory::collect_garbage_impl,
        collect_garbage_sweep: memory::collect_garbage_sweep_impl,
        reset_gc_cursor: memory::reset_gc_cursor_impl,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        dormant_note_started: super::dormant::note_started_impl,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        dormant_save: super::dormant::save_impl,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        dormant_sleep_recorded: super::dormant_sweep::sleep_recorded_impl,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        dormant_sleep_unused: super::dormant_sweep::sleep_unused_impl,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        dormant_poll_active_sleep: super::dormant_sweep::poll_active_sleep_impl,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        dormant_build_started_record: super::dormant::build_started_record,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        dormant_write_records: super::dormant::write_records,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        dormant_merge_fresh_records: super::boot::merge_fresh_dormant_records,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        dormant_window_contract_busy: super::dormant::window_contract_busy,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        dormant_mcp_tools_busy: super::dormant::mcp_tools_busy_at,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        dormant_has_visible_titlebar_item: super::dormant::has_visible_titlebar_item,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        dormant_has_visible_composer_pill: super::event_wakes::has_visible_composer_pill,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        dormant_app_half_entries: super::dormant::app_half_entries,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        dormant_evict_app_half_compiled: super::dormant::evict_app_half_compiled,
        #[cfg(feature = "perf-monitor")]
        breakdown_vm_bytes: |vm, seen| {
            let Some(s) = as_script(vm) else {
                return (AllocatedBytes::default(), 0, 0);
            };
            (s.allocated_bytes_dedup(seen), s.host_retained_bytes_dedup(seen), s.completion_usage().bytes)
        },
        #[cfg(feature = "perf-monitor")]
        boot_image_bytes: rune_psychoscript::boot_image_retained_bytes_dedup,
        #[cfg(feature = "perf-monitor")]
        compiled_chunks_bytes: opencode_plugin_runtime::chunk::estimated_bytes_dedup,
        #[cfg(feature = "perf-monitor")]
        key_pool_bytes: rune_psychoscript::key_pool_retained_bytes,
        #[cfg(not(target_arch = "wasm32"))]
        aux_sync_renders: crate::plugin_host::aux_windows::sync_renders,
    }
}

fn reload_plugin_impl(app: &mut App, i: usize, prepared: Option<Box<dyn Any>>) {
    let prep = prepared.and_then(|b| b.downcast::<super::hot::Prepared>().ok()).map(|b| *b);
    lifecycle::reload(app, i, prep);
}

/// Returns the loaded engine vtable for `app` (or any earlier window on this UI thread).
#[inline]
pub(crate) fn ready(app: &App) -> Option<PsychoscriptEngine> {
    app.kernel
        .slots
        .try_untracked(&PSYCHOSCRIPT_ENGINE)
        .and_then(|st| st.slot.value().copied())
        .or_else(ready_any)
}

/// Returns the loaded engine vtable if any window on this UI thread has already loaded it.
#[inline]
pub(crate) fn ready_any() -> Option<PsychoscriptEngine> {
    READY_ENGINE.get()
}

#[inline]
fn engine_needs_poll(app: &App) -> bool {
    app.kernel.slots.try_untracked(&PSYCHOSCRIPT_ENGINE).is_some_and(EngineSplit::needs_poll)
}

/// True when the engine chunk loader or lazy `plugin_prompt` split has an active request or
/// in-flight/retrying download, or a `ui.frame` with `onLayout` was drawn somewhere new.
#[inline]
pub(crate) fn needs_poll(app: &App) -> bool {
    engine_needs_poll(app) || ui::prompt_dialog::needs_poll() || ui::frame_layout::needs_poll(app)
}

/// True while the engine chunk is settled in `EnginePhase::Failed` (automatic background wakes
/// stay suppressed until an explicit user activation transitions it back to `Requested`).
#[inline]
pub(crate) fn is_failed(app: &App) -> bool {
    app.kernel
        .slots
        .try_untracked(&PSYCHOSCRIPT_ENGINE)
        .is_some_and(|st| st.phase == EnginePhase::Failed)
}

/// True when the last engine load failed because a newer build was deployed (`SplitError::Stale`).
#[inline]
pub(crate) fn is_stale(app: &App) -> bool {
    app.kernel
        .slots
        .try_untracked(&PSYCHOSCRIPT_ENGINE)
        .and_then(|st| st.slot.error())
        .is_some_and(|err| matches!(err, LazyError::Load(SplitError::Stale { .. })))
}

/// Marks the active/next unloaded engine fetch as explicitly triggered by the user so permanent
/// failure surfaces one concise status toast (background `PageLater` / hover wakes stay silent).
#[inline]
pub(crate) fn mark_explicit(app: &mut App) {
    #[cfg(target_arch = "wasm32")]
    if ready(app).is_none() {
        app.kernel.slots.get_or_default_mut_untracked(&PSYCHOSCRIPT_ENGINE).explicit_request = true;
    }
    #[cfg(not(target_arch = "wasm32"))]
    let _ = app;
}

/// Defers opening the Plugin Inspector modal for `plugin_id` until the `psychoscript` chunk loads,
/// avoiding an invisible overlay while downloading or after failure.
pub(crate) fn defer_inspector_open(app: &mut App, plugin_id: String, tx: &mut Tx) {
    {
        let st = app.kernel.slots.get_or_default_mut_untracked(&PSYCHOSCRIPT_ENGINE);
        st.pending_inspector = Some(plugin_id);
        #[cfg(target_arch = "wasm32")]
        {
            st.explicit_request = true;
        }
    }
    request_load(app, Some(tx));
}

/// Cancels any deferred Plugin Inspector open (e.g. on Escape or Settings close).
pub(crate) fn cancel_pending_inspector(app: &mut App) -> bool {
    app.kernel
        .slots
        .try_get_mut_untracked(&PSYCHOSCRIPT_ENGINE)
        .is_some_and(|st| st.pending_inspector.take().is_some())
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn wake_app(app: &App) {
    if let Some(waker) = rune::Tracked::untracked(&app.waker).as_ref() {
        waker();
    }
}

fn drain_with_opt_tx(app: &mut App, tx: Option<&mut Tx>) {
    match tx {
        Some(tx) => {
            poll(app, tx);
        }
        None => {
            poll(app, &mut Tx::default());
        }
    }
}

/// Returns the engine immediately when loaded; on native and unsplit `-Dev` web builds resolves
/// synchronously in zero frames (preserving `tx` when supplied).
pub(crate) fn ensure_ready(app: &mut App, tx: Option<&mut Tx>) -> Option<PsychoscriptEngine> {
    if let Some(eng) = ready(app) {
        return Some(eng);
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        request_load(app, tx);
        ready(app)
    }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        let _ = tx;
        None
    }
}

/// Requests loading (or retrying after a failure) of the `psychoscript` split chunk.
pub(crate) fn request_load(app: &mut App, mut tx: Option<&mut Tx>) {
    if ready(app).is_some() {
        return;
    }
    let changed = {
        let st = app.kernel.slots.get_or_default_mut_untracked(&PSYCHOSCRIPT_ENGINE);
        let prev_phase = st.phase;
        st.phase = EnginePhase::Requested;
        let started = match tx.as_deref_mut() {
            Some(tx) if st.slot.is_idle() => st.slot.load(tx),
            Some(tx) if st.slot.is_failed() => st.slot.retry(tx),
            _ => false,
        };
        started || st.phase != prev_phase
    };
    if changed {
        app.kernel.slots.touch(&PSYCHOSCRIPT_ENGINE);
    }
    poll_state::mark_dirty(app);
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    drain_with_opt_tx(app, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if ready(app).is_some() || app.kernel.slots.try_untracked(&PSYCHOSCRIPT_ENGINE).is_some_and(|st| st.slot.is_failed() && st.phase == EnginePhase::Requested && tx.is_some()) {
        drain_with_opt_tx(app, tx);
    } else if changed {
        wake_app(app);
    }
}

#[cfg(target_arch = "wasm32")]
fn format_load_error(err: Option<&LazyError<SplitError>>) -> String {
    match err {
        Some(LazyError::Load(SplitError::Stale { .. })) => {
            "A new version is available. Reload the page to load this plugin.".to_owned()
        }
        Some(LazyError::TimedOut) => "Loading the plugin runtime timed out.".to_owned(),
        Some(other) => format!("Couldn't load the plugin runtime: {other}"),
        None => "Couldn't load the plugin runtime.".to_owned(),
    }
}

/// Polls `PSYCHOSCRIPT_ENGINE`, starting a deferred load/retry with the real `Tx` and notifying
/// `Life::Loading` plugins when the chunk becomes ready or permanently fails.
pub(crate) fn poll(app: &mut App, tx: &mut Tx) -> bool {
    let mut ui_changed = ui::prompt_dialog::poll(app, tx);
    if ui::frame_layout::needs_poll(app) && let Some(eng) = ready(app) {
        ui_changed |= (eng.frame_layout_poll)(app, tx);
    }
    if !engine_needs_poll(app) {
        return ui_changed;
    }
    let settings_open = app.settings_open();
    let (changed, is_ready, became_ready, pending_inspector, failed) = {
        let st = app.kernel.slots.get_or_default_mut_untracked(&PSYCHOSCRIPT_ENGINE);
        let mut changed = false;
        if st.pending_inspector.is_some() && !settings_open {
            st.pending_inspector = None;
            changed = true;
        }
        if st.phase == EnginePhase::Requested {
            if st.slot.is_idle() {
                changed |= st.slot.load(tx);
            } else if st.slot.is_failed() {
                changed |= st.slot.retry(tx);
            }
        }
        changed |= st.slot.poll(tx);
        if let Some(&eng) = st.slot.value() {
            let became_ready = st.phase != EnginePhase::Ready;
            st.phase = EnginePhase::Ready;
            READY_ENGINE.set(Some(eng));
            let pending = st.pending_inspector.take();
            #[cfg(target_arch = "wasm32")]
            {
                st.explicit_request = false;
            }
            (changed, true, became_ready, pending, None)
        } else if st.slot.is_failed() && st.phase != EnginePhase::Failed {
            st.phase = EnginePhase::Failed;
            let had_inspector = st.pending_inspector.take().is_some();
            #[cfg(target_arch = "wasm32")]
            let explicit = std::mem::replace(&mut st.explicit_request, false) || had_inspector;
            #[cfg(target_arch = "wasm32")]
            let stale = matches!(st.slot.error(), Some(LazyError::Load(SplitError::Stale { .. })));
            #[cfg(target_arch = "wasm32")]
            let msg = format_load_error(st.slot.error());
            #[cfg(not(target_arch = "wasm32"))]
            let (explicit, stale, msg) = (had_inspector, false, String::new());
            (changed, false, false, None, Some((msg, stale, explicit)))
        } else {
            (changed, false, false, None, None)
        }
    };
    let opened_inspector = pending_inspector.is_some() && settings_open;
    if changed || became_ready || opened_inspector || failed.is_some() {
        app.kernel.slots.touch(&PSYCHOSCRIPT_ENGINE);
        poll_state::mark_dirty(app);
    }
    if is_ready {
        if became_ready && let Some(waker) = rune::Tracked::untracked(&app.waker).clone() {
            ui::prompt_dialog::setup_waker(app, waker);
        }
        #[cfg(target_arch = "wasm32")]
        if became_ready {
            super::psbc_web::on_engine_ready(app, tx);
            super::boot::resume_page_later(app);
        }
        if let Some(plugin_id) = pending_inspector && settings_open {
            ui::inspector::open_after_engine_ready(app, plugin_id, tx);
        }
    } else if let Some((ref err, stale, explicit)) = failed {
        ui::inspector::dismiss_unloaded(app, tx);
        #[cfg(target_arch = "wasm32")]
        super::psbc_web::on_engine_failed(app, err, stale, explicit, tx);
        #[cfg(not(target_arch = "wasm32"))]
        let _ = (err, stale, explicit);
    }
    ui_changed || changed || became_ready || opened_inspector || failed.is_some()
}

/// Reloads the browser page via the active web-update hook or `window.location.reload()`.
#[cfg(target_arch = "wasm32")]
pub(crate) fn reload_browser_page() -> bool {
    use wasm_bindgen::{JsCast, JsValue};
    let Some(window) = web_sys::window() else { return false };
    let applied = js_sys::Reflect::get(&window, &JsValue::from_str("opencodeApplyWebUpdate"))
        .ok()
        .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
        .and_then(|f| f.call0(&window).ok())
        .and_then(|v| v.as_bool())
        == Some(true);
    if applied {
        return true;
    }
    let Ok(loc) = js_sys::Reflect::get(&window, &JsValue::from_str("location")) else { return false };
    let Ok(reload) = js_sys::Reflect::get(&loc, &JsValue::from_str("reload")) else { return false };
    reload.dyn_into::<js_sys::Function>().is_ok_and(|func| func.call0(&loc).is_ok())
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn reload_browser_page() -> bool {
    false
}