//! The background shells in the running-work list (`activity-chips.tsx`): each shell's row, and
//! the panel a row opens in place (`session-activity-shell-*`, `activity-chips.css:135-236`).

#[cfg(target_arch = "wasm32")]
use std::any::Any;
use std::any::TypeId;
use std::cell::Cell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::rc::Rc;

use rune::{Color, El, Key, KeyEvent, Tx, col, icon, row, text, text_static};
use rune_knobs::Knobs;
use rune_theme_opencode::icons as ic;
use session_view::focus::FocusExt;
use session_view::palette::{Elevate as _, Pal, kit};
use session_view::style::UI;
use session_view::virtual_key::{with_prefixed_key, with_stack_key_parts};

use super::tail;
use super::{Shell, core_ops, dispatch_impl};
use crate::activity::{End, EndStatus, Event, Kind, Phase, ScriptEnd, ScriptEndStatus, ScriptPhase};
use crate::jobs::{Media, MediaKind, Script};
use crate::panel::NestRow;
use crate::{ELAPSED, PANEL_PAD, PANEL_RADIUS, ROW_RADIUS, SubagentsHost, elapsed, panel_clock, panel_row, panel_width, run_time};

/// The command in a row and the shell detail panel: the code face at 13/20 (`session-activity-shell-command`).
pub const COMMAND: rune::TextStyle = session_view::style::TOOL_CODE.lh(20.0);
const MAX_H: f32 = 320.0;
const CODE_INSET: f32 = 10.0;
const OUTPUT_PAD: f32 = 8.0;

/// The Stop pill's word: 11 pt medium, on the run time's line.
const STOP: rune::TextStyle = rune::TextStyle::new(11.0, 530.0).lh(16.0);
/// A named agent's badge face (`popover::badge`): 11 pt medium, 4 pt in, a 0.5 pt ring.
const BADGE: rune::TextStyle = rune::TextStyle::new(11.0, 530.0).lh(11.0);
/// How long a first press on Stop waits for the second, on the panel's whole-second clock.
const ARM_MS: i64 = 3000;
/// Space before the trailing run-time / Stop column on top of the row's 6 pt gap: less, so a title
/// box ends 2 pt short of the column and its fade runs out right before the time or Stop.
pub(crate) const END_GAP_EXTRA: f32 = -4.0;
/// A row title's trailing fade, in ems: long and soft, so a cut title thins out into the column.
pub(crate) const TITLE_FADE_EM: f32 = 2.5;
/// Gap between the run-time column and the always-visible Stop pill in touch (`hover_none`) mode.
const TOUCH_END_GAP: f32 = 6.0;
/// Minimum hit width for the always-visible Stop pill in touch (`hover_none`) mode.
const TOUCH_STOP_MIN_W: f32 = 44.0;
/// The tail shows its last 14 lines (`TAIL_LINES`).
const TAIL_LINES: usize = 14;

trait ViewHost: 'static {
    fn run(&mut self, f: impl FnOnce(&mut dyn SubagentsHost));
    fn run_key(&mut self, f: impl FnOnce(&mut dyn SubagentsHost) -> bool) -> bool;
}

#[cfg(target_arch = "wasm32")]
impl<H: 'static> ViewHost for H {
    fn run(&mut self, f: impl FnOnce(&mut dyn SubagentsHost)) { core_ops::with_host_mut(self, f); }
    fn run_key(&mut self, f: impl FnOnce(&mut dyn SubagentsHost) -> bool) -> bool { core_ops::with_host_mut_or(self, false, f) }
}

#[cfg(not(target_arch = "wasm32"))]
impl<H: SubagentsHost + 'static> ViewHost for H {
    fn run(&mut self, f: impl FnOnce(&mut dyn SubagentsHost)) { f(self); }
    fn run_key(&mut self, f: impl FnOnce(&mut dyn SubagentsHost) -> bool) -> bool { f(self) }
}

/// A shell's row in the list: the shell tile, its command, and its run time in the panel's
/// shared trailing column, which hover swaps for the Stop pill.
#[cfg(not(target_arch = "wasm32"))]
pub fn row_of<H: SubagentsHost + 'static>(host: &H, p: &Pal, sh: &Shell, nesting: Option<&NestRow>, time_col_w: f32) -> El {
    row_of_inner::<H>(host, p, sh, nesting, time_col_w)
}

#[cfg(target_arch = "wasm32")]
pub(super) fn row_of_any<H: 'static>(host: &dyn Any, p: &Pal, sh: &Shell, nesting: Option<&NestRow>, time_col_w: f32) -> El {
    core_ops::as_host(host).map_or_else(rune::el, |h| row_of_inner::<H>(h, p, sh, nesting, time_col_w))
}

fn row_of_inner<H: ViewHost>(host: &dyn SubagentsHost, p: &Pal, sh: &Shell, nesting: Option<&NestRow>, time_col_w: f32) -> El {
    let open = sh.clone();
    let key: Rc<str> = Rc::from(sh.id.as_str());
    let end_el = end_inner::<H>(host, p, &sh.id, Some(&key), Kind::Shell, (sh.started > 0).then(|| panel_clock(host) - sh.started), time_col_w);
    with_prefixed_key("shell-", &sh.id, |k| build_row_shell(p, k, core_ops::mark_lead(p, Kind::Shell), &sh.command, None, end_el, nesting))
        .on_press(move |s: &mut H, tx: &mut Tx| s.run(|h| select_shell(h, open.clone(), tx)))
        .on_key(move |s: &mut H, ev: &KeyEvent, tx: &mut Tx| s.run_key(|h| stop_on_delete(h, &key, Kind::Shell, ev, tx)))
}

