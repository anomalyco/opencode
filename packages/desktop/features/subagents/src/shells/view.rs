//! The background shells in the running-work list (`activity-chips.tsx`): each shell's row, and
//! the panel a row opens in place (`session-activity-shell-*`, `activity-chips.css:135-236`).

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use rune::{El, Key, KeyEvent, Tx, col, icon, row, text};
use rune_knobs::Knobs;
use rune_theme_opencode::icons as ic;
use session_view::focus::FocusExt;
use session_view::palette::{Elevate as _, Pal, kit};
use session_view::style::UI;

use super::tail;
use super::{Shell, dispatch};
use crate::activity::{End, EndStatus, Event, Kind, Phase, ScriptEnd, ScriptEndStatus, ScriptPhase};
use crate::jobs::{Media, MediaKind, Script};
use crate::marks;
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

/// A shell's row in the list: the shell tile, its command, and its run time in the panel's
/// shared trailing column, which hover swaps for the Stop pill.
pub fn row_of<H: SubagentsHost + 'static>(host: &H, p: &Pal, sh: &Shell, time_col_w: f32) -> El {
    let open = sh.clone();
    let stop_key = sh.id.clone();
    let end_el = end(host, p, &sh.id, Kind::Shell, (sh.started > 0).then(|| panel_clock(host) - sh.started), time_col_w);
    with_prefixed_key("shell-", &sh.id, |k| build_row_shell(p, k, marks::lead(p, Kind::Shell, None), &sh.command, None, end_el))
        .on_press(move |s: &mut H, tx: &mut Tx| select_shell(s, open.clone(), tx))
        .on_key(move |s: &mut H, ev: &KeyEvent, tx: &mut Tx| stop_on_delete(s, &stop_key, Kind::Shell, ev, tx))
}

/// A background Code Mode script's row: the script tile, its first line, and its run time in the
/// panel's shared trailing column, which hover swaps for the Stop pill. Selecting it drills into
/// the script's code and Stop detail view inside the activity popover.
pub fn script_row<H: SubagentsHost + 'static>(host: &H, p: &Pal, sc: &Script, time_col_w: f32) -> El {
    let open = sc.clone();
    let stop_key = sc.id.clone();
    let end_el = end(host, p, &sc.id, Kind::Script, (sc.started > 0).then(|| panel_clock(host) - sc.started), time_col_w);
    with_prefixed_key("script-", &sc.id, |k| build_row_shell(p, k, marks::lead(p, Kind::Script, None), &sc.label, None, end_el))
        .on_press(move |s: &mut H, tx: &mut Tx| open_script(s, open.clone(), tx))
        .on_key(move |s: &mut H, ev: &KeyEvent, tx: &mut Tx| stop_on_delete(s, &stop_key, Kind::Script, ev, tx))
}

/// A running image or video generation's row: its tile, the file it makes, its model and progress,
/// and its run time in the panel's shared trailing column, which hover swaps for the Stop pill.
pub fn media_row<H: SubagentsHost + 'static>(host: &H, p: &Pal, m: &Media, time_col_w: f32) -> El {
    let kind = match m.kind {
        MediaKind::Image => Kind::Image,
        MediaKind::Video => Kind::Video,
    };
    let stop_key = m.id.clone();
    let end_el = end(host, p, &m.id, kind, (m.started > 0).then(|| panel_clock(host) - m.started), time_col_w);
    let detail = media_detail(m).map(|words| text(words).key("detail").font(UI).color(p.muted).single_line());
    with_prefixed_key("media-", &m.id, |k| build_row_shell(p, k, marks::lead(p, kind, None), &m.file, detail, end_el))
        .on_key(move |s: &mut H, ev: &KeyEvent, tx: &mut Tx| stop_on_delete(s, &stop_key, kind, ev, tx))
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
        Key::Delete | Key::Backspace => press_stop(host, key, kind, tx),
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

