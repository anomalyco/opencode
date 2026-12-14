//! Execute's View code sheet (`ExecuteDetails`): an Editor Sheet (`10 pt` corners, `38 pt` header)
//! that shows what the script returned first, as wrapped console output filling the sheet, with
//! `Code` and `Calls` folded below it. Text keeps its line breaks, an array of text gets one
//! numbered block per item, other JSON is indented and highlighted, and an error reads in red.
//! The header names the one call worth naming (the only one, or the one that failed, in red); the
//! only status it carries is a running ring. Each zone scrolls on its own, soft-wraps at the
//! sheet's width, and has a top-right hover-reveal copy icon and passive triple-click-to-copy.
//! Escape or a click outside closes it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use opencode_kit::model::{Message, Part, ToolStatus};
use rune::{Cx, El, Key, KeyEvent, Spring, TextStyle, Tx, col, el, icon, row, text};
use serde_json::Value;

use super::Call;
use super::log::Excerpt;
use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::{Elevate as _, Pal};
use crate::scroller::{GUTTER as BAR_GUTTER, border_width};
use crate::style::{CODE, INSTANT, TOOL_CODE, activity_ring_sized};

mod calls;
mod lines;
mod tree;
mod zone;

use calls::NamedCall;
use lines::wrapped_counts;
use tree::{TreeLine, build_tree};
use zone::{OversizedZone, SheetPal, ZoneContent, ZoneSpec, split_height, zone};

const RADIUS: f32 = 10.0;
const HEADER_H: f32 = 38.0;
const FOLD_H: f32 = 36.0;
const GUTTER_MIN_W: f32 = 36.0;
const LINE_H: f32 = 22.0;
const PAD_Y: f32 = 7.0;
const OVERSIZED_BANNER_H: f32 = 28.0;
const CODE_PL: f32 = 14.0;
const CODE_PR: f32 = 38.0;

const MAX_JSON_FORMAT_BYTES: usize = 256 * 1024;
const MAX_SYNTAX_BYTES: usize = 64 * 1024;
const MAX_SHAPED_LINE_BYTES: usize = 4096;
/// A string this long, or one with a line break, makes a JSON result read better laid out by
/// shape than as escaped JSON.
const TEXT_IN_JSON_CHARS: usize = 60;
const TITLE_FONT: TextStyle = TextStyle::new(13.5, 530.0).lh(18.0).tracking(-0.08);
const STATUS_FONT: TextStyle = TextStyle::new(12.0, 530.0).lh(16.0);
const CODE_FONT: TextStyle = CODE.lh(LINE_H);
const GUTTER_FONT: TextStyle = TextStyle::new(12.0, 440.0).mono().lh(LINE_H);

/// The key in [`TimelineHost::expanded`] that holds the dialog open on call `id` of `session`.
pub fn key(session: &str, id: &str) -> String {
    format!("execute-details:{session}:{id}")
}

/// Whether an Execute details sheet is currently mounted for the displayed session.
pub fn is_open<S: TimelineHost>(s: &S) -> bool {
    let Some(session) = s.active_session_id() else { return false };
    let prefix = format!("execute-details:{session}:");
    let source = s.transcript_source_id();
    let version = s.transcript_version(session).filter(|_| source != 0);
    s.expanded().iter().any(|k| {
        k.strip_prefix(&prefix).is_some_and(|id| {
            if let Some(ver) = version
                && let Some(cached) = cached_has_call(source, session, ver, id)
            {
                return cached;
            }
            s.with_transcript(session, |t| has_call(t, id)).unwrap_or(false)
        })
    })
}

/// Closes the open Execute sheet on unmodified Escape before session-level Escape handlers run.
pub fn on_key<S: TimelineHost>(s: &mut S, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    if ev.key != Key::Escape || ev.mods.shift || ev.mods.ctrl || ev.mods.alt || ev.mods.cmd {
        return false;
    }
    let open = is_open(s);
    if s.expanded().iter().any(|k| k.starts_with("execute-details:")) {
        let sid = s.active_session_id().map(str::to_owned);
        s.expanded_mut().retain_for(sid.as_deref(), |k| !k.starts_with("execute-details:"));
    }
    open
}

/// What the dialog shows, read from the call.
struct Details {
    id: String,
    code: String,
    output: String,
    error: Option<String>,
    status: ToolStatus,
    /// The Code Mode calls the script made (`metadata.toolCalls`).
    calls: Vec<NamedCall>,
}