/// A background Code Mode script's row: the script tile, its first line, and its run time in the
/// panel's shared trailing column, which hover swaps for the Stop pill. Selecting it drills into
/// the script's code and Stop detail view inside the activity popover.
#[cfg(not(target_arch = "wasm32"))]
pub fn script_row<H: SubagentsHost + 'static>(host: &H, p: &Pal, sc: &Script, nesting: &NestRow, time_col_w: f32) -> El {
    script_row_inner::<H>(host, p, sc, nesting, time_col_w)
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn script_row_any<H: 'static>(host: &dyn Any, p: &Pal, sc: &Script, nesting: &NestRow, time_col_w: f32) -> El {
    core_ops::as_host(host).map_or_else(rune::el, |h| script_row_inner::<H>(h, p, sc, nesting, time_col_w))
}

fn script_row_inner<H: ViewHost>(host: &dyn SubagentsHost, p: &Pal, sc: &Script, nesting: &NestRow, time_col_w: f32) -> El {
    let open = sc.clone();
    let key: Rc<str> = Rc::from(sc.id.as_str());
    let end_el = end_inner::<H>(host, p, &sc.id, Some(&key), Kind::Script, (sc.started > 0).then(|| panel_clock(host) - sc.started), time_col_w);
    with_prefixed_key("script-", &sc.id, |k| build_row_shell(p, k, core_ops::mark_lead(p, Kind::Script), &sc.label, None, end_el, Some(nesting)))
        .on_press(move |s: &mut H, tx: &mut Tx| s.run(|h| open_script(h, open.clone(), tx)))
        .on_key(move |s: &mut H, ev: &KeyEvent, tx: &mut Tx| s.run_key(|h| stop_on_delete(h, &key, Kind::Script, ev, tx)))
}

/// A running image or video generation's row: its tile, the file it makes, its model and progress,
/// and its run time in the panel's shared trailing column, which hover swaps for the Stop pill.
#[cfg(not(target_arch = "wasm32"))]
pub fn media_row<H: SubagentsHost + 'static>(host: &H, p: &Pal, m: &Media, nesting: Option<&NestRow>, time_col_w: f32) -> El {
    media_row_inner::<H>(host, p, m, nesting, time_col_w)
}

#[cfg(target_arch = "wasm32")]
pub(super) fn media_row_any<H: 'static>(host: &dyn Any, p: &Pal, m: &Media, nesting: Option<&NestRow>, time_col_w: f32) -> El {
    core_ops::as_host(host).map_or_else(rune::el, |h| media_row_inner::<H>(h, p, m, nesting, time_col_w))
}

fn media_row_inner<H: ViewHost>(host: &dyn SubagentsHost, p: &Pal, m: &Media, nesting: Option<&NestRow>, time_col_w: f32) -> El {
    let kind = match m.kind {
        MediaKind::Image => Kind::Image,
        MediaKind::Video => Kind::Video,
    };
    let key: Rc<str> = Rc::from(m.id.as_str());
    let end_el = end_inner::<H>(host, p, &m.id, Some(&key), kind, (m.started > 0).then(|| panel_clock(host) - m.started), time_col_w);
    let detail = media_detail(m).map(|words| text(words).key("detail").font(UI).color(p.muted).single_line());
    with_prefixed_key("media-", &m.id, |k| build_row_shell(p, k, core_ops::mark_lead(p, kind), &m.file, detail, end_el, nesting))
        .on_key(move |s: &mut H, ev: &KeyEvent, tx: &mut Tx| s.run_key(|h| stop_on_delete(h, &key, kind, ev, tx)))
}

/// A media row's words after its file name: its model, then its progress.
pub(crate) fn media_detail(m: &Media) -> Option<String> {
    let words: Vec<&str> = m.model.iter().chain(&m.progress).map(String::as_str).collect();
    (!words.is_empty()).then(|| words.join(" · "))
}
/// Delete or Backspace on a focused activity row presses its Stop (`activity-chips.tsx:129-134`):
/// the first press asks, the second stops. Escape takes the question back.
pub(crate) fn stop_on_delete(host: &mut dyn SubagentsHost, key: &str, kind: Kind, ev: &KeyEvent, tx: &mut Tx) -> bool {
    match ev.key {
        Key::Delete | Key::Backspace => {
            if !tx.key_repeat() {
                press_stop(host, key, kind, tx);
            }
        }
        Key::Escape if is_armed(host, key) => disarm(host, key),
        _ => return false,
    }
    true
}

/// Whether row `key` has a Stop in flight on the active server scope.
fn is_stopping(host: &dyn SubagentsHost, key: &str) -> bool {
    let scope = host.server_scope();
    host.shells().activity.is_stopping_in(scope, key, |a, b| host.same_server_scope(a, b))
}

/// Whether row `key`'s Stop was pressed once in the last [`ARM_MS`] and asks to be pressed again.
fn is_armed(host: &dyn SubagentsHost, key: &str) -> bool {
    host.shells().activity.armed.as_ref().is_some_and(|(k, at)| k == key && panel_clock(host) - at < ARM_MS)
}

