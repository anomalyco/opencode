//! Execute's View code sheet (`ExecuteDetails`): an Editor Sheet (`10 pt` corners, `38 pt` header
//! with exception-only status, continuous `36 pt` left gutter rail with `1, 2…` on code, `↪` on
//! split >4 KB continuation chunks, and `→` / `!` on output/error, horizontal scroll, independent
//! per-zone scrolling, top-right hover-reveal copy icon with soft backdrop, and passive
//! triple-click-to-copy). Escape or a click outside closes it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use opencode_kit::model::{Message, Part, ToolStatus};
use rune::{Color, Cx, Direction, El, Key, KeyEvent, Shadow, Spring, TextStyle, Tx, col, el, icon, row, text};

use super::Call;
use super::log::Excerpt;
use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::{Elevate as _, Pal};
use crate::scroller::{Bar, GUTTER as BAR_GUTTER, border_width, native_bar, scroller};
use crate::style::{CODE, HOVER_FADE, INSTANT, activity_ring_sized, hover_none};

mod lines;

use lines::{LineLayout, build_lines, build_oversized_preview, oversized_banner};

const RADIUS: f32 = 10.0;
const HEADER_H: f32 = 38.0;
const GUTTER_MIN_W: f32 = 36.0;
const LINE_H: f32 = 22.0;
const PAD_Y: f32 = 7.0;
const OVERSIZED_BANNER_H: f32 = 28.0;
const CODE_PL: f32 = 14.0;
const CODE_PR: f32 = 38.0;

const MAX_JSON_FORMAT_BYTES: usize = 256 * 1024;
const MAX_SYNTAX_BYTES: usize = 64 * 1024;
const MAX_SHAPED_LINE_BYTES: usize = 4096;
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
}

#[derive(PartialEq, Eq)]
struct DetailsCacheKey {
    source: u64,
    session: String,
    transcript_version: u64,
    call_id: String,
}

enum SecondLayout {
    Normal { vis_rows: usize },
    Oversized { first: String, last: String, bytes: usize, vis_rows: usize },
}

/// Cached per-`(source, session, transcript_version, call_id)` extraction of `find`,
/// pretty-printed JSON output, and `line_counts` so an open details overlay never rescans
/// `t.messages` or decompresses `ColdStr` payloads on every frame.
struct PreparedDetails {
    details: Details,
    formatted_out: String,
    json_bytes: Option<usize>,
    code_phys: usize,
    code_vis: usize,
    second_phys: usize,
    second_layout: Option<SecondLayout>,
}

impl PreparedDetails {
    fn build(details: Details) -> Self {
        let (formatted_out, json_bytes) = if details.error.is_none()
            && !details.output.is_empty()
            && details.output.len() <= MAX_JSON_FORMAT_BYTES
        {
            format_execute_output(&details.output)
        } else {
            (String::new(), None)
        };
        let shown_out = if formatted_out.is_empty() {
            details.output.as_str()
        } else {
            formatted_out.as_str()
        };
        let (code_phys, code_vis) = line_counts(&details.code);
        let (second_phys, second_layout) = match &details.error {
            Some(e) => {
                let (phys, vis) = line_counts(e);
                (phys, Some(SecondLayout::Normal { vis_rows: vis }))
            }
            None if !shown_out.is_empty() => match Excerpt::new(shown_out) {
                Excerpt::Whole(t) => {
                    let (phys, vis) = line_counts(t);
                    (phys, Some(SecondLayout::Normal { vis_rows: vis }))
                }
                Excerpt::Ends { first, last, bytes } => {
                    let (_, vis_first) = line_counts(first);
                    let (_, vis_last) = line_counts(last);
                    (
                        1,
                        Some(SecondLayout::Oversized {
                            first: first.to_owned(),
                            last: last.to_owned(),
                            bytes,
                            vis_rows: vis_first + 1 + vis_last,
                        }),
                    )
                }
            },
            None => (0, None),
        };
        Self { details, formatted_out, json_bytes, code_phys, code_vis, second_phys, second_layout }
    }

