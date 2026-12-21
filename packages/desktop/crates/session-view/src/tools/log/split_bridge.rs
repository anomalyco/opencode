//! Safe function-pointer hook table, load-state tracking, and unloaded placeholders for the
//! `#[rune::split("console_logs")]` WebAssembly chunk (`tools/log.rs`, `tools/console/slot.rs`,
//! `tools/console/open_card.rs`'s expanded/large console cards and `HIGHLIGHT_CACHE`,
//! and `tools/console/shell_notice.rs`'s `event_open` check and `shell_console` view; the small
//! `FINISHED_INDEX` lookup stays eager so `resolve_output`, `finished_stamp`, and `shell_event`
//! status tags remain exact and `O(1)` before load or after failure).
//!
//! Inherits `#![forbid(unsafe_code)]` from `session_view`'s crate root. Installed once from
//! `apps/desktop` via `DetailsSplitBridge::console_logs_install_*` after `console_logs` loads so
//! unloaded Frame-0 builds retain zero static edges into `LOG_CACHE`, `HIGHLIGHT_CACHE`, `LAST_SLOT`, chunk scanning,
//! `tools::plain::linked`, or `timeline::shell_event_row_shape`.

use std::any::{Any, TypeId};
use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use rune::{Color, El, TextStyle, Tracked, Tx, col, el, row, text};

use super::super::console::{
    self, CommandFold, ConsoleFold, OpenConsoleArgs, ScriptConsoleArgs, open_card,
};
use super::super::{Call, Ctx, Display, output_len};
use crate::TimelineHost;
use crate::diagram::DetailsSplitBridge;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{MD, TOOL_CODE, UI, readable};

const MAX_LOG_H: f32 = 240.0;
const SAMPLE_BYTES: usize = 4096;
const DEFAULT_LINE_H: f32 = 20.0;
const SHELL_PAD_Y: f32 = 10.0;
const SHELL_MIN_H: f32 = 40.0;
const MAX_FAILED_SEEN: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum ConsoleLogsLoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

struct LogRowsArgs<'a> {
    raw: &'a str,
    shared: Option<Arc<str>>,
    font: TextStyle,
    ink: Color,
    linked: bool,
    height: f32,
}