/// A press on row `key`'s Stop: the first turns it into a red "Stop?", the second stops it.
fn press_stop(host: &mut dyn SubagentsHost, key: &str, kind: Kind, tx: &mut Tx) {
    if is_armed(host, key) {
        host.shells_mut().activity.armed = None;
        return request_stop(host, key.to_owned(), kind, tx);
    }
    tx.instant();
    let at = panel_clock(host);
    host.shells_mut().activity.armed = Some((key.to_owned(), at));
}

fn disarm(host: &mut dyn SubagentsHost, key: &str) {
    if host.shells().activity.armed.as_ref().is_some_and(|(k, _)| k == key) {
        host.shells_mut().activity.armed = None;
    }
}

/// Zero-masked elapsed templates matching `session_view::subagent_card::elapsed` up to `999h 59m`.
const TIME_MASKS: [&str; 7] = ["0s", "00s", "0m 00s", "00m 00s", "0h 00m", "00h 00m", "000h 00m"];

fn time_mask_index(secs: i64) -> Option<usize> {
    match secs {
        0..10 => Some(0),
        10..60 => Some(1),
        60..600 => Some(2),
        600..3600 => Some(3),
        3600..36_000 => Some(4),
        36_000..360_000 => Some(5),
        360_000..3_600_000 => Some(6),
        _ => None,
    }
}

type PanelTimeKey = ((u64, u64), &'static str, u64);
type CommandHeightKey = ((u64, u64), u64, bool, u32, usize, (u64, u64));

thread_local! {
    /// Fixed-size inline scalar cache for raw `TIME_MASKS` (`0..7`) and `Stop?` (`7`) widths.
    static PANEL_TIME_W: Cell<Option<(PanelTimeKey, [Option<f32>; TIME_MASKS.len() + 1])>> = const { Cell::new(None) };
    /// Fixed-size inline scalar cache for the active shell detail panel's clamped command height.
    static COMMAND_H: Cell<Option<(CommandHeightKey, f32)>> = const { Cell::new(None) };
}

fn cached_panel_width(slot: usize, locale: &'static str, rev: u64, measure: impl FnOnce() -> f32) -> f32 {
    let Some(stamp) = rune::text::metrics_stamp() else { return measure() };
    let key = (stamp, locale, rev);
    if let Some(w) = PANEL_TIME_W.try_with(Cell::get).ok().flatten().and_then(|(k, ws)| if k == key { ws[slot] } else { None }) { return w; }
    let w = measure();
    if !w.is_nan() && rune::text::metrics_stamp() == Some(stamp) && opencode_i18n::locale().id() == locale && opencode_i18n::I18N.locale_revision() == rev {
        PANEL_TIME_W.try_with(|c| {
            let mut ws = match c.get() { Some((k, prev)) if k == key => prev, _ => [None; TIME_MASKS.len() + 1] };
            ws[slot] = Some(w);
            c.set(Some((key, ws)));
        }).ok();
    }
    w
}

fn time_mask_w(idx: usize) -> f32 {
    let (locale, rev) = (opencode_i18n::locale().id(), opencode_i18n::I18N.locale_revision());
    cached_panel_width(idx, locale, rev, || rune::text::measure(TIME_MASKS[idx], &[], ELAPSED, None).0).ceil()
}

/// The Stop pill's width: its widest word, "Stop?", 6 in each side (at least the 20 pt loader).
fn stop_w() -> f32 {
    let (locale, rev, stop) = (opencode_i18n::locale().id(), opencode_i18n::I18N.locale_revision(), opencode_i18n::t!("session.activity.shell.stop"));
    let raw = cached_panel_width(TIME_MASKS.len(), locale, rev, || with_prefixed_key(stop, "?", |w| rune::text::measure(w, &[], STOP, None).0));
    (raw + 12.0).ceil().max(20.0)
}

/// A named agent's badge width ([`session_view::popover::badge`]).
pub(crate) fn badge_w(name: &str) -> f32 {
    rune::text::measure(name, &[], BADGE, None).0 + 9.0
}

/// A row's run-time width, figures tabular so ticking moves nothing until a time gains a unit.
/// Mirrors `session_view::subagent_card::elapsed` buckets so unit boundaries (e.g. `59m 59s` vs
/// `1h 00m`) stay exact without allocating or reshaping per row.
pub(crate) fn time_w(ms: Option<i64>) -> f32 {
    let Some(ms) = ms else { return 0.0 };
    if let Some(idx) = time_mask_index((ms / 1000).max(0)) {
        return time_mask_w(idx);
    }
    let mask: String = elapsed(ms).chars().map(|c| if c.is_ascii_digit() { '0' } else { c }).collect();
    rune::text::measure(&mask, &[], ELAPSED, None).0.ceil()
}

/// Widest [`time_w`] across `starts` at `clock`, deduplicating the 7 common [`TIME_MASKS`]
/// buckets with a bitmask while keeping every unit boundary exact.
pub(crate) fn max_time_w(clock: i64, starts: impl Iterator<Item = i64>) -> f32 {
    let mut seen = 0u8;
    let mut max_w = 0.0f32;
    for started in starts {
        if started <= 0 {
            continue;
        }
        let ms = clock - started;
        if let Some(idx) = time_mask_index((ms / 1000).max(0)) {
            let bit = 1u8 << idx;
            if seen & bit == 0 {
                seen |= bit;
                max_w = max_w.max(time_mask_w(idx));
            }
        } else {
            max_w = max_w.max(time_w(Some(ms)));
        }
    }
    max_w
}

/// The panel's shared trailing column width for `time_col_w` (the widest [`time_w`] across rows).
/// On pointer devices `time` and `Stop` overlap; on touch (`hover_none`) `Stop` sits beside `time`.
pub(crate) fn panel_end_w(time_col_w: f32) -> f32 {
    if session_view::style::hover_none() {
        let time = if time_col_w > 0.0 { time_col_w + TOUCH_END_GAP } else { 0.0 };
        time + stop_w().max(TOUCH_STOP_MIN_W)
    } else {
        time_col_w.max(stop_w())
    }
}

/// A row's end (`session-activity-end`): its run time right-aligned in the panel's shared trailing
/// column, with the Stop pill pinned to the same trailing edge under the pointer, while it asks,
/// or while its Stop is out.
#[cfg(not(target_arch = "wasm32"))]
pub fn end<H: SubagentsHost + 'static>(host: &H, p: &Pal, key: &str, kind: Kind, ms: Option<i64>, time_col_w: f32) -> El {
    end_inner::<H>(host, p, key, None, kind, ms, time_col_w)
}