    fn shown_out(&self) -> &str {
        if self.formatted_out.is_empty() { self.details.output.as_str() } else { self.formatted_out.as_str() }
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

fn resolve_prepared<S: TimelineHost>(s: &S, session: &str, id: &str) -> Option<Rc<PreparedDetails>> {
    ensure_details_rest_hook();
    let source = s.transcript_source_id();
    let Some(transcript_version) = s.transcript_version(session).filter(|_| source != 0) else {
        return s.with_transcript(session, |t| find(t, id)).flatten().map(|d| Rc::new(PreparedDetails::build(d)));
    };
    let hit = DETAILS_CACHE.with(|cell| {
        let Ok(slot) = cell.try_borrow() else { return None };
        let entry = slot.as_ref()?;
        let matches = entry.key.source == source
            && entry.key.transcript_version == transcript_version
            && entry.key.session == session
            && entry.key.call_id == id;
        matches.then(|| entry.prepared.clone())
    });
    if let Some(cached) = hit {
        return cached;
    }
    let prepared = s.with_transcript(session, |t| find(t, id)).flatten().map(|d| Rc::new(PreparedDetails::build(d)));
    DETAILS_CACHE.with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut() {
            *slot = Some(DetailsCacheEntry {
                key: DetailsCacheKey {
                    source,
                    session: session.to_owned(),
                    transcript_version,
                    call_id: id.to_owned(),
                },
                prepared: prepared.clone(),
            });
        }
    });
    prepared
}

/// Calibrated Editor Sheet surface tokens across Default (`oc-2`) and custom themes. Every zone
/// and gutter fill is resolved opaque so `sticky_left` rails and hover copy backdrops never bleed.
struct SheetPal {
    scrim: Color,
    bg: Color,
    gutter: Color,
    gutter_rule: Color,
    err_bg: Color,
    err_gutter: Color,
    err_gutter_rule: Color,
    elevation: [Shadow; 4],
}

impl SheetPal {
    fn new(p: &Pal) -> Self {
        let mixer = if p.dark { Color::WHITE } else { Color::BLACK };
        let bg = p.code_bg;
        let gutter = crate::palette::over(bg, mixer, if p.dark { 0.035 } else { 0.03 });
        let gutter_rule = opencode_ui::palette::flat(if p.forced { p.border } else { p.border_muted }, gutter);
        let err_bg = opencode_ui::palette::over(bg, p.danger, if p.dark { 0.10 } else { 0.06 });
        let err_gutter = opencode_ui::palette::over(err_bg, p.danger, if p.dark { 0.08 } else { 0.06 });
        let err_rule = p.danger_border.alpha(if p.forced { 0.80 } else { 0.45 });
        Self {
            scrim: p.scrim.alpha((p.scrim.a * 0.65).clamp(0.18, 0.45)),
            bg,
            gutter,
            gutter_rule,
            err_bg,
            err_gutter,
            err_gutter_rule: opencode_ui::palette::flat(err_rule, err_gutter),
            elevation: p.overlay,
        }
    }
}

/// Independent per-zone scroll height budgets inside `max_dialog_h`.
///
/// When only Code is present (`second_natural` is `None`), Code gets the full body budget.
/// When one zone fits within half of the available body height, it takes its exact natural height
/// and the sibling gets all remaining height (`avail - short`) with no artificial cap, avoiding
/// any height jump when a running script finishes with a short result. Only when both zones exceed
/// `half` do they split `avail` evenly.
fn zone_height_budget(
    max_dialog_h: f32,
    hairline: f32,
    code_natural: f32,
    second_natural: Option<f32>,
) -> (f32, f32) {
    let min_zone = LINE_H + 2.0 * PAD_Y;
    let Some(on) = second_natural else {
        return ((max_dialog_h - HEADER_H - hairline).max(min_zone), 0.0);
    };
    let avail = (max_dialog_h - HEADER_H - 2.0 * hairline).max(2.0 * min_zone);
    let half = (avail * 0.5).floor();
    if code_natural <= half {
        (code_natural, (avail - code_natural).max(min_zone))
    } else if on <= half {
        ((avail - on).max(min_zone), on)
    } else {
        (half, avail - half)
    }
}