/// The result zone's content, from what the script returned.
enum Shown {
    /// Nothing returned (yet): the code takes the result's place.
    Nothing,
    /// `Details::error`, in red.
    Error,
    Text(String),
    Json { text: String, limit: usize },
    /// A top-level array's item indices number the gutter.
    Tree { raw: String, lines: Rc<[TreeLine]> },
    Oversized { raw: String, first: String, last: String, bytes: usize },
}

#[derive(PartialEq, Eq)]
struct DetailsCacheKey {
    source: u64,
    session: String,
    transcript_version: u64,
    call_id: String,
    cols: usize,
}

/// Cached per-`(source, session, transcript_version, call_id, width)` extraction of `find`, the
/// result's layout and the zones' row counts, so an open details overlay never rescans
/// `t.messages`, decompresses `ColdStr` payloads or re-wraps text on every frame.
struct PreparedDetails {
    details: Details,
    shown: Shown,
    result_rows: usize,
    result_gutter_w: f32,
    result_cols: usize,
    code_rows: usize,
    code_gutter_w: f32,
    code_cols: usize,
}

/// Monospace columns that fit beside a `gutter_w` rail in `text_w` points of row width.
fn cols_at(text_w: f32, gutter_w: f32, ch: f32) -> usize {
    ((text_w - gutter_w) / ch).floor().max(20.0) as usize
}

/// Rail width for numbers up to `max`: `>= 36 pt`, wider for more digits.
fn gutter_for(max: usize, gutter_ch: f32) -> f32 {
    (12.0 + gutter_ch * max.to_string().len() as f32).max(GUTTER_MIN_W)
}

impl PreparedDetails {
    fn build(mut details: Details, text_w: f32, ch: f32, gutter_ch: f32) -> Self {
        let code_gutter_w = gutter_for(details.code.split('\n').count(), gutter_ch);
        let code_cols = cols_at(text_w, code_gutter_w, ch);
        let code_rows = wrapped_counts(&details.code, Some(code_cols)).1;
        let plain_cols = cols_at(text_w, 0.0, ch);
        let output = std::mem::take(&mut details.output);
        let (shown, result_rows, result_gutter_w) = match &details.error {
            Some(e) => (Shown::Error, wrapped_counts(e, Some(plain_cols)).1, 0.0),
            None if output.is_empty() => (Shown::Nothing, 0, 0.0),
            None => {
                let (result, rest) = sections(&output);
                let json = (result.len() <= MAX_JSON_FORMAT_BYTES && (result.starts_with('{') || result.starts_with('[')))
                    .then(|| serde_json::from_str::<Value>(result).ok())
                    .flatten();
                match json {
                    Some(v) if rest.is_none() && has_text(&v) => {
                        let items = v.as_array().map_or(0, Vec::len);
                        let gutter_w = if items > 0 { gutter_for(items - 1, gutter_ch) } else { 0.0 };
                        let lines = Rc::<[TreeLine]>::from(build_tree(&v, cols_at(text_w, gutter_w, ch)));
                        let rows = lines.len();
                        (Shown::Tree { raw: output, lines }, rows, gutter_w)
                    }
                    Some(v) => {
                        let pretty = serde_json::to_string_pretty(&v).unwrap_or_default();
                        let limit = pretty.len();
                        let text = match rest {
                            Some(r) => format!("{pretty}\n\n{r}"),
                            None => pretty,
                        };
                        let rows = wrapped_counts(&text, Some(plain_cols)).1;
                        (Shown::Json { text, limit }, rows, 0.0)
                    }
                    None => {
                        // A script that only logs has nothing before `Logs:`: the logs are the result.
                        let text = match rest {
                            Some(r) if result.is_empty() => r.to_owned(),
                            _ => output,
                        };
                        match Excerpt::new(&text) {
                            Excerpt::Whole(_) => {
                                let rows = wrapped_counts(&text, Some(plain_cols)).1;
                                (Shown::Text(text), rows, 0.0)
                            }
                            Excerpt::Ends { first, last, bytes } => {
                                let rows = wrapped_counts(first, Some(plain_cols)).1 + 1 + wrapped_counts(last, Some(plain_cols)).1;
                                let (first, last) = (first.to_owned(), last.to_owned());
                                (Shown::Oversized { raw: text, first, last, bytes }, rows, 0.0)
                            }
                        }
                    }
                }
            }
        };
        let result_cols = cols_at(text_w, result_gutter_w, ch);
        Self { details, shown, result_rows, result_gutter_w, result_cols, code_rows, code_gutter_w, code_cols }
    }