#[cfg(target_arch = "wasm32")]
pub(super) fn end_any<H: 'static>(host: &dyn Any, p: &Pal, key: &str, kind: Kind, ms: Option<i64>, time_col_w: f32) -> El {
    core_ops::as_host(host).map_or_else(rune::el, |h| end_inner::<H>(h, p, key, None, kind, ms, time_col_w))
}

fn end_inner<H: ViewHost>(host: &dyn SubagentsHost, p: &Pal, key: &str, shared: Option<&Rc<str>>, kind: Kind, ms: Option<i64>, time_col_w: f32) -> El {
    let stopping = is_stopping(host, key);
    let armed = !stopping && is_armed(host, key);
    let stop = build_stop_button_shell(p, kind, stopping, armed);
    let stop = if stopping {
        stop
    } else {
        let target: Rc<str> = shared.map_or_else(|| Rc::from(key), Rc::clone);
        let (left, esc) = (Rc::clone(&target), Rc::clone(&target));
        stop.on_press(move |s: &mut H, tx: &mut Tx| s.run(|h| press_stop(h, &target, kind, tx)))
            .on_hover_change(move |s: &mut H, inside, _: &mut Tx| {
                if !inside {
                    s.run(|h| disarm(h, &left));
                }
            })
            .on_key(move |s: &mut H, ev: &KeyEvent, _: &mut Tx| {
                ev.key == Key::Escape && s.run_key(|h| {
                    let hit = is_armed(h, &esc);
                    if hit {
                        disarm(h, &esc);
                    }
                    hit
                })
            })
    };
    build_end_layout(p, key, ms, time_col_w, stopping || armed, stop)
}

trait ShellPanelOps {
    fn wire_back(&self, el: El) -> El;
    fn wire_stop(&self, el: El, id: String, kind: Kind) -> El;
    fn scroll_output(&self, key: String, p: &Pal, viewport: El, content: El, stick_bottom: bool) -> El;
    fn command_view(&self, p: &Pal, sh: &Shell) -> (El, f32);
    fn swallow_press(&self, el: El) -> El;
}

const _: Option<&dyn ShellPanelOps> = None;

impl<H: ViewHost> ShellPanelOps for PhantomData<H> {
    fn wire_back(&self, el: El) -> El {
        el.on_hover_change(|s: &mut H, inside, _: &mut Tx| s.run(|h| back_hover_changed(h, inside)))
            .on_press(|s: &mut H, tx: &mut Tx| s.run(|h| back_pressed(h, tx)))
    }

    fn wire_stop(&self, el: El, id: String, kind: Kind) -> El {
        el.on_press(move |s: &mut H, tx: &mut Tx| s.run(|h| request_stop(h, id.clone(), kind, tx)))
    }

    fn scroll_output(&self, key: String, p: &Pal, viewport: El, content: El, stick_bottom: bool) -> El {
        let scroller = session_view::scroller::scroller(key);
        if stick_bottom { scroller.stick_bottom() } else { scroller }.build::<H>(p, viewport, content)
    }

    fn command_view(&self, p: &Pal, sh: &Shell) -> (El, f32) {
        command_view::<H>(p, sh)
    }

    fn swallow_press(&self, el: El) -> El {
        el.on_background_press(|_: &mut H| {})
    }
}

/// Shell and script detail share a fixed control row. Only shells have a separate command
/// above their live output; scripts already show their source in the body.
#[cfg(not(target_arch = "wasm32"))]
pub fn panel<H: SubagentsHost + 'static>(host: &H, p: &Pal, id: &str) -> Option<El> {
    panel_inner(host, p, id, &PhantomData::<H>)
}

#[cfg(target_arch = "wasm32")]
pub(super) fn panel_any<H: 'static>(host: &dyn Any, p: &Pal, id: &str) -> Option<El> {
    panel_inner(core_ops::as_host(host)?, p, id, &PhantomData::<H>)
}

