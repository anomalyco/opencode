//! Safe function-pointer hook table, load-state tracking, and unloaded placeholders for the
//! `#[rune::split("file_tools")]` WebAssembly chunk (`files`, `files/{render,caches}`, `fallback`,
//! and `script::changes`).
//!
//! Inherits `#![forbid(unsafe_code)]` from `session_view`'s crate root. Installed once from
//! `apps/desktop` via [`DetailsSplitBridge::install_file_tools_hooks`] after `file_tools` loads so
//! unloaded Frame-0 builds retain zero static edges into `files/render.rs`, `files/caches.rs`,
//! `fallback::view_inner`, `fallback::estimated_lines`, `script::changes_inner`, or
//! `diff::parse_patch`.

use std::any::Any;
use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

use opencode_ui::virtual_key::{with_prefixed_key, with_u64_key};
use rune::{El, Tracked, Tx, col, el, row, text};

use super::super::{Call, Ctx, fallback, script, still};
use super::{RADIUS, caches, group_impl, shut_files_impl};
use crate::TimelineHost;
use crate::diagram::DetailsSplitBridge;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::UI;
use crate::turn_diff::TurnDiffFile;

const ROW_H: f32 = 32.0;
const OVERLAP_ROW_H: f32 = 31.0;
const TRIGGER_H: f32 = 28.0;
const LINEAR_PATH_LIMIT: usize = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum FileToolsLoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