    /// The text the result zone's copy button copies.
    fn copy_text(&self) -> &str {
        match &self.shown {
            Shown::Nothing => "",
            Shown::Error => self.details.error.as_deref().unwrap_or(""),
            Shown::Text(t) | Shown::Json { text: t, .. } => t,
            Shown::Tree { raw, .. } | Shown::Oversized { raw, .. } => raw,
        }
    }
}

/// Whether a JSON result hides text: a string with a line break or longer than a short line.
fn has_text(v: &Value) -> bool {
    match v {
        Value::String(s) => s.contains('\n') || s.chars().count() > TEXT_IN_JSON_CHARS,
        Value::Array(a) => a.iter().any(has_text),
        Value::Object(o) => o.values().any(has_text),
        _ => false,
    }
}

struct DetailsCacheEntry {
    key: DetailsCacheKey,
    prepared: Option<Rc<PreparedDetails>>,
}

thread_local! {
    static DETAILS_CACHE: RefCell<Option<DetailsCacheEntry>> = const { RefCell::new(None) };
    static DETAILS_REST_HOOK: Cell<bool> = const { Cell::new(false) };
}

fn clear_details_cache() {
    let _ = DETAILS_CACHE.try_with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut() {
            *slot = None;
        }
    });
}

fn ensure_details_rest_hook() {
    DETAILS_REST_HOOK.with(|done| {
        if !done.get() {
            done.set(true);
            rune::register_thread_rest_hook(clear_details_cache);
        }
    });
}

fn cached_has_call(source: u64, session: &str, transcript_version: u64, id: &str) -> Option<bool> {
    DETAILS_CACHE.with(|cell| {
        let Ok(slot) = cell.try_borrow() else { return None };
        let entry = slot.as_ref()?;
        let matches = entry.key.source == source
            && entry.key.transcript_version == transcript_version
            && entry.key.session == session
            && entry.key.call_id == id;
        matches.then(|| entry.prepared.is_some())
    })
}

struct Metrics {
    text_w: f32,
    ch: f32,
    gutter_ch: f32,
}

fn resolve_prepared<S: TimelineHost>(s: &S, session: &str, id: &str, m: &Metrics) -> Option<Rc<PreparedDetails>> {
    ensure_details_rest_hook();
    let cols = cols_at(m.text_w, 0.0, m.ch);
    let build = |d: Details| Rc::new(PreparedDetails::build(d, m.text_w, m.ch, m.gutter_ch));
    let source = s.transcript_source_id();
    let Some(transcript_version) = s.transcript_version(session).filter(|_| source != 0) else {
        return s.with_transcript(session, |t| find(t, id)).flatten().map(build);
    };
    let hit = DETAILS_CACHE.with(|cell| {
        let Ok(slot) = cell.try_borrow() else { return None };
        let entry = slot.as_ref()?;
        let matches = entry.key.source == source
            && entry.key.transcript_version == transcript_version
            && entry.key.session == session
            && entry.key.call_id == id
            && entry.key.cols == cols;
        matches.then(|| entry.prepared.clone())
    });
    if let Some(cached) = hit {
        return cached;
    }
    let prepared = s.with_transcript(session, |t| find(t, id)).flatten().map(build);
    DETAILS_CACHE.with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut() {
            *slot = Some(DetailsCacheEntry {
                key: DetailsCacheKey { source, session: session.to_owned(), transcript_version, call_id: id.to_owned(), cols },
                prepared: prepared.clone(),
            });
        }
    });
    prepared
}