/// Inline byte capacity for stack-buffered element keys (matching `opencode_ui::virtual_key`).
const STACK_KEY_CAP: usize = 256;
/// Hard cap on total cached single-line text widths across all [`WidthStyle`] buckets.
const WIDTH_CACHE_CAP: usize = 256;
/// Maximum UTF-8 byte length eligible for width caching (`256 * 512 B = 128 KiB` ceiling).
const WIDTH_CACHE_MAX_BYTES: usize = 512;
/// Zero-masked elapsed templates matching `session_view::subagent_card::elapsed` up to `999h 59m`.
const TIME_MASKS: [&str; 7] = ["0s", "00s", "0m 00s", "00m 00s", "0h 00m", "00h 00m", "000h 00m"];

/// Text style buckets for [`measure_w`], keyed by index so lookups borrow `&str` with zero heap
/// allocations on cache hits.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum WidthStyle {
    Ui = 0,
    Command = 1,
    Badge = 2,
    Stop = 3,
    Elapsed = 4,
}

impl WidthStyle {
    const COUNT: usize = 5;

    fn text_style(self) -> rune::TextStyle {
        match self {
            Self::Ui => UI,
            Self::Command => COMMAND,
            Self::Badge => BADGE,
            Self::Stop => STOP,
            Self::Elapsed => ELAPSED,
        }
    }
}

struct WidthCache {
    stamp: Option<(u64, u64)>,
    scale_bits: u32,
    buckets: Option<[HashMap<String, f32>; WidthStyle::COUNT]>,
}

thread_local! {
    static WIDTH_CACHE: RefCell<WidthCache> = const { RefCell::new(WidthCache { stamp: None, scale_bits: 0, buckets: None }) };
    static WIDTH_CACHE_REST_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn clear_width_cache_on_rest() {
    WIDTH_CACHE
        .try_with(|cell| {
            let evicted = cell.try_borrow_mut().ok().and_then(|mut cache| {
                cache.stamp = None;
                cache.buckets.take()
            });
            drop(evicted);
        })
        .ok();
}

#[inline]
fn ensure_width_cache_rest_hook() {
    WIDTH_CACHE_REST_REGISTERED
        .try_with(|registered| {
            if !registered.replace(true) {
                rune::register_thread_rest_hook(clear_width_cache_on_rest);
            }
        })
        .ok();
}

/// Cached single-line horizontal advance of `s` under `style`, backed by SipHash `HashMap`
/// buckets (zero-allocation `&str` lookup on hits), bounded to [`WIDTH_CACHE_CAP`] entries,
/// invalidated when [`rune::text::metrics_stamp`] or display scale changes, and cleared on rest.
pub(crate) fn measure_w(s: &str, style: WidthStyle) -> f32 {
    // Parley shapes an empty string as a synthetic space for caret metrics (`full_width()` > 0),
    // so an unguarded `measure("")` would count a ghost badge and gap.
    if s.is_empty() {
        return 0.0;
    }
    if s.len() > WIDTH_CACHE_MAX_BYTES {
        return rune::text::measure(s, &[], style.text_style(), None).0;
    }
    let Some(stamp) = rune::text::metrics_stamp() else {
        return rune::text::measure(s, &[], style.text_style(), None).0;
    };
    let scale_bits = session_view::scroller::device_scale().to_bits();
    let idx = style as usize;
    if let Some(hit) = WIDTH_CACHE
        .try_with(|cell| {
            let cache = cell.try_borrow().ok()?;
            if cache.stamp != Some(stamp) || cache.scale_bits != scale_bits {
                return None;
            }
            cache.buckets.as_ref()?[idx].get(s).copied()
        })
        .ok()
        .flatten()
    {
        return hit;
    }
    let width = rune::text::measure(s, &[], style.text_style(), None).0;
    if rune::text::metrics_stamp() != Some(stamp) {
        return width;
    }
    ensure_width_cache_rest_hook();
    WIDTH_CACHE
        .try_with(|cell| {
            if let Ok(mut cache) = cell.try_borrow_mut() {
                if cache.stamp != Some(stamp) || cache.scale_bits != scale_bits {
                    if let Some(buckets) = cache.buckets.as_mut() {
                        for bucket in buckets.iter_mut() {
                            bucket.clear();
                        }
                    }
                    cache.stamp = Some(stamp);
                    cache.scale_bits = scale_bits;
                }
                let buckets = cache.buckets.get_or_insert_default();
                let total: usize = buckets.iter().map(HashMap::len).sum();
                if total >= WIDTH_CACHE_CAP && !buckets[idx].contains_key(s) {
                    for bucket in buckets.iter_mut() {
                        bucket.clear();
                    }
                }
                buckets[idx].insert(s.to_owned(), width);
            }
        })
        .ok();
    width
}

#[inline(never)]
fn build_key_parts<'a>(parts: &[&str], buf: &'a mut [u8; STACK_KEY_CAP]) -> Cow<'a, str> {
    let total = parts.iter().try_fold(0usize, |acc, part| acc.checked_add(part.len()));
    if let Some(len) = total && len <= STACK_KEY_CAP {
        let dst = &mut buf[..len];
        let mut at = 0;
        for &part in parts {
            let end = at + part.len();
            dst[at..end].copy_from_slice(part.as_bytes());
            at = end;
        }
        if let Ok(s) = std::str::from_utf8(&buf[..len]) {
            return Cow::Borrowed(s);
        }
    }
    let mut owned = total.map_or_else(String::new, String::with_capacity);
    for &part in parts {
        owned.push_str(part);
    }
    Cow::Owned(owned)
}