#[derive(Clone, Copy)]
struct LogHooks {
    host: TypeId,
    cache_bytes: fn() -> usize,
    rest_trim: fn(bool),
    rows_shared: fn(&Pal, LogRowsArgs<'_>) -> El,
    error: fn(&Pal, &str) -> El,
}

type CopyAction = Rc<dyn Fn(&mut dyn Any) -> Option<String>>;
type OpenCardScriptFn = fn(&dyn Any, &Pal, ScriptConsoleArgs<'_>, CopyAction, CopyAction) -> El;

#[derive(Clone, Copy)]
struct OpenCardHooks {
    host: TypeId,
    highlight_cache_bytes: fn() -> usize,
    rest_trim: fn(bool),
    large_output: fn(&dyn Any, &Pal, Ctx<'_>, &Call<'_>, Display, usize) -> El,
    job_output: fn(&dyn Any, &Pal, Ctx<'_>, &Call<'_>, Display) -> El,
    console: fn(&dyn Any, &Pal, OpenConsoleArgs<'_>) -> El,
    script_console: OpenCardScriptFn,
    output_view: fn(&Pal, &str, &str, &str, bool) -> El,
}

thread_local! {
    static HOOKS: Cell<Option<LogHooks>> = const { Cell::new(None) };
    static OPEN_CARD_HOOKS: Cell<Option<OpenCardHooks>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static LOAD_STATE: Cell<ConsoleLogsLoadState> = const { Cell::new(ConsoleLogsLoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<fn(&mut dyn Any)>> = const { Cell::new(None) };
    static HOST_WIRE_RECOVERY: Cell<Option<fn(El, bool) -> El>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static STALE_TOAST_REQ: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_EVENT_OPEN: Cell<bool> = const { Cell::new(false) };
    static HAS_SEEN: Cell<bool> = const { Cell::new(false) };
    static SEEN_KEYS: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

fn clear_seen() {
    HAS_SEEN.set(false);
    SEEN_KEYS.with(|cell| {
        if let Ok(mut keys) = cell.try_borrow_mut() {
            keys.clear();
            keys.shrink_to_fit();
        }
    });
}

fn set_load_state(next: ConsoleLogsLoadState) {
    if next == ConsoleLogsLoadState::Ready {
        clear_seen();
        STALE_TOAST_REQ.set(false);
    }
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

fn rows_shared_hook<S: TimelineHost>(p: &Pal, a: LogRowsArgs<'_>) -> El {
    super::rows_shared_impl::<S>(p, a.raw, a.shared, a.font, a.ink, a.linked, a.height)
}

fn error_hook<S: TimelineHost>(p: &Pal, raw: &str) -> El {
    super::error_impl::<S>(p, raw)
}

fn wrap_copy<S: TimelineHost>(f: impl Fn(&mut S) -> Option<String> + 'static) -> CopyAction {
    Rc::new(move |host: &mut dyn Any| {
        let s = host.downcast_mut::<S>()?;
        f(s)
    })
}

fn large_output_hook<S: TimelineHost>(
    h: &dyn Any,
    p: &Pal,
    cx: Ctx<'_>,
    c: &Call<'_>,
    d: Display,
    out_len: usize,
) -> El {
    h.downcast_ref::<S>()
        .map_or_else(col, |s| open_card::large_output_shell(s, p, cx, c, d, out_len))
}

fn job_output_hook<S: TimelineHost>(
    h: &dyn Any,
    p: &Pal,
    cx: Ctx<'_>,
    c: &Call<'_>,
    d: Display,
) -> El {
    h.downcast_ref::<S>()
        .map_or_else(col, |s| open_card::job_output(s, p, cx, c, d))
}

fn console_hook<S: TimelineHost>(h: &dyn Any, p: &Pal, args: OpenConsoleArgs<'_>) -> El {
    h.downcast_ref::<S>()
        .map_or_else(col, |s| open_card::open_console(s, p, args))
}

fn script_console_hook<S: TimelineHost>(
    h: &dyn Any,
    p: &Pal,
    args: ScriptConsoleArgs<'_>,
    copy_code: CopyAction,
    copy_result: CopyAction,
) -> El {
    let Some(s) = h.downcast_ref::<S>() else { return col() };
    open_card::script_console(
        s,
        p,
        args,
        move |app: &mut S| copy_code(app),
        move |app: &mut S| copy_result(app),
    )
}

fn output_view_hook<S: TimelineHost>(p: &Pal, session: &str, id: &str, raw: &str, shell: bool) -> El {
    open_card::output_view_opt::<S>(p, session, Some(id), raw, None, shell)
}

// Hook-registration and readiness bridge anchored on `DetailsSplitBridge` so `tools::log`,
// `tools::console`, `shell_notice`, and `slot` stay private without editing `tools/mod.rs` or
// `tools/console.rs`.
impl DetailsSplitBridge {
    #[doc(hidden)]
    pub fn console_logs_register_host<S: TimelineHost>(wake: fn(), reload: fn(&mut dyn Any)) {
        HOST_WAKE.set(Some(wake));
        HOST_RELOAD.set(Some(reload));
        HOST_WIRE_RECOVERY.set(Some(wire_recovery_for::<S>));
    }

    #[doc(hidden)]
    pub fn console_logs_set_loading() {
        set_load_state(ConsoleLogsLoadState::Loading);
    }

    #[doc(hidden)]
    pub fn console_logs_set_ready() {
        set_load_state(ConsoleLogsLoadState::Ready);
    }

    #[doc(hidden)]
    pub fn console_logs_set_failed(stale: bool) {
        set_load_state(ConsoleLogsLoadState::Failed { stale });
    }

    #[doc(hidden)]
    #[inline]
    pub fn console_logs_has_request() -> bool {
        LOAD_REQ.get() || RETRY_REQ.get() || STALE_TOAST_REQ.get()
    }

    #[doc(hidden)]
    pub fn console_logs_take_requests() -> (bool, bool) {
        (LOAD_REQ.replace(false), RETRY_REQ.replace(false))
    }

    #[doc(hidden)]
    #[inline]
    pub fn console_logs_take_stale_toast() -> bool {
        STALE_TOAST_REQ.replace(false)
    }

    #[doc(hidden)]
    #[inline]
    pub fn console_logs_has_deferred() -> bool {
        DEFERRED_RENDERED.get()
    }

    #[doc(hidden)]
    pub fn console_logs_install_log<S: TimelineHost>() -> (bool, bool) {
        clear_seen();
        STALE_TOAST_REQ.set(false);
        HOOKS.set(Some(LogHooks {
            host: TypeId::of::<S>(),
            cache_bytes: super::cache_bytes_impl,
            rest_trim: super::rest_trim_impl,
            rows_shared: rows_shared_hook::<S>,
            error: error_hook::<S>,
        }));
        (DEFERRED_RENDERED.replace(false), DEFERRED_EVENT_OPEN.replace(false))
    }

    #[doc(hidden)]
    pub fn console_logs_install_open_card<S: TimelineHost>() {
        OPEN_CARD_HOOKS.set(Some(OpenCardHooks {
            host: TypeId::of::<S>(),
            highlight_cache_bytes: open_card::highlight_cache_bytes,
            rest_trim: open_card::rest_trim,
            large_output: large_output_hook::<S>,
            job_output: job_output_hook::<S>,
            console: console_hook::<S>,
            script_console: script_console_hook::<S>,
            output_view: output_view_hook::<S>,
        }));
    }
}

#[inline]
fn subscribe_ready() {
    READY_GEN.with(|cell| Tracked::token(cell).record());
    MEMO_GEN.with(rune::memo::track_generation);
}

pub(in crate::tools) fn hash_key(tag: u8, a: &str, b: &str) -> u64 {
    let mut h = DefaultHasher::new();
    tag.hash(&mut h);
    a.hash(&mut h);
    b.hash(&mut h);
    h.finish()
}

#[inline]
pub(in crate::tools) fn has_seen() -> bool {
    HAS_SEEN.get()
}

fn remember_seen(key: u64) -> bool {
    SEEN_KEYS.with(|cell| {
        let Ok(mut keys) = cell.try_borrow_mut() else { return false };
        if keys.contains(&key) || keys.len() >= MAX_FAILED_SEEN {
            return false;
        }
        keys.push(key);
        HAS_SEEN.set(true);
        true
    })
}

pub(in crate::tools) fn forget_seen(key: u64) {
    if !HAS_SEEN.get() {
        return;
    }
    SEEN_KEYS.with(|cell| {
        if let Ok(mut keys) = cell.try_borrow_mut()
            && let Some(pos) = keys.iter().position(|&k| k == key)
        {
            keys.swap_remove(pos);
            if keys.is_empty() {
                HAS_SEEN.set(false);
            }
        }
    });
}

fn wake_host() {
    if let Some(wake) = HOST_WAKE.get() {
        wake();
    }
}

fn request_load_idle() {
    if LOAD_STATE.get() == ConsoleLogsLoadState::Idle && !LOAD_REQ.replace(true) {
        wake_host();
    }
}

pub(in crate::tools) fn request_load_for_key(key: u64) {
    let state = LOAD_STATE.get();
    if state == ConsoleLogsLoadState::Ready {
        return;
    }
    let is_new = remember_seen(key);
    match state {
        ConsoleLogsLoadState::Idle => {
            if !LOAD_REQ.replace(true) {
                wake_host();
            }
        }
        ConsoleLogsLoadState::Failed { stale: false } if is_new => {
            // View-safe retry: leave `LOAD_STATE` / `Tracked` untouched during `view()`;
            // `console_logs_split::poll` transitions to `Loading` and invokes `slot.retry(tx)`.
            let had_retry = RETRY_REQ.replace(true);
            LOAD_REQ.set(true);
            if !had_retry {
                wake_host();
            }
        }
        ConsoleLogsLoadState::Failed { stale: true } if is_new => {
            if !STALE_TOAST_REQ.replace(true) {
                wake_host();
            }
        }
        ConsoleLogsLoadState::Loading
        | ConsoleLogsLoadState::Ready
        | ConsoleLogsLoadState::Failed { .. } => {}
    }
}

fn request_retry() {
    if !matches!(LOAD_STATE.get(), ConsoleLogsLoadState::Failed { stale: false }) {
        return;
    }
    RETRY_REQ.set(true);
    LOAD_REQ.set(true);
    set_load_state(ConsoleLogsLoadState::Loading);
    wake_host();
}

fn defer_load() {
    subscribe_ready();
    DEFERRED_RENDERED.set(true);
    request_load_idle();
}

pub(in crate::tools) fn defer_load_for_key(key: u64) {
    subscribe_ready();
    DEFERRED_RENDERED.set(true);
    request_load_for_key(key);
}

pub(in crate::tools) fn defer_event_open_for_key(key: u64) {
    DEFERRED_EVENT_OPEN.set(true);
    defer_load_for_key(key);
}

#[inline]
pub(super) fn cache_bytes() -> usize {
    HOOKS.get().map_or(0, |h| (h.cache_bytes)())
}

#[inline]
pub(super) fn rest_trim(full_rest: bool) {
    if let Some(h) = HOOKS.get() {
        (h.rest_trim)(full_rest);
    }
}

pub(super) fn rows_shared<S: TimelineHost>(
    p: &Pal,
    raw: &str,
    shared: Option<Arc<str>>,
    font: TextStyle,
    ink: Color,
    linked: bool,
    height: f32,
) -> El {
    if let Some(h) = HOOKS.get()
        && h.host == TypeId::of::<S>()
    {
        let args = LogRowsArgs { raw, shared, font, ink, linked, height };
        return (h.rows_shared)(p, args);
    }
    if raw.strip_suffix('\n').unwrap_or(raw).is_empty() {
        return readable(p, text(String::new()).font(font).color(ink)).w_full().min_h(height);
    }
    let (lines, est_h) = estimate_log_box(raw, height);
    defer_load();
    unloaded_log_box(p, "log-rows", lines, est_h, height)
}

#[inline]
pub(in crate::tools) fn open_card_highlight_cache_bytes() -> usize {
    OPEN_CARD_HOOKS.get().map_or(0, |h| (h.highlight_cache_bytes)())
}

#[inline]
pub(in crate::tools) fn open_card_rest_trim(full_rest: bool) {
    if let Some(h) = OPEN_CARD_HOOKS.get() {
        (h.rest_trim)(full_rest);
    }
}

pub(in crate::tools) fn open_card_large_output<S: TimelineHost>(
    s: &S,
    p: &Pal,
    cx: Ctx<'_>,
    c: &Call<'_>,
    d: Display,
    out_len: usize,
) -> El {
    if let Some(h) = OPEN_CARD_HOOKS.get()
        && h.host == TypeId::of::<S>()
    {
        return (h.large_output)(s, p, cx, c, d, out_len);
    }
    unloaded_shell_body(p, None, None, None, d.open().then(|| hash_key(b'l', cx.session, c.id)))
}

pub(in crate::tools) fn open_card_job_output<S: TimelineHost>(
    s: &S,
    p: &Pal,
    cx: Ctx<'_>,
    c: &Call<'_>,
    d: Display,
) -> El {
    if let Some(h) = OPEN_CARD_HOOKS.get()
        && h.host == TypeId::of::<S>()
    {
        return (h.job_output)(s, p, cx, c, d);
    }
    let stack = if output_len(c) > 0 {
        unloaded_shell_body(p, None, None, None, d.open().then(|| hash_key(b'j', cx.session, c.id)))
    } else {
        col().key("bash-body").w_full()
    };
    console::console_shell(p, stack, ConsoleFold::Job(d), false)
}

pub(in crate::tools) fn open_card_console<S: TimelineHost>(
    s: &S,
    p: &Pal,
    args: OpenConsoleArgs<'_>,
) -> El {
    if let Some(h) = OPEN_CARD_HOOKS.get()
        && h.host == TypeId::of::<S>()
    {
        return (h.console)(s, p, args);
    }
    let (cmd, fold, retry_key) = match args.command {
        Some((cmd, d, _)) => (
            Some(cmd),
            ConsoleFold::Command(CommandFold::new(crate::disclosure::springing(s), s.knobs(), d)),
            d.open().then(|| hash_key(b'l', args.session, args.id)),
        ),
        None => (None, ConsoleFold::Static, None),
    };
    let stack = if cmd.is_some() || !args.out.is_empty() {
        unloaded_shell_body(p, cmd, (!args.out.is_empty()).then_some(args.out), None, retry_key)
    } else {
        col().key("bash-body").w_full()
    };
    console::console_shell(p, stack, fold, false)
}

pub(in crate::tools) fn open_card_script_console<S: TimelineHost>(
    s: &S,
    p: &Pal,
    args: ScriptConsoleArgs<'_>,
    copy_code: impl Fn(&mut S) -> Option<String> + 'static,
    copy_result: impl Fn(&mut S) -> Option<String> + 'static,
) -> El {
    if let Some(h) = OPEN_CARD_HOOKS.get()
        && h.host == TypeId::of::<S>()
    {
        return (h.script_console)(s, p, args, wrap_copy(copy_code), wrap_copy(copy_result));
    }
    let failed = matches!(args.result, Some((_, true)));
    let stack = if args.code.is_some() || args.result.is_some() {
        unloaded_shell_body(p, args.code, args.result.map(|(raw, _)| raw), None, None)
    } else {
        col().key("bash-body").w_full()
    };
    console::console_shell(p, stack, ConsoleFold::Static, failed)
}

pub(in crate::tools) fn open_card_output_view<S: TimelineHost>(
    p: &Pal,
    session: &str,
    id: &str,
    raw: &str,
    shell: bool,
) -> El {
    if let Some(h) = OPEN_CARD_HOOKS.get()
        && h.host == TypeId::of::<S>()
    {
        return (h.output_view)(p, session, id, raw, shell);
    }
    let (font, ink, lh) = if shell { (TOOL_CODE, p.muted, DEFAULT_LINE_H) } else { (MD, p.text, 22.4) };
    if raw.strip_suffix('\n').unwrap_or(raw).is_empty() {
        return readable(p, text(String::new()).font(font).color(ink)).w_full().min_h(lh);
    }
    let (lines, est_h) = estimate_log_box(raw, lh);
    defer_load();
    unloaded_log_box(p, "log-rows", lines, est_h, lh).w_full()
}

pub(super) fn error<S: TimelineHost>(p: &Pal, raw: &str) -> El {
    if let Some(h) = HOOKS.get()
        && h.host == TypeId::of::<S>()
    {
        return (h.error)(p, raw);
    }
    if raw.strip_suffix('\n').unwrap_or(raw).is_empty() {
        return readable(p, text(String::new()).font(TOOL_CODE).color(p.danger))
            .w_full()
            .min_h(DEFAULT_LINE_H);
    }
    let (lines, est_h) = estimate_log_box(raw, DEFAULT_LINE_H);
    defer_load();
    unloaded_log_box(p, "log-error", lines, est_h, DEFAULT_LINE_H).w_full()
}

pub(in crate::tools) fn unloaded_shell_body(
    p: &Pal,
    command: Option<&str>,
    body: Option<&str>,
    empty_label: Option<&str>,
    retry_key: Option<u64>,
) -> El {
    let cmd_h = if command.is_some_and(|c| !c.is_empty()) { SHELL_MIN_H } else { 0.0 };
    let (body_lines, body_h) = match body.filter(|b| !b.is_empty()) {
        Some(raw) => {
            let (lines, h) = estimate_log_box(raw, DEFAULT_LINE_H);
            (lines, 2.0 * SHELL_PAD_Y + h)
        }
        None if empty_label.is_some_and(|n| !n.is_empty()) => (1, SHELL_MIN_H),
        None => (0, 0.0),
    };
    let total_h = (cmd_h + body_h).clamp(SHELL_MIN_H, MAX_LOG_H);
    let lines = (body_lines + usize::from(cmd_h > 0.0)).max(1);
    match retry_key {
        Some(key) => defer_load_for_key(key),
        None => defer_load(),
    }
    let failed = matches!(LOAD_STATE.get(), ConsoleLogsLoadState::Failed { .. });
    let min_h = if failed { SHELL_MIN_H } else { total_h };
    let inner_h = (total_h - 2.0 * SHELL_PAD_Y).max(DEFAULT_LINE_H);
    col()
        .key("bash-body")
        .w_full()
        .min_h(min_h)
        .px(12.0)
        .py(SHELL_PAD_Y)
        .fill(p.layer1)
        .child(unloaded_log_box(p, "shell-loading", lines, inner_h, DEFAULT_LINE_H))
}

fn normalized_line_h(line_h: f32) -> f32 {
    if line_h.is_finite() && line_h > 0.0 {
        line_h.min(MAX_LOG_H)
    } else {
        DEFAULT_LINE_H
    }
}

fn estimate_log_box(raw: &str, line_h: f32) -> (usize, f32) {
    let trimmed = raw.strip_suffix('\n').unwrap_or(raw);
    let sample = &trimmed.as_bytes()[..trimmed.len().min(SAMPLE_BYTES)];
    let lines = sample.iter().filter(|&&b| b == b'\n').take(11).count() + 1;
    let row_h = normalized_line_h(line_h);
    (lines, (lines as f32 * row_h).clamp(row_h, MAX_LOG_H))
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

fn unloaded_log_box(p: &Pal, key: &'static str, lines: usize, est_h: f32, line_h: f32) -> El {
    let row_h = normalized_line_h(line_h);
    let state = LOAD_STATE.get();
    let failed = matches!(state, ConsoleLogsLoadState::Failed { .. });
    let mut head = row().key("hdr").w_full().min_h(row_h).gap(8.0).center_y();
    head = match state {
        ConsoleLogsLoadState::Failed { stale } => head
            .child(
                text(opencode_i18n::t!("ui.toolErrorCard.failed"))
                    .key("status")
                    .font(UI)
                    .color(p.muted)
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            )
            .child(rune::spacer())
            .child(recovery_button(p, stale).key("action")),
        ConsoleLogsLoadState::Idle
        | ConsoleLogsLoadState::Loading
        | ConsoleLogsLoadState::Ready => head.child(
            text(opencode_i18n::t!("common.loading"))
                .key("status")
                .font(UI)
                .color(p.faint),
        ),
    };
    let mut box_el = col().key(key).min_h(if failed { row_h } else { est_h }).child(head);
    if !failed && lines > 1 {
        const BARS: [(&str, f32); 4] = [
            ("sk-0", 180.0),
            ("sk-1", 260.0),
            ("sk-2", 140.0),
            ("sk-3", 220.0),
        ];
        let bar_color = p.text.alpha(if p.dark { 0.058 } else { 0.065 });
        for &(bar_key, w) in BARS.iter().take(lines.saturating_sub(1)) {
            box_el = box_el.child(
                row()
                    .key(bar_key)
                    .w_full()
                    .h(row_h)
                    .center_y()
                    .child(el().w(w).shrink().min_w(0.0).h(10.0).radius(4.0).fill(bar_color)),
            );
        }
    }
    box_el
}