#[inline(never)]
fn panel_inner(host: &dyn SubagentsHost, p: &Pal, id: &str, ops: &dyn ShellPanelOps) -> Option<El> {
    if let Some((sc, phase, code, back_lit)) = host.shells().activity.shown_script() {
        let back = ops.wire_back(build_back_button_shell(p, back_lit));
        let status = match phase {
            ScriptPhase::Ended(e) => build_script_ended_status(p, e),
            ScriptPhase::Running => {
                let stopping = is_stopping(host, &sc.id);
                let stop = build_panel_stop_shell(p, stopping, stopping);
                if stopping { stop } else { ops.wire_stop(stop, sc.id.clone(), Kind::Script) }
            }
        };
        let completed = match phase {
            ScriptPhase::Ended(e) => Some(e.completed),
            ScriptPhase::Running => None,
        };
        let body = if code.trim().is_empty() { sc.label.clone() } else { code.to_owned() };
        let content = DetailContent {
            title: &sc.label,
            started: sc.started,
            completed,
            body: (!body.trim().is_empty()).then_some(body),
            empty_label: opencode_i18n::t!("ui.tool.execute.running"),
        };
        let scroller_key = ["script-output-", id, "-", sc.id.as_str()].concat();
        let (header, output_box, output_inner) = build_detail_sections(host, p, content, back, status, 0.0);
        let output = ops.scroll_output(scroller_key, p, output_box, output_inner, false);
        let label = opencode_i18n::t!("ui.timeline.script.title");
        return Some(ops.swallow_press(build_panel_frame(host.knobs(), p, id, label, header, output)));
    }
    let (sh, phase, read, back_lit) = host.shells().activity.shown()?;
    let back = ops.wire_back(build_back_button_shell(p, back_lit));
    let status = match phase {
        Phase::Ended(e) => build_ended_status(p, e),
        phase => {
            let stopping = is_stopping(host, &sh.id);
            let disabled = stopping || phase != Phase::Running;
            let stop = build_panel_stop_shell(p, stopping, disabled);
            if disabled { stop } else { ops.wire_stop(stop, sh.id.clone(), Kind::Shell) }
        }
    };
    let (command, command_h) = ops.command_view(p, sh);
    let content = shell_content(sh, phase, read);
    let (header, output_box, output_inner) = build_detail_sections(host, p, content, back, status, command_h);
    let header = col().w_full().child(header).child(command);
    // `session-activity-shell-output`: a plain `overflow-y: auto` box's bar (`activity-chips.css:207-212`).
    let output = ops.scroll_output(["shell-output-", id].concat(), p, output_box, output_inner, true);
    let label = opencode_i18n::t!("session.activity.section.shells");
    Some(ops.swallow_press(build_panel_frame(host.knobs(), p, id, label, header, output)))
}

/// Opens background script `script`'s detail view inside the activity popover.
pub fn open_script(host: &mut dyn SubagentsHost, script: Script, tx: &mut Tx) {
    tx.instant();
    let code = core_ops::script_code(host, &script.session, &script.id).unwrap_or_default();
    let now = host.now_ms();
    dispatch_impl(host, Event::ScriptSelected { script, code, now });
}

fn select_shell(host: &mut dyn SubagentsHost, shell: Shell, tx: &mut Tx) {
    tx.instant();
    dispatch_impl(host, Event::Selected(shell));
}

fn request_stop(host: &mut dyn SubagentsHost, key: String, kind: Kind, tx: &mut Tx) {
    tx.instant();
    dispatch_impl(host, Event::StopRequested { key, kind });
}

fn back_hover_changed(host: &mut dyn SubagentsHost, inside: bool) {
    if !inside {
        dispatch_impl(host, Event::BackLeft);
    }
}

fn back_pressed(host: &mut dyn SubagentsHost, tx: &mut Tx) {
    tx.instant();
    dispatch_impl(host, Event::Back);
}

fn build_row_shell(p: &Pal, key: &str, mark: El, command: &str, detail: Option<El>, end_el: El, nesting: Option<&NestRow>) -> El {
    let indent = nesting.map_or(4.0, |row| crate::panel::nest_indent(row.depth));
    let mut row_el = row()
        .key(key)
        .role("menuitem")
        .label(command.to_owned())
        .w_full()
        .h(panel_row())
        .pl(indent)
        .pr(4.0)
        .gap(6.0)
        .center_y()
        .radius(ROW_RADIUS)
        .focus_default(p)
        .hover(p.row_active)
        .hover_group_focus();
    for guide in nesting.map(|row| crate::panel::nest_guides(p, row)).unwrap_or_default() {
        row_el = row_el.child(guide);
    }
    row_el
        .child(mark)
        .child(text(one_line(command)).key("command").dir(rune::Direction::Ltr).font(COMMAND).color(p.text).truncate_fade_width(TITLE_FADE_EM).grow(1.0).shrink().min_w(0.0))
        .children(detail)
        .child(end_el)
}

/// A command as its row shows it, on one line as the subagents' titles are: each run of
/// collapsible whitespace, line breaks included, as one space while preserving non-breaking spaces
/// (`white-space: nowrap`). A line break would otherwise start a new line even in unwrapped text
/// and spill over the rows around it.
pub fn one_line(command: &str) -> String {
    rune::text::collapse_whitespace(command).into_owned()
}