/// Concatenates `parts` into a 256-byte stack buffer (matching `opencode_ui::virtual_key`, kept
/// local because `opencode-feature-subagents` has no direct `opencode-ui` dependency).
#[inline]
pub(crate) fn with_stack_key_parts<R>(parts: &[&str], f: impl FnOnce(&str) -> R) -> R {
    let mut buf = [0u8; STACK_KEY_CAP];
    let key = build_key_parts(parts, &mut buf);
    f(&key)
}

/// Concatenates `prefix` and `suffix` via [`with_stack_key_parts`] (zero heap allocation up to
/// 256 bytes) and passes the resulting `&str` to `f`.
#[inline]
pub(crate) fn with_prefixed_key<R>(prefix: &str, suffix: &str, f: impl FnOnce(&str) -> R) -> R {
    with_stack_key_parts(&[prefix, suffix], f)
}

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

/// The Stop pill's width: its widest word, "Stop?", 6 in each side (at least the 20 pt loader).
fn stop_w() -> f32 {
    with_prefixed_key(opencode_i18n::t!("session.activity.shell.stop"), "?", |words| {
        (measure_w(words, WidthStyle::Stop) + 12.0).ceil().max(20.0)
    })
}

/// A named agent's badge width ([`session_view::popover::badge`]).
pub(crate) fn badge_w(name: &str) -> f32 {
    measure_w(name, WidthStyle::Badge) + 9.0
}