/// The open dialog, over the whole window: a scrim, and the Editor Sheet dialog.
pub fn overlay<S: TimelineHost>(s: &S, p: &Pal, cx: &Cx<S>) -> Vec<El> {
    let Some(session) = s.active_session_id() else {
        clear_details_cache();
        return Vec::new();
    };
    let [win_w, win_h] = cx.layout_size("zoomed").or_else(|| cx.layout_size("window")).unwrap_or([1280.0, 820.0]);
    let size = crate::dialog::DialogSize::Large;
    let (w, max_dialog_h) = (size.width(win_w), size.height(win_h));
    let m = Metrics {
        text_w: w - CODE_PL - CODE_PR - BAR_GUTTER,
        ch: rune::text::measure("0", &[], CODE_FONT, None).0,
        gutter_ch: rune::text::measure("0", &[], GUTTER_FONT, None).0,
    };
    let prefix = format!("execute-details:{session}:");
    let Some((id, prep)) = s.expanded().iter().find_map(|k| {
        let id = k.strip_prefix(&prefix)?;
        let prep = resolve_prepared(s, session, id, &m)?;
        Some((id.to_owned(), prep))
    }) else {
        clear_details_cache();
        return Vec::new();
    };
    let id = id.as_str();
    let d = &prep.details;
    let (sp, hairline) = (SheetPal::new(p), border_width(0.5));
    let close = move |s: &mut S| {
        let sid = s.active_session_id().map(str::to_owned);
        s.expanded_mut().retain_for(sid.as_deref(), |k| !k.starts_with("execute-details:"));
    };

    let natural_h = |rows: usize| 2.0 * PAD_Y + rows as f32 * LINE_H;
    let has_result = !matches!(prep.shown, Shown::Nothing);
    let has_code = !d.code.is_empty();
    let code_key = format!("execute-details-code:{session}:{id}");
    let calls_key = format!("execute-details-calls:{session}:{id}");
    let call_prefix = format!("execute-details-call:{session}:{id}:");
    let code_open = has_code && (!has_result || s.expanded().contains(&code_key));
    let calls_row = has_result && d.calls.len() >= 2;
    let calls_open = calls_row && s.expanded().contains(&calls_key);

    let folds = usize::from(has_result && has_code) + usize::from(calls_row);
    let avail = max_dialog_h - HEADER_H - hairline - folds as f32 * (FOLD_H + hairline);
    let calls_h = calls_open.then(|| calls::natural_h(s, &call_prefix, &d.calls).min((avail * 0.4).floor()));
    let avail = avail - calls_h.map_or(0.0, |h| h + hairline);
    let result_natural = natural_h(prep.result_rows) + if matches!(prep.shown, Shown::Oversized { .. }) { OVERSIZED_BANNER_H } else { 0.0 };
    let code_natural = natural_h(prep.code_rows);
    let (result_h, code_h) = match (has_result, code_open) {
        (false, _) => (0.0, avail),
        (true, false) => (avail, 0.0),
        (true, true) => split_height(avail - hairline, result_natural, code_natural),
    };

    let rule = |key: &'static str| el().key(key).w_full().h(hairline).fill(p.border);
    // The clip goes on a child: on the card it would clip the card's own shadow too.
    let mut body = col()
        .w_full()
        .shrink()
        .min_h(0.0)
        .clip_rounded(RADIUS)
        .child(build_header(p, &sp, d, close))
        .child(rule("head-rule"));

    if has_result {
        let is_error = matches!(prep.shown, Shown::Error);
        let content = match &prep.shown {
            Shown::Nothing => unreachable!("has_result"),
            Shown::Error => ZoneContent::Ink { raw: d.error.as_deref().unwrap_or(""), color: p.danger },
            Shown::Text(t) => ZoneContent::Plain(t),
            Shown::Json { text, limit } if *limit <= MAX_SYNTAX_BYTES => ZoneContent::Syntax { raw: text, lang: "json", limit: *limit },
            Shown::Json { text, .. } => ZoneContent::Plain(text),
            Shown::Tree { lines, .. } => ZoneContent::Tree(lines),
            Shown::Oversized { first, last, bytes, .. } => ZoneContent::Oversized(Box::new(OversizedZone {
                session: session.to_owned(),
                call_id: id.to_owned(),
                first: first.clone(),
                last: last.clone(),
                bytes: *bytes,
            })),
        };
        body = body.child(zone(
            s,
            p,
            &sp,
            ZoneSpec {
                dialog_w: w, max_h: result_h, natural_h: result_natural, gutter_w: prep.result_gutter_w, hairline,
                wrap: prep.result_cols, ch: m.ch, id: &d.id,
                part: if is_error { "error" } else { "output" },
                region_label: if is_error { opencode_i18n::t!("ui.tool.execute.error") } else { opencode_i18n::t!("ui.tool.execute.output") },
                copy_text: prep.copy_text(),
                copy_label: if is_error { opencode_i18n::t!("ui.toolErrorCard.copyError") } else { opencode_i18n::t!("ui.tool.execute.copyOutput") },
                is_error,
            },
            content,
        ));
        if has_code {
            body = body.child(rule("code-rule")).child(fold_row::<S>(p, &sp, "code-fold", opencode_i18n::t!("ui.tool.execute.code"), code_open, code_key));
        }
    }

    if code_open {
        body = body.child(rule("code-zone-rule")).child(zone(
            s,
            p,
            &sp,
            ZoneSpec {
                dialog_w: w, max_h: code_h, natural_h: code_natural, gutter_w: prep.code_gutter_w, hairline,
                wrap: prep.code_cols, ch: m.ch, id: &d.id, part: "code", region_label: opencode_i18n::t!("ui.tool.execute.code"),
                copy_text: &d.code, copy_label: opencode_i18n::t!("ui.tool.execute.copyCode"), is_error: false,
            },
            if d.code.len() <= MAX_SYNTAX_BYTES {
                ZoneContent::Syntax { raw: &d.code, lang: "js", limit: d.code.len() }
            } else {
                ZoneContent::Plain(&d.code)
            },
        ));
    }

    if calls_row {
        body = body.child(rule("calls-rule")).child(fold_row::<S>(p, &sp, "calls-fold", opencode_i18n::t!("rune.execute.calls"), calls_open, calls_key));
        if let Some(h) = calls_h {
            body = body.child(rule("calls-list-rule")).child(calls::list(s, p, &sp, &call_prefix, &d.calls, h));
        }
    }

    let scrim_t = crate::dialog::scrim_transition();
    let sheet_t = if s.reduced_motion() { scrim_t } else { crate::dialog::transition() };

    let sheet = col()
        .key("execute-dialog")
        .role("dialog")
        .label_static(opencode_i18n::t!("ui.tool.execute"))
        .absolute(((win_w - w) * 0.5).max(0.0), size.top(win_h))
        .w(w)
        .max_h(max_dialog_h)
        .radius(RADIUS)
        .fill(sp.chrome)
        .elevate(sp.elevation)
        .motion(Spring::NONE)
        .transition(sheet_t)
        .modal(true, close)
        .raise()
        .child(body);

    let scrim = el().key("execute-scrim").absolute(0.0, 0.0).w_full().h_full().fill(sp.scrim).transition(scrim_t);
    vec![scrim, sheet]
}