/// Counts `(physical_lines, visual_rows)` in `raw`, splitting any physical line longer than
/// [`MAX_SHAPED_LINE_BYTES`] on UTF-8 char boundaries so oversized single-line payloads wrap into
/// readable continuation rows without dropping bytes.
fn line_counts(raw: &str) -> (usize, usize) {
    let (mut phys, mut vis) = (0usize, 0usize);
    for line in raw.split('\n') {
        phys += 1;
        if line.len() <= MAX_SHAPED_LINE_BYTES {
            vis += 1;
        } else {
            let mut cur = 0;
            while cur < line.len() {
                let next = line.floor_char_boundary((cur + MAX_SHAPED_LINE_BYTES).min(line.len()));
                cur = if next > cur { next } else { line.ceil_char_boundary(cur + 1) };
                vis += 1;
            }
        }
    }
    (phys, vis)
}

/// The open dialog, over the whole window: a scrim, and the Editor Sheet dialog.
pub fn overlay<S: TimelineHost>(s: &S, p: &Pal, cx: &Cx<S>) -> Vec<El> {
    let Some(session) = s.active_session_id() else {
        clear_details_cache();
        return Vec::new();
    };
    let prefix = format!("execute-details:{session}:");
    let Some((id, prep)) = s.expanded().iter().find_map(|k| {
        let id = k.strip_prefix(&prefix)?;
        let prep = resolve_prepared(s, session, id)?;
        Some((id.to_owned(), prep))
    }) else {
        clear_details_cache();
        return Vec::new();
    };
    let id = id.as_str();
    let d = &prep.details;
    let [win_w, win_h] = cx.layout_size("zoomed").or_else(|| cx.layout_size("window")).unwrap_or([1280.0, 820.0]);
    let size = crate::dialog::DialogSize::Large;
    let (w, max_dialog_h) = (size.width(win_w), size.height(win_h));
    let (sp, hairline) = (SheetPal::new(p), border_width(0.5));
    let close = move |s: &mut S| { let sid = s.active_session_id().map(str::to_owned); s.expanded_mut().retain_for(sid.as_deref(), |k| !k.starts_with("execute-details:")); };

    let json_bytes = prep.json_bytes;
    let shown_out = prep.shown_out();
    let natural_rows_h = |vis_rows: usize| 2.0 * PAD_Y + vis_rows as f32 * LINE_H;
    let (code_phys, code_natural) = (prep.code_phys, natural_rows_h(prep.code_vis));
    let second_phys = prep.second_phys;
    let second_natural = prep.second_layout.as_ref().map(|layout| match layout {
        SecondLayout::Normal { vis_rows } => natural_rows_h(*vis_rows),
        SecondLayout::Oversized { vis_rows, .. } => OVERSIZED_BANNER_H + natural_rows_h(*vis_rows),
    });

    // One shared gutter width across Code and Output/Error (`>= 36 pt`) so the vertical divider
    // runs in a single unbroken column from header to bottom edge.
    let digits = code_phys.max(second_phys).to_string().len();
    let gutter_ch = rune::text::measure("0", &[], GUTTER_FONT, None).0;
    let gutter_w = (12.0 + gutter_ch * digits.max(1) as f32).max(GUTTER_MIN_W);

    let (code_max_h, out_max_h) = zone_height_budget(max_dialog_h, hairline, code_natural, second_natural);

    // The clip goes on a child: on the card it would clip the card's own shadow too.
    let mut body = col()
        .w_full()
        .shrink()
        .min_h(0.0)
        .clip_rounded(RADIUS)
        .child(build_header(p, &sp, d, close))
        .child(el().key("head-rule").w_full().h(hairline).fill(p.border))
        .child(zone(
            s,
            p,
            &sp,
            ZoneSpec {
                dialog_w: w, max_h: code_max_h, natural_h: code_natural, gutter_w, hairline,
                id: &d.id, part: "code", region_label: opencode_i18n::t!("ui.tool.execute.code"),
                copy_text: &d.code, copy_label: opencode_i18n::t!("ui.tool.execute.copyCode"),
                lead_glyph: None, is_error: false,
            },
            if d.code.len() <= MAX_SYNTAX_BYTES {
                ZoneContent::Syntax { raw: &d.code, lang: "js", limit: d.code.len() }
            } else {
                ZoneContent::Plain(&d.code)
            },
        ));

    if let Some((err, nat_h)) = d.error.as_ref().zip(second_natural) {
        body = body.child(el().key("zone-rule").w_full().h(hairline).fill(p.border)).child(zone(
            s,
            p,
            &sp,
            ZoneSpec {
                dialog_w: w, max_h: out_max_h, natural_h: nat_h, gutter_w, hairline,
                id: &d.id, part: "error", region_label: opencode_i18n::t!("ui.tool.execute.error"),
                copy_text: err, copy_label: opencode_i18n::t!("ui.toolErrorCard.copyError"),
                lead_glyph: Some("!"), is_error: true,
            },
            ZoneContent::Ink { raw: err, color: p.danger },
        ));
    } else if let (Some(nat_h), Some(layout)) = (second_natural, prep.second_layout.as_ref()) {
        let content = match layout {
            SecondLayout::Normal { .. } => {
                if let Some(limit) = json_bytes.filter(|&n| n <= MAX_SYNTAX_BYTES) {
                    ZoneContent::Syntax { raw: shown_out, lang: "json", limit }
                } else if json_bytes.is_none() && second_phys <= 2 && shown_out.len() <= 64 {
                    ZoneContent::Ink { raw: shown_out, color: p.term_fg }
                } else {
                    ZoneContent::Plain(shown_out)
                }
            }
            SecondLayout::Oversized { first, last, bytes, .. } => ZoneContent::Oversized(Box::new(OversizedZone {
                session: session.to_owned(),
                call_id: id.to_owned(),
                first: first.clone(),
                last: last.clone(),
                bytes: *bytes,
            })),
        };
        body = body.child(el().key("zone-rule").w_full().h(hairline).fill(p.border)).child(zone(
            s,
            p,
            &sp,
            ZoneSpec {
                dialog_w: w, max_h: out_max_h, natural_h: nat_h, gutter_w, hairline,
                id: &d.id, part: "output", region_label: opencode_i18n::t!("ui.tool.execute.output"),
                copy_text: shown_out, copy_label: opencode_i18n::t!("ui.tool.execute.copyOutput"),
                lead_glyph: Some("→"), is_error: false,
            },
            content,
        ));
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
        .fill(sp.bg)
        .elevate(sp.elevation)
        .motion(Spring::NONE)
        .transition(sheet_t)
        .modal(true, close)
        .raise()
        .child(body);

    let scrim = el().key("execute-scrim").absolute(0.0, 0.0).w_full().h_full().fill(sp.scrim).transition(scrim_t);
    vec![scrim, sheet]
}

fn build_header<S: TimelineHost>(p: &Pal, sp: &SheetPal, d: &Details, close: impl Fn(&mut S) + 'static) -> El {
    let exception = if d.error.is_some() {
        Some(
            row().key("status-failed").gap(5.0).center_y()
                .child(el().size(6.0, 6.0).radius(3.0).fill(p.danger))
                .child(text(opencode_i18n::t!("ui.toolErrorCard.failed")).font(STATUS_FONT).color(p.danger)),
        )
    } else if matches!(d.status, ToolStatus::Running | ToolStatus::Pending) {
        Some(
            row().key("status-running").gap(5.0).center_y()
                .child(activity_ring_sized(p, 13.0))
                .child(text(opencode_i18n::t!("ui.tool.execute.running")).font(STATUS_FONT).color(p.muted)),
        )
    } else {
        None
    };

    row()
        .key("header").w_full().h(HEADER_H).pl(12.0).pr(9.0).gap(8.0).center_y().fill(sp.gutter)
        .child(text(opencode_i18n::t!("ui.tool.execute")).key("title").font(TITLE_FONT).color(p.text))
        .children(exception)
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

struct ZoneSpec<'a> {
    dialog_w: f32,
    max_h: f32,
    natural_h: f32,
    gutter_w: f32,
    hairline: f32,
    id: &'a str,
    part: &'static str,
    region_label: &'static str,
    copy_text: &'a str,
    copy_label: &'static str,
    lead_glyph: Option<&'static str>,
    is_error: bool,
}

struct OversizedZone {
    session: String,
    call_id: String,
    first: String,
    last: String,
    bytes: usize,
}

enum ZoneContent<'a> {
    Plain(&'a str),
    Syntax { raw: &'a str, lang: &'static str, limit: usize },
    Ink { raw: &'a str, color: Color },
    Oversized(Box<OversizedZone>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<ZoneContent<'_>>() == 48);

fn zone<S: TimelineHost>(s: &S, p: &Pal, sp: &SheetPal, spec: ZoneSpec<'_>, content: ZoneContent<'_>) -> El {
    let band_bg = if spec.is_error { sp.err_bg } else { sp.bg };
    let rail_bg = if spec.is_error { sp.err_gutter } else { sp.gutter };
    let rail_rule = if spec.is_error { sp.err_gutter_rule } else { sp.gutter_rule };
    let num_ink = if spec.is_error { p.danger } else { p.faint };
    let layout = LineLayout {
        dialog_w: spec.dialog_w, gutter_w: spec.gutter_w, hairline: spec.hairline,
        rail_bg, rail_rule, num_ink, lead_glyph: spec.lead_glyph, sticky_gutter: false,
    };

    let overflows_y = spec.natural_h - spec.max_h > 0.5;
    let copy_right = BAR_GUTTER + 2.0;
    let bg_right = if overflows_y { -(copy_right - BAR_GUTTER) } else { -copy_right };

    let copy_key = format!("copy-execute-{}-{}", spec.id, spec.part);
    let done = crate::copied::is_copied(s, &copy_key);

    let rail_underlay = el()
        .key("rail-bg").pin(Some(0.0), Some(0.0), None, Some(0.0)).w(spec.gutter_w).fill(rail_bg).inert()
        .child(el().pin(None, Some(0.0), Some(0.0), Some(0.0)).w(spec.hairline).fill(rail_rule).inert());

    let (top_banner, scroll_body, viewport_max_h, overflows_x, allow_triple) = match content {
        ZoneContent::Plain(raw) => {
            let (rows, min_w) = build_lines::<S>(p, raw, None, None, layout);
            (None, rows, spec.max_h, min_w - spec.dialog_w > 0.5, true)
        }
        ZoneContent::Syntax { raw, lang, limit } => {
            let (rows, min_w) = build_lines::<S>(p, raw, Some((lang, limit)), None, layout);
            (None, rows, spec.max_h, min_w - spec.dialog_w > 0.5, true)
        }
        ZoneContent::Ink { raw, color } => {
            let (rows, min_w) = build_lines::<S>(p, raw, None, Some(color), layout);
            (None, rows, spec.max_h, min_w - spec.dialog_w > 0.5, true)
        }
        ZoneContent::Oversized(ov) => {
            let banner = oversized_banner::<S>(p, &ov.session, &ov.call_id, ov.bytes, layout);
            let (rows, min_w) = build_oversized_preview(p, &ov.first, &ov.last, layout);
            let vp_h = (spec.max_h - OVERSIZED_BANNER_H).max(LINE_H + 2.0 * PAD_Y);
            (Some(banner), rows, vp_h, min_w - spec.dialog_w > 0.5, false)
        }
    };

    let mut viewport = col()
        .w_full().max_h(viewport_max_h).shrink().min_h(0.0)
        .focusable(true).tab_index(-1).no_focus_ring().role("region").label_static(spec.region_label);

    if allow_triple {
        let (copy_key, copied) = (copy_key.clone(), spec.copy_text.to_owned());
        viewport = viewport.on_any_press(move |s: &mut S, btn, pe, tx| {
            let inside = (0.0..=pe.w).contains(&pe.x) && (0.0..=pe.h).contains(&pe.y);
            let on_copy_btn = pe.x >= pe.w - (copy_right + 26.0) && pe.y <= 32.0;
            let on_v_bar = overflows_y && pe.x >= pe.w - BAR_GUTTER;
            let on_h_bar = overflows_x && pe.x >= spec.gutter_w && pe.y >= pe.h - BAR_GUTTER;
            if !inside || on_copy_btn || on_v_bar || on_h_bar {
                tx.live_only();
                return;
            }
            crate::copied::observe_zone_press(s, &copy_key, btn, [pe.window_x, pe.window_y], &copied, tx);
        });
    }

    let scroll_key = format!("execute-scroll-{}-{}", spec.id, spec.part);
    let scrolled = scroller(scroll_key)
        .scroll_xy()
        .horizontal_track_offset(spec.gutter_w)
        .bar(Bar::Styled(native_bar(p)))
        .build::<S>(p, viewport, scroll_body);

    let glyph = crate::copied::glyph(s, &copy_key, 14.0, if done { p.success } else { p.icon_muted });
    let button = crate::copied::icon_button::<S>(
        p, "copy", copy_key, done, spec.copy_label, true, glyph, spec.copy_text.to_owned(),
    )
    .hover_group_focus();

    let backdrop = el()
        .key("copy-bg").pin(Some(-28.0), Some(-6.0), Some(bg_right), Some(-6.0))
        .clip_fade_linear(28.0, 0.0, 0.0, 6.0).inert()
        .child(el().w_full().h_full().fill(band_bg));
    let idle = if done || hover_none() { 1.0 } else { 0.0 };
    let copy_holder = el()
        .key("copy-holder").size(24.0, 24.0).pin(None, Some(6.0), Some(copy_right), None)
        .group_opacity(idle, 1.0).child(backdrop).child(button);

    col()
        .key(spec.part).dir(Direction::Ltr).w_full().fill(band_bg)
        .hover_group_focus().hover_motion(HOVER_FADE, HOVER_FADE)
        .child(rail_underlay)
        .children(top_banner)
        .child(scrolled)
        .child(copy_holder)
}

/// Pretty-prints compact JSON results from Code Mode `execute` output while preserving any
/// trailing `Warnings:` / `Logs:` section (`packages/util/src/execute-output.ts`), returning
/// the byte length of the JSON prefix when valid JSON was formatted.
pub(super) fn format_execute_output(output: &str) -> (String, Option<usize>) {
    let split_at = output.find("\n\nWarnings:\n").into_iter().chain(output.find("\n\nLogs:\n")).min();
    let (result, rest) = match split_at {
        Some(at) => (&output[..at], Some(output[at..].trim())),
        None => (output, None),
    };
    let pretty = (result.starts_with('{') || result.starts_with('['))
        .then(|| serde_json::from_str::<serde_json::Value>(result).ok())
        .flatten()
        .and_then(|v| serde_json::to_string_pretty(&v).ok());
    let json_len = pretty.as_ref().map(String::len);
    let head = pretty.as_deref().unwrap_or(result);
    let text = match rest {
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
            let inp = payload.input();
            let code = norm(inp["code"].as_str().unwrap_or("")).trim_end().to_owned();
            Some(Details { id: id.to_owned(), code, output, error, status: status.clone() })
        }
        _ => None,
    })
}