/// The Stop pill: "Stop", its tooltip saying what it stops; pressed once it turns into a red
/// "Stop?" that a second press confirms. While the stop is out, the loader.
fn build_stop_button_shell(p: &Pal, kind: Kind, stopping: bool, armed: bool) -> El {
    let label = match kind {
        Kind::Subagent => opencode_i18n::t!("session.running.stop.subagent"),
        Kind::Script => opencode_i18n::t!("session.running.stop.script"),
        Kind::Image => opencode_i18n::t!("session.running.stop.image"),
        Kind::Video => opencode_i18n::t!("session.running.stop.video"),
        Kind::Shell => opencode_i18n::t!("session.running.stop.shell"),
    };
    // Do not set `hover_alone()`: `build_end_layout` reveals this button via the row's
    // `group_opacity(0.0, 1.0)`, so shadowing the row's hover would hide the button as soon as
    // the pointer reaches it (`packages/app/src/session/composer/activity-chips.css:101-114`).
    let b = row().key("stop").role("button").label(label).h(20.0).center().radius(4.0);
    if stopping {
        return b.w(20.0).child(rune_kit::Loader::new().essential(true).size(14.0).build(&kit(p))).disabled(true).busy(true);
    }
    let word = opencode_i18n::t!("session.activity.shell.stop");
    let (word_el, ink, fill, hover) = if armed {
        (with_prefixed_key(word, "?", |w| text(w).key("stop-word")), p.danger, p.danger.alpha(0.14), p.danger.alpha(0.2))
    } else {
        (text_static(word).key("stop-word"), p.muted, p.hover, p.pressed)
    };
    b.px(6.0)
        .help(label)
        .fill(fill)
        .focus_default(p)
        .hover(hover)
        .press(p.pressed)
        .instant_changes()
        .child(word_el.font(STOP).color(ink).single_line())
}

fn build_end_layout(p: &Pal, key: &str, ms: Option<i64>, time_col_w: f32, held: bool, stop: El) -> El {
    let time = row().key("time").h_full().justify_end().center_y().children(ms.map(|ms| {
        with_prefixed_key("time-", key, |k| text(elapsed(ms)).key(k).font(ELAPSED).color(p.muted))
    }));
    if session_view::style::hover_none() {
        let stop_touch_w = stop_w().max(TOUCH_STOP_MIN_W);
        return row()
            .key("end")
            .h(44.0)
            .ml(END_GAP_EXTRA)
            .gap(TOUCH_END_GAP)
            .center_y()
            .children((time_col_w > 0.0).then(|| time.w(time_col_w)))
            .child(stop.w(stop_touch_w).h(44.0));
    }
    let w = time_col_w.max(stop_w());
    let time = time.w_full();
    let (time, stop) = if held { (time.opacity(0.0), stop) } else { (time.group_opacity(1.0, 0.0), stop.group_opacity(0.0, 1.0)) };
    row()
        .key("end")
        .w(w)
        .h(20.0)
        .ml(END_GAP_EXTRA)
        .justify_end()
        .center_y()
        .child(time)
        .child(stop.pin(None, Some(0.0), Some(0.0), None))
}

fn build_back_button_shell(p: &Pal, back_lit: bool) -> El {
    row()
        .key("back")
        .role("button")
        .label_static(opencode_i18n::t!("session.activity.shell.back"))
        .size(28.0, 28.0)
        .center()
        .radius(ROW_RADIUS)
        .focus_default(p)
        .fill(if back_lit { p.hover } else { p.hover.alpha(0.0) })
        .hover(p.hover)
        .press(p.pressed)
        .instant_changes()
        .child(icon(&ic::ARROW_LEFT, 16.0).color(p.icon_muted))
}

fn build_ended_status(p: &Pal, e: End) -> El {
    let (words, failed) = match (e.status, e.exit) {
        (EndStatus::Timeout, _) => (opencode_i18n::t!("session.activity.shell.timeout").to_owned(), true),
        (EndStatus::Killed, _) => (opencode_i18n::t!("session.activity.shell.killed").to_owned(), false),
        (EndStatus::Exited, None) => (opencode_i18n::t!("session.activity.shell.exited").to_owned(), false),
        (EndStatus::Exited, Some(code)) => (opencode_i18n::t!("session.activity.shell.exitCode", code = code.to_string()).to_string(), code != 0),
    };
    text(words).key("status").role("status").font(UI).color(if failed { p.danger } else { p.muted }).px(6.0)
}

fn build_script_ended_status(p: &Pal, e: ScriptEnd) -> El {
    let (words, failed) = match e.status {
        ScriptEndStatus::Completed => (opencode_i18n::t!("ui.tool.execute.completed"), false),
        ScriptEndStatus::Stopped => (opencode_i18n::t!("session.activity.shell.killed"), false),
        ScriptEndStatus::Failed => (opencode_i18n::t!("session.child.status.failed"), true),
    };
    text(words).key("status").role("status").font(UI).color(if failed { p.danger } else { p.muted }).px(6.0)
}

fn build_panel_stop_shell(p: &Pal, stopping: bool, disabled: bool) -> El {
    let words = if stopping { opencode_i18n::t!("session.activity.shell.stopping") } else { opencode_i18n::t!("session.activity.shell.stop") };
    let stop = row()
        .key("shell-stop")
        .role("button")
        .label(words)
        .h(28.0)
        .px(6.0)
        .center_y()
        .radius(4.0)
        .child(text(words).font(UI).color(if disabled { p.muted } else { p.text }));
    if disabled {
        stop.disabled(true).busy(stopping)
    } else {
        stop.focus_default(p).hover(p.hover).press(p.pressed)
    }
}

struct DetailContent<'a> {
    title: &'a str,
    started: i64,
    completed: Option<i64>,
    body: Option<String>,
    empty_label: &'static str,
}

fn code_width() -> f32 {
    (panel_width() - 2.0 * (PANEL_PAD + CODE_INSET)).max(1.0)
}

fn f32_bits(v: f32) -> u32 { if v.is_nan() { f32::NAN.to_bits() } else if v == 0.0 { 0.0f32.to_bits() } else { v.to_bits() } }
fn color_bits(c: Color) -> [u32; 4] { [f32_bits(c.r), f32_bits(c.g), f32_bits(c.b), f32_bits(c.a)] }
fn measure_command_h(cmd: &str, width: f32) -> f32 { rune::text::measure_with(cmd, &[], COMMAND, Some(width), rune::text::RichLayoutOptions::new().wrap_anywhere()).1 }
fn hash_tagged(tag: u8, s: &str) -> u64 { let mut h = DefaultHasher::new(); (tag, s).hash(&mut h); h.finish() }