/// A `Code` or `Calls` row: a chevron and its label, toggling `toggle` in the reader's state.
fn fold_row<S: TimelineHost>(p: &Pal, sp: &SheetPal, key: &'static str, label: &'static str, open: bool, toggle: String) -> El {
    let glyph = if open { &rune_theme_opencode::icons::CHEVRON_DOWN } else { &rune_theme_opencode::icons::CHEVRON_RIGHT };
    row()
        .key(key).role("button").expanded(open).label_static(label)
        .w_full().h(FOLD_H).px(12.0).gap(8.0).center_y().fill(sp.chrome)
        .focus_default(p).hover(p.hover).press(p.pressed).hover_motion(INSTANT, INSTANT)
        .on_press(move |s: &mut S, _: &mut Tx| {
            let expanded = s.expanded_mut();
            if !expanded.remove(&toggle) {
                expanded.insert(toggle.clone());
            }
        })
        .child(el().w(14.0).center().child(icon(glyph, 12.0).color(p.icon_muted)))
        .child(text(label).font(STATUS_FONT).color(p.text))
}

fn build_header<S: TimelineHost>(p: &Pal, sp: &SheetPal, d: &Details, close: impl Fn(&mut S) + 'static) -> El {
    let named = calls::named(&d.calls).map(|c| {
        let ink = if c.failed { p.danger } else { p.muted };
        let mut call = row().key("named-call").gap(8.0).center_y().shrink().min_w(0.0)
            .child(text(c.tool.to_string()).font(TOOL_CODE).color(ink));
        if let Some(t) = c.title.as_deref() {
            call = call.child(text(t.to_owned()).font(TOOL_CODE).color(if c.failed { p.danger } else { p.faint }).truncate_fade().shrink().min_w(0.0));
        }
        call
    });
    let running = (d.error.is_none() && matches!(d.status, ToolStatus::Running | ToolStatus::Pending)).then(|| {
        row().key("status-running").gap(5.0).center_y()
            .child(activity_ring_sized(p, 13.0))
            .child(text(opencode_i18n::t!("ui.tool.execute.running")).font(STATUS_FONT).color(p.muted))
    });

    row()
        .key("header").w_full().h(HEADER_H).pl(12.0).pr(9.0).gap(10.0).center_y().fill(sp.chrome)
        .child(text(opencode_i18n::t!("ui.tool.execute")).key("title").font(TITLE_FONT).color(p.text))
        .children(named)
        .children(running)
        .child(el().grow(1.0))
        .child(
            row()
                .key("close").role("button").label_static(opencode_i18n::t!("ui.common.close"))
                .help(opencode_i18n::t!("ui.common.close")).size(20.0, 20.0).center().radius(4.0)
                .focus_default(p).hover_group_focus().hover(p.hover).press(p.pressed).hover_motion(INSTANT, INSTANT)
                .on_press(move |s: &mut S, _: &mut Tx| {
                    close(s);
                })
                .child(icon(&rune_theme_opencode::icons::CLOSE, 16.0).color(p.icon_muted).group_color(p.icon)),
        )
}