type ShutFilesFn = fn(&dyn Any, &Pal, Ctx<'_>, &str, &[TurnDiffFile], usize, bool) -> El;

#[derive(Clone, Copy)]
struct FileToolsHooks {
    group: fn(&dyn Any, &Pal, Ctx<'_>, &[Call<'_>]) -> El,
    shut_files: ShutFilesFn,
    fallback_view: fn(&dyn Any, &Pal, fallback::ViewArgs<'_>) -> El,
    script_changes:
        fn(&dyn Any, &Pal, Ctx<'_>, &[script::ScriptChange<'_>], script::OutputAfter<'_>) -> El,
    counts_cache_bytes: fn() -> usize,
    open_diffs_cache_bytes: fn() -> usize,
    rest_trim: fn(bool),
    forget_sessions: fn(&[String]),
    cached_edit_counts: fn(&Call<'_>, &str) -> Option<(u64, u64)>,
}

struct CardSpec<'a> {
    prefix: &'static str,
    id: &'a str,
    label: &'static str,
    height: f32,
    rows: usize,
    bordered: bool,
}

thread_local! {
    static HOOKS: Cell<Option<FileToolsHooks>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static LOAD_STATE: Cell<FileToolsLoadState> = const { Cell::new(FileToolsLoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<fn(&mut dyn Any)>> = const { Cell::new(None) };
    static HOST_WIRE_RECOVERY: Cell<Option<fn(El, bool) -> El>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
}

fn set_load_state(next: FileToolsLoadState) {
    if LOAD_STATE.replace(next) != next {
        MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
        READY_GEN.with(Tracked::touch);
    }
}

fn wire_recovery_for<S: TimelineHost>(btn: El, stale: bool) -> El {
    btn.on_press(move |s: &mut S, tx: &mut Tx| {
        tx.instant();
        if stale {
            if let Some(reload) = HOST_RELOAD.get() {
                reload(s);
            }
            return;
        }
        request_retry();
    })
}

fn group_hook<S: TimelineHost>(h: &dyn Any, p: &Pal, cx: Ctx<'_>, calls: &[Call<'_>]) -> El {
    h.downcast_ref::<S>().map_or_else(col, |s| group_impl(s, p, cx, calls))
}

fn shut_files_hook<S: TimelineHost>(
    h: &dyn Any,
    p: &Pal,
    cx: Ctx<'_>,
    call_id: &str,
    files: &[TurnDiffFile],
    shown: usize,
    closing: bool,
) -> El {
    h.downcast_ref::<S>()
        .map_or_else(col, |s| shut_files_impl(s, p, cx, call_id, files, shown, closing))
}

fn fallback_view_hook<S: TimelineHost>(h: &dyn Any, p: &Pal, args: fallback::ViewArgs<'_>) -> El {
    h.downcast_ref::<S>().map_or_else(col, |s| fallback::view_impl(s, p, args))
}

fn script_changes_hook<S: TimelineHost>(
    h: &dyn Any,
    p: &Pal,
    cx: Ctx<'_>,
    list: &[script::ScriptChange<'_>],
    output: script::OutputAfter<'_>,
) -> El {
    h.downcast_ref::<S>().map_or_else(col, |s| script::changes_impl(s, p, cx, list, output))
}

// Hook-registration and readiness bridge anchored on `DetailsSplitBridge` so `tools::files` stays
// private without touching `tools/mod.rs` or `session-view/src/lib.rs`.
impl DetailsSplitBridge {
    #[doc(hidden)]
    pub fn register_file_tools_host<S: TimelineHost>(wake: fn(), reload: fn(&mut dyn Any)) {
        HOST_WAKE.set(Some(wake));
        HOST_RELOAD.set(Some(reload));
        HOST_WIRE_RECOVERY.set(Some(wire_recovery_for::<S>));
    }

    #[doc(hidden)]
    pub fn set_file_tools_loading() {
        set_load_state(FileToolsLoadState::Loading);
    }

    #[doc(hidden)]
    pub fn set_file_tools_ready() {
        set_load_state(FileToolsLoadState::Ready);
    }

    #[doc(hidden)]
    pub fn set_file_tools_failed(stale: bool) {
        set_load_state(FileToolsLoadState::Failed { stale });
    }

    #[doc(hidden)]
    pub fn has_file_tools_request() -> bool {
        LOAD_REQ.get() || RETRY_REQ.get()
    }

    #[doc(hidden)]
    pub fn take_file_tools_requests() -> (bool, bool) {
        (LOAD_REQ.replace(false), RETRY_REQ.replace(false))
    }

    #[doc(hidden)]
    pub fn has_file_tools_deferred() -> bool {
        DEFERRED_RENDERED.get()
    }

    #[doc(hidden)]
    pub fn take_file_tools_deferred() -> bool {
        DEFERRED_RENDERED.replace(false)
    }

    #[doc(hidden)]
    pub fn install_file_tools_hooks<S: TimelineHost>() -> bool {
        HOOKS.set(Some(FileToolsHooks {
            group: group_hook::<S>,
            shut_files: shut_files_hook::<S>,
            fallback_view: fallback_view_hook::<S>,
            script_changes: script_changes_hook::<S>,
            counts_cache_bytes: caches::counts_cache_bytes,
            open_diffs_cache_bytes: caches::open_diffs_cache_bytes,
            rest_trim: caches::rest_trim,
            forget_sessions: caches::forget_sessions,
            cached_edit_counts: caches::cached_edit_counts,
        }));
        DEFERRED_RENDERED.replace(false)
    }
}

#[inline]
fn subscribe_ready() {
    READY_GEN.with(|cell| Tracked::token(cell).record());
    MEMO_GEN.with(rune::memo::track_generation);
}

fn request_load() {
    if LOAD_STATE.get() == FileToolsLoadState::Idle
        && !LOAD_REQ.replace(true)
        && let Some(wake) = HOST_WAKE.get()
    {
        wake();
    }
}

fn request_retry() {
    if !matches!(LOAD_STATE.get(), FileToolsLoadState::Failed { stale: false }) {
        return;
    }
    RETRY_REQ.set(true);
    LOAD_REQ.set(true);
    set_load_state(FileToolsLoadState::Loading);
    if let Some(wake) = HOST_WAKE.get() {
        wake();
    }
}

fn defer_load() {
    subscribe_ready();
    DEFERRED_RENDERED.set(true);
    request_load();
}

pub(in super::super) fn counts_cache_bytes() -> usize {
    HOOKS.get().map_or(0, |h| (h.counts_cache_bytes)())
}

pub(in super::super) fn open_diffs_cache_bytes() -> usize {
    HOOKS.get().map_or(0, |h| (h.open_diffs_cache_bytes)())
}

pub(in super::super) fn rest_trim(full_rest: bool) {
    if let Some(h) = HOOKS.get() {
        (h.rest_trim)(full_rest);
    }
}

pub(in super::super) fn forget_sessions(session_ids: &[String]) {
    if let Some(h) = HOOKS.get() {
        (h.forget_sessions)(session_ids);
    }
}

pub(super) fn cached_edit_counts(c: &Call<'_>, path: &str) -> Option<(u64, u64)> {
    HOOKS.get().and_then(|h| (h.cached_edit_counts)(c, path))
}

pub(super) fn group<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx<'_>, calls: &[Call<'_>]) -> El {
    if let Some(h) = HOOKS.get() {
        return (h.group)(s, p, cx, calls);
    }
    let Some(first) = calls.first() else { return col() };
    let rows = count_call_rows(calls);
    let label = group_label(first.name);
    let height = if rows == 0 { TRIGGER_H } else { stacked_height(rows) };
    defer_load();
    unloaded_card(
        p,
        CardSpec {
            prefix: "ft-grp-",
            id: first.id,
            label,
            height,
            rows: rows.max(1),
            bordered: rows > 0,
        },
    )
}

pub(super) fn shut_files<S: TimelineHost>(
    s: &S,
    p: &Pal,
    cx: Ctx<'_>,
    call_id: &str,
    files: &[TurnDiffFile],
    shown: usize,
    closing: bool,
) -> El {
    if let Some(h) = HOOKS.get() {
        return (h.shut_files)(s, p, cx, call_id, files, shown, closing);
    }
    let count = count_turn_diff_rows(files);
    if count == 0 {
        return col();
    }
    let rows = if closing { count.min(shown).max(1) } else { count };
    defer_load();
    unloaded_card(
        p,
        CardSpec {
            prefix: "ft-shut-",
            id: call_id,
            label: opencode_i18n::t!("ui.tool.patch"),
            height: stacked_height(rows),
            rows,
            bordered: true,
        },
    )
}

pub(in super::super) fn fallback_view<S: TimelineHost>(
    s: &S,
    p: &Pal,
    args: fallback::ViewArgs<'_>,
) -> El {
    if let Some(h) = HOOKS.get() {
        return (h.fallback_view)(s, p, args);
    }
    let bottom_r = args.bottom_r;
    let scope = args.gap.1;
    defer_load();
    let state = LOAD_STATE.get();
    let inputs = (
        p.theme,
        p.generation,
        p.dark,
        opencode_i18n::locale().id(),
        opencode_i18n::direction() as u8,
        bottom_r.to_bits(),
        state,
    );
    let inner = with_u64_key("ft-fb-", scope, |key| {
        rune::region_with(key, inputs, || {
            subscribe_ready();
            unloaded_fallback_face(p, bottom_r, state)
        })
    });
    col().key("fallback-loading").w_full().child(inner)
}

pub(in super::super) fn script_changes<S: TimelineHost>(
    s: &S,
    p: &Pal,
    cx: Ctx<'_>,
    list: &[script::ScriptChange<'_>],
    output: script::OutputAfter<'_>,
) -> El {
    if let Some(h) = HOOKS.get() {
        return (h.script_changes)(s, p, cx, list, output);
    }
    let Some(&(msg, script_id, index, ..)) = list.first() else {
        return col().key("script-changes").w_full();
    };
    let (rows, height) = estimate_script_placeholder(s, cx.session, list, &output);
    let key_id = script::change_id(msg, script_id, index);
    defer_load();
    let card = unloaded_card(
        p,
        CardSpec {
            prefix: "ft-sc-",
            id: &key_id,
            label: opencode_i18n::t!("ui.tool.patch"),
            height,
            rows,
            bordered: true,
        },
    );
    col().key("script-changes").w_full().child(card)
}

fn group_label(name: &str) -> &'static str {
    match name {
        "edit" | "multiedit" => opencode_i18n::t!("ui.messagePart.title.edit"),
        "write" => opencode_i18n::t!("ui.messagePart.title.write"),
        _ => opencode_i18n::t!("ui.tool.patch"),
    }
}

fn stacked_height(rows: usize) -> f32 {
    if rows == 0 {
        return 0.0;
    }
    ROW_H + rows.saturating_sub(1) as f32 * OVERLAP_ROW_H
}

fn push_unique<'a>(seen: &mut Vec<&'a str>, set: &mut Option<HashSet<&'a str>>, path: &'a str) {
    if let Some(map) = set.as_mut() {
        map.insert(path);
        return;
    }
    if seen.contains(&path) {
        return;
    }
    seen.push(path);
    if seen.len() > LINEAR_PATH_LIMIT {
        *set = Some(seen.drain(..).collect());
    }
}