/// A row's run-time width, figures tabular so ticking moves nothing until a time gains a unit.
/// Mirrors `session_view::subagent_card::elapsed` buckets so unit boundaries (e.g. `59m 59s` vs
/// `1h 00m`) stay exact without allocating or reshaping per row.
pub(crate) fn time_w(ms: Option<i64>) -> f32 {
    let Some(ms) = ms else { return 0.0 };
    if let Some(idx) = time_mask_index((ms / 1000).max(0)) {
        return measure_w(TIME_MASKS[idx], WidthStyle::Elapsed).ceil();
    }
    let mask: String = elapsed(ms).chars().map(|c| if c.is_ascii_digit() { '0' } else { c }).collect();
    measure_w(&mask, WidthStyle::Elapsed).ceil()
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
                max_w = max_w.max(measure_w(TIME_MASKS[idx], WidthStyle::Elapsed).ceil());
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
pub fn end<H: SubagentsHost + 'static>(host: &H, p: &Pal, key: &str, kind: Kind, ms: Option<i64>, time_col_w: f32) -> El {
    let stopping = is_stopping(host, key);
    let armed = !stopping && is_armed(host, key);
    let stop = build_stop_button_shell(p, kind, stopping, armed);
    let stop = if stopping {
        stop
    } else {
        let (target, left, esc) = (key.to_owned(), key.to_owned(), key.to_owned());
        stop.on_press(move |s: &mut H, tx: &mut Tx| press_stop(s, &target, kind, tx))
            .on_hover_change(move |s: &mut H, inside, _: &mut Tx| {
                if !inside {
                    disarm(s, &left);
                }
            })
            .on_key(move |s: &mut H, ev: &KeyEvent, _: &mut Tx| {
                let hit = ev.key == Key::Escape && is_armed(s, &esc);
                if hit {
                    disarm(s, &esc);
                }
                hit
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

impl<H: SubagentsHost + 'static> ShellPanelOps for H {
    fn wire_back(&self, el: El) -> El {
        el.on_hover_change(|s: &mut H, inside, _: &mut Tx| back_hover_changed(s, inside))
            .on_press(|s: &mut H, tx: &mut Tx| back_pressed(s, tx))
    }

    fn wire_stop(&self, el: El, id: String, kind: Kind) -> El {
        el.on_press(move |s: &mut H, tx: &mut Tx| request_stop(s, id.clone(), kind, tx))
    }

    fn scroll_output(&self, key: String, p: &Pal, viewport: El, content: El, stick_bottom: bool) -> El {
        let scroller = session_view::scroller::scroller(key);
        if stick_bottom { scroller.stick_bottom() } else { scroller }.build::<H>(p, viewport, content)
    }

    fn command_view(&self, p: &Pal, sh: &Shell) -> (El, f32) {
        command_view::<H>(p, sh)
    }

    fn swallow_press(&self, el: El) -> El {
        el.on_press(|_: &mut H| {})
    }
}

/// Shell and script detail share a fixed control row. Only shells have a separate command
/// above their live output; scripts already show their source in the body.
pub fn panel<H: SubagentsHost + 'static>(host: &H, p: &Pal, id: &str) -> Option<El> {
    panel_inner(host, p, id, host)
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
        let scroller_key = format!("script-output-{id}-{}", sc.id);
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
    let output = ops.scroll_output(format!("shell-output-{id}"), p, output_box, output_inner, true);
    let label = opencode_i18n::t!("session.activity.section.shells");
    Some(ops.swallow_press(build_panel_frame(host.knobs(), p, id, label, header, output)))
}

/// Opens background script `script`'s detail view inside the activity popover.
pub fn open_script(host: &mut dyn SubagentsHost, script: Script, tx: &mut Tx) {
    tx.instant();
    let code = crate::jobs::script_code(host, &script.session, &script.id).unwrap_or_default();
    let now = host.now_ms();
    dispatch(host, Event::ScriptSelected { script, code, now });
}

fn select_shell(host: &mut dyn SubagentsHost, shell: Shell, tx: &mut Tx) {
    tx.instant();
    dispatch(host, Event::Selected(shell));
}

fn request_stop(host: &mut dyn SubagentsHost, key: String, kind: Kind, tx: &mut Tx) {
    tx.instant();
    dispatch(host, Event::StopRequested { key, kind });
}

fn back_hover_changed(host: &mut dyn SubagentsHost, inside: bool) {
    if !inside {
        dispatch(host, Event::BackLeft);
    }
}

fn back_pressed(host: &mut dyn SubagentsHost, tx: &mut Tx) {
    tx.instant();
    dispatch(host, Event::Back);
}

fn build_row_shell(p: &Pal, key: &str, mark: El, command: &str, detail: Option<El>, end_el: El) -> El {
    row()
        .key(key)
        .role("menuitem")
        .label(command.to_owned())
        .w_full()
        .h(panel_row())
        .px(4.0)
        .gap(6.0)
        .center_y()
        .radius(ROW_RADIUS)
        .focus_default(p)
        .hover(p.row_active)
        .hover_group_focus()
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
        return b.w(20.0).child(rune_kit::Loader::new().size(14.0).build(&kit(p))).disabled(true).busy(true);
    }
    let word = opencode_i18n::t!("session.activity.shell.stop");
    let (words, ink, fill, hover) = if armed {
        (format!("{word}?"), p.danger, p.danger.alpha(0.14), p.danger.alpha(0.2))
    } else {
        (word.to_owned(), p.muted, p.hover, p.pressed)
    };
    b.px(6.0)
        .help(label)
        .fill(fill)
        .focus_default(p)
        .hover(hover)
        .press(p.pressed)
        .instant_changes()
        .child(text(words).key("stop-word").font(STOP).color(ink).single_line())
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

/// The activity-chips.tsx title clipped the command even in detail. Keep its line breaks
/// and scroll from the top, independently of the output following its tail.
/// Keep the gutter outside the text so reaching the fourth line doesn't rewrap the first three.
fn command_view<H: 'static>(p: &Pal, sh: &Shell) -> (El, f32) {
    let options = rune::text::RichLayoutOptions::new().wrap_anywhere();
    let (_, height) = rune::text::measure_with(&sh.command, &[], COMMAND, Some(code_width()), options);
    let height = height.min(3.0 * COMMAND.line_height);
    let command = text(sh.command.clone()).key("command").dir(rune::Direction::Ltr).font(COMMAND).color(p.text).wrap_anywhere().w_full();
    let viewport = col().w_full().h(height).instant_changes();
    let content = col().w_full().pl(CODE_INSET).pr(CODE_INSET - session_view::scroller::GUTTER).child(command);
    let view = session_view::scroller::scroller(format!("shell-command-{}", sh.id))
        .stable_gutter()
        .always_visible()
        .build::<H>(p, viewport, content);
    (view, height)
}

fn shell_content(sh: &Shell, phase: Phase, read: &tail::Text) -> DetailContent<'static> {
    let completed = match phase {
        Phase::Ended(e) => Some(e.completed),
        _ => None,
    };
    // The output's last lines, escape codes gone and carriage returns as breaks.
    let clean = strip_ansi(&read.output).replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = clean.trim_end().split('\n').collect();
    let tail = lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n");
    DetailContent {
        title: opencode_i18n::t!("ui.tool.shell"),
        started: sh.started,
        completed,
        body: (!tail.trim().is_empty()).then_some(tail),
        empty_label: opencode_i18n::t!("session.activity.shell.empty"),
    }
}