/// Splits `execute` output into the returned value and its trailing `Warnings:` / `Logs:`
/// sections (`packages/util/src/execute-output.ts`). A script that only logs has nothing before
/// `Logs:`, so a leading one counts too; leading `Warnings:` keep their label, being diagnostics
/// rather than output.
fn sections(output: &str) -> (&str, Option<&str>) {
    if let Some(body) = output.strip_prefix("Logs:\n") {
        return ("", Some(body.trim()));
    }
    let split_at = output.find("\n\nWarnings:\n").into_iter().chain(output.find("\n\nLogs:\n")).min();
    match split_at {
        Some(at) => (&output[..at], Some(output[at..].trim())),
        None => (output, None),
    }
}

/// Pretty-prints compact JSON results from Code Mode `execute` output while preserving any
/// trailing `Warnings:` / `Logs:` section, returning the byte length of the JSON prefix when
/// valid JSON was formatted.
pub(super) fn format_execute_output(output: &str) -> (String, Option<usize>) {
    let (result, rest) = sections(output);
    let pretty = (result.starts_with('{') || result.starts_with('['))
        .then(|| serde_json::from_str::<Value>(result).ok())
        .flatten()
        .and_then(|v| serde_json::to_string_pretty(&v).ok());
    let json_len = pretty.as_ref().map(String::len);
    let head = pretty.as_deref().unwrap_or(result);
    let text = match rest {
        Some(r) if head.is_empty() => r.to_owned(),
        Some(r) => format!("{head}\n\n{r}"),
        None => head.to_owned(),
    };
    (text, json_len)
}

pub(super) fn assistant_parts(t: &opencode_kit::model::Transcript) -> impl Iterator<Item = &Part> {
    t.messages
        .iter()
        .filter_map(|m| match m {
            Message::Assistant(a) => Some(&a.parts),
            Message::Note { step, .. } => Some(&step.parts),
            _ => None,
        })
        .flatten()
}

fn assistant_parts_rev(t: &opencode_kit::model::Transcript) -> impl Iterator<Item = &Part> {
    t.messages
        .iter()
        .rev()
        .filter_map(|m| match m {
            Message::Assistant(a) => Some(&a.parts),
            Message::Note { step, .. } => Some(&step.parts),
            _ => None,
        })
        .flat_map(|parts| parts.iter().rev())
}

fn has_call(t: &opencode_kit::model::Transcript, id: &str) -> bool {
    assistant_parts_rev(t).any(|part| matches!(part, Part::Tool(tool) if &*tool.id == id))
}

/// Call `id` of the transcript, as the dialog shows it.
fn find(t: &opencode_kit::model::Transcript, id: &str) -> Option<Details> {
    let norm = |s: &str| s.replace("\r\n", "\n").replace('\r', "\n");
    assistant_parts_rev(t).find_map(|part| match part {
        Part::Tool(tool) if &*tool.id == id => {
            let (status, payload) = (&tool.status, &tool.payload);
            let c = Call::from_payload(id, &tool.name, status, payload);
            let error = super::execute::error(&c).map(|e| norm(&e));
            let output = if *status != ToolStatus::Completed || error.is_some() {
                String::new()
            } else {
                let t = norm(&super::plain::clean(&super::output(&c))).trim_end().to_owned();
                if t.is_empty() || t == "undefined" { String::new() } else { t }
            };
            let code = norm(payload.input()["code"].as_str().unwrap_or("")).trim_end().to_owned();
            let calls = calls::parse(&payload.raw_metadata());
            Some(Details { id: id.to_owned(), code, output, error, status: status.clone(), calls })
        }
        _ => None,
    })
}