fn command_height(cmd: &str, width: f32, key: CommandHeightKey) -> (f32, bool) {
    if let Some(h) = COMMAND_H.try_with(Cell::get).ok().flatten().and_then(|(k, h)| (k == key).then_some(h)) { return (h, true); }
    let raw = measure_command_h(cmd, width);
    let height = raw.min(3.0 * COMMAND.line_height);
    let ok = !raw.is_nan() && rune::text::metrics_stamp() == Some(key.0) && rune::text::font_epoch() == key.1 && rune::text::system_fonts_enabled() == key.2;
    if ok { COMMAND_H.try_with(|c| c.set(Some((key, height)))).ok(); }
    (height, ok)
}

fn command_version(host_type: TypeId, p: &Pal, id: &str, locale: (&'static str, u64), key: CommandHeightKey, height_bits: u32) -> u64 {
    let mut h = DefaultHasher::new();
    (host_type, p.theme, p.generation, p.dark, p.forced, p.readable, color_bits(p.text), color_bits(p.border_muted), color_bits(p.q.border_strong)).hash(&mut h);
    (session_view::themes::raised_contrast(), rune::theme::blends_srgb(), f32_bits(session_view::scroller::device_scale()), rune::system_scroller_jumps()).hash(&mut h);
    (locale, opencode_i18n::direction() as u8, key, height_bits, id).hash(&mut h);
    h.finish()
}

/// The activity-chips.tsx title clipped the command even in detail. Keep its line breaks
/// and scroll from the top, independently of the output following its tail.
/// Keep the gutter outside the text so reaching the fourth line doesn't rewrap the first three.
fn command_view<H: 'static>(p: &Pal, sh: &Shell) -> (El, f32) {
    let (width, locale) = (code_width(), (opencode_i18n::locale().id(), opencode_i18n::I18N.locale_revision()));
    let build = |height: f32| {
        let command = text(sh.command.clone()).key("command").dir(rune::Direction::Ltr).font(COMMAND).color(p.text).wrap_anywhere().w_full();
        let viewport = col().w_full().h(height).instant_changes();
        let content = col().w_full().pl(CODE_INSET).pr(CODE_INSET - session_view::scroller::GUTTER).child(command);
        session_view::scroller::scroller(["shell-command-", sh.id.as_str()].concat()).stable_gutter().always_visible().build::<H>(p, viewport, content)
    };
    let Some(stamp) = rune::text::metrics_stamp() else {
        let h = measure_command_h(&sh.command, width).min(3.0 * COMMAND.line_height);
        return (build(h), h);
    };
    let key = (stamp, rune::text::font_epoch(), rune::text::system_fonts_enabled(), f32_bits(width), sh.command.len(), (hash_tagged(0, &sh.command), hash_tagged(1, &sh.command)));
    let (height, ok) = command_height(&sh.command, width, key);
    if !ok { return (build(height), height); }
    let ver = command_version(TypeId::of::<H>(), p, sh.id.as_str(), locale, key, f32_bits(height));
    // `Scroller::build` wraps the viewport in an outer node keyed `"{key}-scroll-area"`.
    (with_stack_key_parts(&["shell-command-", sh.id.as_str(), "-scroll-area"], |k| rune::memo(k, ver, || build(height))), height)
}

fn shell_content(sh: &Shell, phase: Phase, read: &tail::Text) -> DetailContent<'static> {
    let completed = match phase { Phase::Ended(e) => Some(e.completed), _ => None };
    DetailContent { title: opencode_i18n::t!("ui.tool.shell"), started: sh.started, completed, body: tail_output(&read.output), empty_label: opencode_i18n::t!("session.activity.shell.empty") }
}

fn build_detail_sections(host: &dyn SubagentsHost, p: &Pal, content: DetailContent<'_>, back: El, status: El, command_h: f32) -> (El, El, El) {
    let ms = match content.completed {
        Some(done) => Some(done - content.started),
        None => Some(panel_clock(host) - content.started),
    }
    .filter(|_| content.started > 0);
    let time = ms.map(|ms| match content.completed {
        Some(_) => text(elapsed(ms)).key("time").font(ELAPSED).color(p.muted),
        None => run_time("time", ms, ELAPSED, p.muted),
    });
    let header = row()
        .key("shell-header")
        .w_full()
        .min_h(28.0)
        .gap(8.0)
        .pr(2.0)
        .center_y()
        .child(back)
        .child(text(one_line(content.title)).key("title").dir(rune::Direction::Ltr).font(COMMAND).color(p.text).truncate_fade().grow(1.0).shrink().min_w(0.0))
        .children(time)
        .child(status);
    let (body, body_h) = match content.body {
        None => (text(content.empty_label).key("empty").font(UI).color(p.muted), 16.0),
        Some(code) => {
            let h = rune::text::measure(&code, &[], COMMAND, Some(code_width())).1;
            (text(code).key("tail").dir(rune::Direction::Ltr).font(COMMAND).color(p.text).wrap_anywhere().selectable(true).selection_color(p.timeline_selection).w_full(), h)
        }
    };
    // Keep the vertical padding outside the scroll area so the top line isn't cut in half
    // when the output follows the bottom.
    let room = MAX_H - 2.0 * PANEL_PAD - 28.0 - command_h - 4.0 - 2.0 * OUTPUT_PAD;
    let lines = (room / COMMAND.line_height).floor();
    let output_box = col().w_full().h(body_h.min(lines * COMMAND.line_height)).instant_changes();
    let output_inner = col().w_full().px(CODE_INSET).child(body);
    (header, output_box, output_inner)
}