fn build_detail_sections(host: &dyn SubagentsHost, p: &Pal, content: DetailContent<'_>, back: El, status: El, command_h: f32) -> (El, El, El) {
    let ms = match content.completed {
        Some(done) => Some(done - content.started),
        None => Some(panel_clock(host) - content.started),
    }
    .filter(|_| content.started > 0);
    let time = ms.map(|ms| match content.completed {
        Some(_) => text(elapsed(ms)).key("time").font(ELAPSED).color(p.muted),
        None => run_time("time".into(), ms, ELAPSED, p.muted),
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
            (text(code).key("tail").dir(rune::Direction::Ltr).font(COMMAND).color(p.text).wrap_anywhere().w_full(), h)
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
    with_prefixed_key("activity-panel-", id, |k| col().key(k))
        .role("menu")
        .label_static(label)
        .above(format!("activity-chip-{id}"), 8.0)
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

/// `stripAnsi`: CSI and OSC sequences and lone escapes out.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('[') => {
                while let Some(&n) = it.peek() {
                    it.next();
                    if ('@'..='~').contains(&n) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(n) = it.next() {
                    if n == '\u{7}' || (n == '\u{1b}' && it.peek() == Some(&'\\')) {
                        if n == '\u{1b}' {
                            it.next();
                        }
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}