fn unique_len(seen: &[&str], set: &Option<HashSet<&str>>) -> usize {
    set.as_ref().map_or(seen.len(), HashSet::len)
}

fn count_call_rows(calls: &[Call<'_>]) -> usize {
    let mut seen = Vec::new();
    let mut set = None;
    for c in calls {
        let sum = c.summary();
        if sum.files_len().is_some_and(|n| n > 0) {
            for f in sum.files() {
                if f.patch_card {
                    let path: &str = &f.file;
                    push_unique(&mut seen, &mut set, path);
                }
            }
            continue;
        }
        if sum.input.input_draws_card && let Some(path) = sum.input.path() {
            push_unique(&mut seen, &mut set, path);
        }
    }
    unique_len(&seen, &set)
}

fn count_turn_diff_rows(files: &[TurnDiffFile]) -> usize {
    let mut seen = Vec::new();
    let mut set = None;
    for f in files {
        if f.is_changed() && let Some(path) = f.file.as_deref() {
            push_unique(&mut seen, &mut set, path);
        }
    }
    unique_len(&seen, &set)
}

fn estimate_script_placeholder<S: TimelineHost>(
    s: &S,
    session: &str,
    list: &[script::ScriptChange<'_>],
    output: &script::OutputAfter<'_>,
) -> (usize, f32) {
    const OUTPUT_ROW_H: f32 = 20.0;
    let out_gap = crate::timeline::rhythm::M - 2.0;
    let mut total_rows = 0usize;
    let mut total_h = 0.0f32;
    let mut key_buf = String::new();
    let mut has_above = false;
    for block in script::blocks_by(list, output.has_any, output.contains) {
        let end = block.end;
        let mut seen = Vec::new();
        let mut set = None;
        let mut count_rows = 0usize;
        for &(msg, _, _, file, _) in &list[block] {
            if script::is_expandable(s, session, msg, file) {
                let path: &str = &file.file;
                push_unique(&mut seen, &mut set, path);
            } else {
                count_rows += 1;
            }
        }
        let block_rows = unique_len(&seen, &set).saturating_add(count_rows).max(1);
        total_rows = total_rows.saturating_add(block_rows);
        if has_above {
            total_h += script::CARD_GAP;
        }
        total_h += stacked_height(block_rows);
        has_above = true;
        if output.has_any {
            let (m, sc, idx, ..) = list[end - 1];
            if (output.contains)(script::format_change_key(&mut key_buf, m, sc, idx)) {
                total_h += out_gap + OUTPUT_ROW_H;
            }
        }
    }
    (total_rows.max(1), total_h.max(ROW_H))
}

fn recovery_button(p: &Pal, stale: bool) -> El {
    let label = if stale {
        opencode_i18n::t!("rune.plugins.reload")
    } else {
        opencode_i18n::t!("common.retry")
    };
    let btn = row()
        .role("button")
        .label_static(label)
        .h(20.0)
        .px(6.0)
        .center()
        .radius(4.0)
        .hover(p.hover)
        .press(p.pressed)
        .focus_default(p)
        .child(text(label).font(UI).color(p.text));
    match HOST_WIRE_RECOVERY.get() {
        Some(wire) => wire(btn, stale),
        None => btn,
    }
}

fn unloaded_card(p: &Pal, spec: CardSpec<'_>) -> El {
    let state = LOAD_STATE.get();
    let inputs = (
        p.theme,
        p.generation,
        p.dark,
        opencode_i18n::locale().id(),
        opencode_i18n::direction() as u8,
        spec.label,
        spec.height.to_bits(),
        (spec.rows, spec.bordered),
        state,
    );
    let inner = with_prefixed_key(spec.prefix, spec.id, |key| {
        rune::region_with(key, inputs, || {
            subscribe_ready();
            unloaded_card_face(p, spec.label, spec.height, spec.rows, spec.bordered, state)
        })
    });
    still(inner)
}

fn unloaded_card_face(
    p: &Pal,
    label: &'static str,
    height: f32,
    rows: usize,
    bordered: bool,
    state: FileToolsLoadState,
) -> El {
    let head_h = if bordered { ROW_H - 2.0 } else { height };
    let mut head = row()
        .key("hdr")
        .w_full()
        .h(head_h)
        .px(if bordered { 12.0 } else { 0.0 })
        .gap(8.0)
        .center_y()
        .child(text(label).key("title").font(UI).color(p.muted));
    let failed = matches!(state, FileToolsLoadState::Failed { .. });
    head = match state {
        FileToolsLoadState::Failed { stale } => head
            .child(
                text(opencode_i18n::t!("ui.sessionTurn.diffs.failed"))
                    .key("status")
                    .font(UI)
                    .color(p.faint)
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            )
            .child(rune::spacer())
            .child(recovery_button(p, stale).key("action")),
        FileToolsLoadState::Idle | FileToolsLoadState::Loading | FileToolsLoadState::Ready => head
            .child(text(opencode_i18n::t!("common.loading")).key("status").font(UI).color(p.faint)),
    };
    if !bordered {
        return head;
    }
    let min_h = if failed { ROW_H } else { height.max(ROW_H) };
    let mut card = col()
        .w_full()
        .min_h(min_h)
        .radius(RADIUS)
        .fill(p.bg_base)
        .border(1.0, p.border)
        .border_layout()
        .child(head);
    if !failed && rows > 1 {
        const BARS: [(&str, f32); 4] = [
            ("sk-0", 180.0),
            ("sk-1", 240.0),
            ("sk-2", 140.0),
            ("sk-3", 210.0),
        ];
        let bar_color = p.text.alpha(if p.dark { 0.058 } else { 0.065 });
        for &(key, w) in BARS.iter().take(rows.saturating_sub(1)) {
            card = card.child(
                row()
                    .key(key)
                    .w_full()
                    .h(OVERLAP_ROW_H)
                    .px(12.0)
                    .center_y()
                    .child(el().w(w).shrink().min_w(0.0).h(10.0).radius(4.0).fill(bar_color)),
            );
        }
    }
    card
}

fn unloaded_fallback_face(p: &Pal, bottom_r: f32, state: FileToolsLoadState) -> El {
    let mut bar = row()
        .w_full()
        .min_h(ROW_H)
        .px(12.0)
        .py(6.0)
        .gap(12.0)
        .center_y()
        .fill(p.code_bg);
    bar = match state {
        FileToolsLoadState::Failed { stale } => bar
            .child(
                text(opencode_i18n::t!("ui.sessionTurn.diffs.failed"))
                    .key("msg")
                    .font(UI.lh(19.5))
                    .color(p.muted)
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            )
            .child(rune::spacer())
            .child(recovery_button(p, stale).key("action")),
        FileToolsLoadState::Idle | FileToolsLoadState::Loading | FileToolsLoadState::Ready => bar
            .child(
                text(opencode_i18n::t!("rune.file.loading"))
                    .key("msg")
                    .font(UI.lh(19.5))
                    .color(p.muted)
                    .shrink()
                    .min_w(0.0),
            ),
    };
    if bottom_r > 0.0 {
        return bar.corners([0.0, 0.0, bottom_r, bottom_r]);
    }
    bar
}