fn build_panel_frame(knobs: &Knobs, p: &Pal, id: &str, label: &'static str, header: El, output: El) -> El {
    let frame = with_prefixed_key("activity-panel-", id, |k| col().key(k)).role("menu").label_static(label);
    with_prefixed_key("activity-chip-", id, |anchor| frame.above(anchor, 8.0))
        .w(panel_width())
        .padding(PANEL_PAD)
        .radius(PANEL_RADIUS)
        .fill(p.layer1)
        .elevate(p.floating)
        .clip_soft(0.0)
        .transition(session_view::popover::motion::transition(knobs, rune::Side::Top, rune::Align::Start))
        .child(header)
        .child(col().key("shell-output").w_full().mt(4.0).py(OUTPUT_PAD).radius(6.0).fill(p.bg_base).child(output))
}

/// Last [`TAIL_LINES`] lines with CSI/OSC/2-byte escapes stripped, `\r\n`/`\r` normalized to `\n`,
/// and trailing whitespace trimmed (`None` if blank).
fn tail_output(s: &str) -> Option<String> {
    if s.contains('\u{1b}') { let (start, end, cap) = find_tail_bounds(s)?; return Some(strip_ansi_normalized(&s[start..end], cap)); }
    let trimmed = s.trim_end();
    if trimmed.is_empty() { return None; }
    let (bytes, mut breaks, mut i, mut start) = (trimmed.as_bytes(), 0usize, trimmed.len(), 0usize);
    while i > 0 {
        i -= 1;
        if matches!(bytes[i], b'\n' | b'\r') {
            breaks += 1;
            if breaks == TAIL_LINES { start = i + 1; break; }
            if bytes[i] == b'\n' && i > 0 && bytes[i - 1] == b'\r' { i -= 1; }
        }
    }
    let slice = &trimmed[start..];
    Some(if slice.contains('\r') { strip_ansi_normalized(slice, slice.len()) } else { slice.to_owned() })
}

fn find_tail_bounds(s: &str) -> Option<(usize, usize, usize)> {
    fn push(ring: &mut [(usize, usize); TAIL_LINES], lines: &mut usize, emitted: &mut usize, pos: usize) { *emitted += 1; ring[*lines % TAIL_LINES] = (pos, *emitted); *lines += 1; }
    let bytes = s.as_bytes();
    let (mut ring, mut lines, mut emitted, mut cr) = ([(0usize, 0usize); TAIL_LINES], 1usize, 0usize, false);
    let (mut trim_start, mut trim_end, mut trim_cap, mut i) = (0usize, 0usize, 0usize, 0usize);
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            0x1b => { i = skip_ansi_escape(bytes, i); continue; }
            b'\r' => { if cr { push(&mut ring, &mut lines, &mut emitted, i); } cr = true; i += 1; continue; }
            b'\n' => { cr = false; i += 1; push(&mut ring, &mut lines, &mut emitted, i); continue; }
            _ if cr => { cr = false; push(&mut ring, &mut lines, &mut emitted, i); }
            _ => {}
        }
        let (ch, len) = if b.is_ascii() { (b as char, 1) } else if let Some(ch) = s[i..].chars().next() { (ch, ch.len_utf8()) } else { break };
        i += len;
        emitted += len;
        if !ch.is_whitespace() { let (st, se) = ring[lines.saturating_sub(TAIL_LINES) % TAIL_LINES]; (trim_start, trim_end, trim_cap) = (st, i, emitted - se); }
    }
    (trim_end > 0).then_some((trim_start, trim_end, trim_cap))
}

fn strip_ansi_normalized(s: &str, cap: usize) -> String {
    let bytes = s.as_bytes();
    let (mut out, mut cr, mut run, mut i) = (String::with_capacity(cap), false, 0usize, 0usize);
    while i < bytes.len() {
        let b = bytes[i];
        if !matches!(b, 0x1b | b'\r' | b'\n') { if cr { out.push('\n'); cr = false; } i += 1; continue; }
        if run < i { out.push_str(&s[run..i]); }
        match b {
            0x1b => i = skip_ansi_escape(bytes, i),
            b'\r' => { if cr { out.push('\n'); } cr = true; i += 1; }
            _ => { cr = false; out.push('\n'); i += 1; }
        }
        run = i;
    }
    if run < i { out.push_str(&s[run..i]); }
    if cr { out.push('\n'); }
    out
}

fn skip_ansi_escape(bytes: &[u8], i: usize) -> usize {
    let Some(&kind) = bytes.get(i + 1) else { return i + 1 };
    let mut i = i + 2;
    match kind {
        b'[' => while let Some(&b) = bytes.get(i) { i += 1; if (b'@'..=b'~').contains(&b) { break; } },
        b']' => while let Some(&b) = bytes.get(i) { i += 1; if b == 0x07 || (b == 0x1b && bytes.get(i) == Some(&b'\\')) { if b == 0x1b { i += 1; } break; } },
        _ => while bytes.get(i).is_some_and(|&b| (b & 0xC0) == 0x80) { i += 1; },
    }
    i
}
