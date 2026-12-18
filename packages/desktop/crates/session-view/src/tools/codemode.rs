//! Code Mode flattened timeline rows (`packages/session-ui/src/timeline-next/tools/codemode-tools.tsx`
//! and `packages/session-ui/src/timeline-next/tools/script.tsx`, `opencode#67341`):
//! - `repeat_badge`: compact mono `×N` count badge for collapsed Code Mode loop calls
//! - `namespace_chip`: inline mono chip for raw MCP/arbitrary namespaces (`figma`, `agent-canvas`)
//! - `script_tool`: unflattened `Script` row (0-call pure-JS, streaming, or >10 fan-out loops)
//! - `mcp_tool`: arbitrary/MCP namespaced tool row with zero-click inline args + expandable params card
//! - `codemode_search_tool`: `Loaded <ns> tools` / `Searched tools <query>` row
//! - `codemode_llm_tool`: `Model <label>` row
//! - `repeated_read_tool`: repeated `Read <file> offset=… limit=… ×N` row

use opencode_kit::model::ToolStatus;
use rune::{El, TextStyle, col, el, row, text};
use serde_json::Value;

use super::lists::{loaded_item, read_args_summary};
use super::{Call, Ctx, Display, Press, Trigger, body, disclosure, file_name, still, trigger};
use crate::TimelineHost;
use crate::activity::{BADGE_PX, micro_badge, whisper_tint};
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::style::{HOVER_FADE, INSTANT, UI, arrow, readable};
use crate::turns::codemode::split_tool_namespace;

const CHIP_FONT: TextStyle = TextStyle::new(12.0, 440.0).mono().lh(16.0);
const BADGE_FONT: TextStyle = TextStyle::new(11.0, 530.0)
    .mono()
    .lh(11.0)
    .features("\"tnum\", \"lnum\"");

/// Optical `(dx, dy)` shift in points centering `label`'s rendered glyph ink inside its laid-out
/// text box at the active display scale (matching `opencode_ui::keycap::optical_offset`), so
/// `×N` mono glyphs (`×` flush-left, digit right side-bearing) sit dead-center inside the pill.
fn badge_optical_offset(label: &str, style: TextStyle, scale: f32) -> Option<(f32, f32)> {
    let (w, h) = rune::text::measure(label, &[], style, None);
    let f = scale / 8.0;
    let optical_size = match style.optical_size {
        rune::OpticalSize::Auto => rune::OpticalSize::Fixed(style.size),
        other => other,
    };
    let at_scale = TextStyle {
        size: style.size * f,
        line_height: style.line_height * f,
        tracking: style.tracking * f,
        optical_size,
        ..style
    };
    let [cx, cy] = rune::text::ink(label, at_scale)
        .map(|coarse| coarse.centre().map(|v| v / f))
        .or_else(|| rune::text::ink(label, style).map(|fine| fine.centre()))?;
    let snap = |v: f32| (v * scale).round() / scale;
    Some((snap(snap(w) / 2.0 - cx), snap(snap(h) / 2.0 - cy)))
}

const BADGE_OFFSET_CACHE_CAP: usize = 64;

type BadgeOffsetKey = ((u64, u64), u64, u32, &'static str);

thread_local! {
    static BADGE_OFFSETS: std::cell::RefCell<rustc_hash::FxHashMap<BadgeOffsetKey, (f32, f32)>> =
        std::cell::RefCell::new(rustc_hash::FxHashMap::default());
    static BADGE_OFFSETS_REST_HOOK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn clear_badge_offsets_on_rest() {
    BADGE_OFFSETS
        .try_with(|cell| {
            if let Ok(mut map) = cell.try_borrow_mut() {
                map.clear();
                map.shrink_to_fit();
            }
        })
        .ok();
}

fn cached_badge_offset(n: u64, label: &str) -> (f32, f32) {
    let scale = crate::scroller::device_scale().max(1.0);
    let Some(stamp) = rune::text::metrics_stamp() else {
        return badge_optical_offset(label, BADGE_FONT, scale).unwrap_or((0.0, 0.0));
    };
    let key: BadgeOffsetKey = (stamp, n, scale.to_bits(), opencode_i18n::locale().id());
    if let Ok(Some(off)) = BADGE_OFFSETS.try_with(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|map| map.get(&key).copied())
    }) {
        return off;
    }
    let Some(off) = badge_optical_offset(label, BADGE_FONT, scale) else {
        return (0.0, 0.0);
    };
    if rune::text::metrics_stamp() != Some(stamp) {
        return off;
    }
    BADGE_OFFSETS_REST_HOOK
        .try_with(|done| {
            if !done.replace(true) {
                rune::register_thread_rest_hook(clear_badge_offsets_on_rest);
            }
        })
        .ok();
    BADGE_OFFSETS
        .try_with(|cell| {
            if let Ok(mut map) = cell.try_borrow_mut() {
                if map.len() >= BADGE_OFFSET_CACHE_CAP && !map.contains_key(&key) {
                    map.retain(|k, _| k.0 == stamp);
                    if map.len() >= BADGE_OFFSET_CACHE_CAP {
                        map.clear();
                    }
                }
                map.insert(key, off);
            }
        })
        .ok();
    off
}

/// The repeat badge and its 6 pt gap, when present.
pub(super) fn repeat_width(count: Option<u64>) -> f32 {
    count.filter(|&n| n > 1).map_or(0.0, |n| {
        let label = opencode_i18n::t!("ui.timeline.codemode.repeatCount", count = n.to_string());
        rune::text::measure(&label, &[], BADGE_FONT, None).0 + 2.0 * BADGE_PX + 6.0
    })
}

/// Compact borderless whisper-tint `×N` count badge for consecutive identical calls collapsed
/// from a Code Mode loop (`RepeatBadge`, `codemode-tools.tsx:12-22`).
pub fn repeat_badge(p: &Pal, count: Option<u64>) -> Option<El> {
    let n = count.filter(|&n| n > 1)?;
    let label = opencode_i18n::t!("ui.timeline.codemode.repeatCount", count = n.to_string());
    let (dx, dy) = cached_badge_offset(n, &label);
    Some(
        micro_badge(
            p,
            "codemode-repeat-badge",
            whisper_tint(p),
            p.border,
            text(label.clone())
                .font(BADGE_FONT)
                .color(p.muted)
                .offset(dx, dy)
                .a11y_hidden(),
        )
        .role("status")
        .label(label),
    )
}

/// Collapsed activity summary server chip: borderless whisper-tint `20 pt` pill in proportional
/// `13/20` `UI` font (keeping `g/p/y` descenders clear across fractional scales, matching
/// `opencode-pickers/src/view.rs`) with `p.text` ink and an `"MCP tool"` hover tooltip.
pub fn namespace_chip(p: &Pal, name: &str) -> El {
    micro_badge(
        p,
        format!("ns-{name}"),
        whisper_tint(p),
        p.border,
        text(name.to_owned())
            .font(UI.lh(crate::activity::BADGE_H))
            .color(p.text),
    )
    .help(opencode_i18n::t!("rune.timeline.mcpTool"))
    .help_above()
}

/// Expanded `Called` row chip: borderless whisper-tint monospace pill styling `namespace` in
/// `p.muted`, `.` in `p.faint`, and `method` in `p.text`.
fn called_chip(p: &Pal, name: &str) -> El {
    let mut lbl = text(name.to_owned())
        .dir(rune::Direction::Ltr)
        .font(CHIP_FONT)
        .color(p.text);
    if let Some((ns, _)) = split_tool_namespace(name) {
        let dot = ns.len();
        lbl = lbl.spans(vec![
            rune::Span::new(0, dot).color(p.muted),
            rune::Span::new(dot, dot + 1).color(p.faint),
        ]);
    }
    micro_badge(p, format!("ns-{name}"), whisper_tint(p), p.border, lbl)
}

/// Unflattened `Script` row (`ScriptTool`, `timeline-next/tools/script.tsx`), used for 0-call
/// pure-JS scripts, streaming scripts, or >10 fan-out loops. Shows title + concise summary +
/// optional Failed badge + `</>` view-code button. Only failures show their report inline.
pub fn script_tool<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    let d = Display::of(s, cx, c, false);
    let sum = c.summary();
    let failed = c.script_failed();
    let summary = script_summary_from(sum, c.status, failed);
    let has_code = sum.input.has_code;
    let tag = failed.then(|| (opencode_i18n::t!("ui.toolErrorCard.failed").to_owned(), true));
    let view_code = (has_code && *c.status != ToolStatus::Pending)
        .then(|| super::execute::view_code_button::<S>(p, cx.session, c.id).ml(4.0));
    let t = Trigger {
        title: opencode_i18n::t!("ui.timeline.script.title").into(),
        compact: true,
        subtitle: summary,
        tag,
        ..Default::default()
    };
    let row = still(trigger(s, p, cx, c, d, t, Press::None, view_code));
    // A background job's completion notice owns its report.
    if !sum.job_id_is_non_null() && let Some(e) = super::execute::error(c) {
        return row.child(body(super::execute::error_report::<S>(p, &e), false, 2.0));
    }
    row
}

fn format_script_counts(sc: &opencode_kit::model::ExecuteScriptCounts) -> Option<String> {
    if sc.total == 0 {
        return None;
    }
    if sc.valid == 0 {
        return Some(opencode_i18n::plural!("ui.tool.execute.calls", sc.total));
    }
    let mut parts: Vec<String> = Vec::new();
    if sc.reads > 0 {
        parts.push(opencode_i18n::plural!(
            "ui.timeline.activity.reads",
            sc.reads
        ));
    }
    if sc.searches > 0 {
        parts.push(opencode_i18n::plural!(
            "ui.timeline.activity.searches",
            sc.searches
        ));
    }
    if sc.commands > 0 {
        parts.push(opencode_i18n::plural!(
            "ui.timeline.activity.commands",
            sc.commands
        ));
    }
    if sc.model_calls > 0 {
        parts.push(opencode_i18n::plural!(
            "ui.timeline.activity.modelCalls",
            sc.model_calls
        ));
    }
    if sc.subagents > 0 {
        parts.push(opencode_i18n::plural!(
            "ui.timeline.activity.subagents",
            sc.subagents
        ));
    }
    if sc.edits > 0 {
        parts.push(opencode_i18n::plural!(
            "ui.timeline.activity.editedFiles",
            sc.edits
        ));
    }
    for ns in &sc.namespaces {
        parts.push(ns.to_string());
    }
    if parts.is_empty() {
        Some(opencode_i18n::plural!("ui.tool.execute.calls", sc.total))
    } else {
        Some(parts.join(", "))
    }
}

fn script_summary_from(
    sum: &opencode_kit::model::ToolSummary,
    status: &ToolStatus,
    failed: bool,
) -> Option<String> {
    if !failed && (sum.job_id_is_non_null()
        || (*status == ToolStatus::Completed && sum.meta_background == Some(true)))
    {
        return Some(opencode_i18n::t!("ui.timeline.script.backgrounded").to_owned());
    }
    format_script_counts(&sum.execute()?.script)
}

/// Minimum column width needed to keep `mcp_tool`'s inline preview on one line without expanding,
/// evaluated directly from [`opencode_kit::model::ToolSummary`] without materializing `input`.
/// Returns `None` when there are no args (never expands), `Some(INFINITY)` when args always
/// expand (> 3 entries or long/multiline/nested values), or the exact overflow threshold.
pub(crate) fn mcp_min_width(
    sum: &opencode_kit::model::ToolSummary,
    tool_name: &str,
    repeat: Option<u64>,
) -> Option<f32> {
    let ci = sum.input.custom()?;
    if ci.arg_count == 0 {
        return None;
    }
    if ci.has_complex_arg {
        return Some(f32::INFINITY);
    }
    let called_w = rune::text::measure(
        opencode_i18n::t!("ui.timeline.codemode.called"),
        &[],
        UI,
        None,
    )
    .0;
    let pad = 2.0 * BADGE_PX;
    let chip_w = if split_tool_namespace(tool_name).is_some() {
        rune::text::measure(tool_name, &[], CHIP_FONT, None).0 + pad + 6.0
    } else {
        0.0
    };
    let badge_w = repeat_width(repeat);
    let mut inline = String::from("(");
    for (idx, (k, preview)) in ci.mcp_args.iter().enumerate() {
        if idx > 0 {
            inline.push_str(", ");
        }
        inline.push_str(k);
        inline.push_str(": ");
        inline.push_str(preview);
    }
    inline.push(')');
    let args_w = rune::text::measure(&inline, &[], CHIP_FONT, None).0;
    // Account for 6 pt gaps, group rail indent (14 pt), and 16 pt chevron + 6 pt gap room.
    Some(called_w + chip_w + 6.0 + args_w + badge_w + 42.0)
}

/// Whether `mcp_tool` has args that warrant an expandable parameter card (`codemode-tools.tsx:130-143`),
/// evaluated directly from [`opencode_kit::model::ToolSummary`] against session `session`'s timeline
/// column via a boolean `layout_with` predicate so MCP tool rows skip 1 px drag invalidations.
pub fn mcp_expandable<S: TimelineHost>(
    s: &S,
    session: &str,
    sum: &opencode_kit::model::ToolSummary,
    tool_name: &str,
    repeat: Option<u64>,
) -> bool {
    match mcp_min_width(sum, tool_name, repeat) {
        None => false,
        Some(need) if !need.is_finite() => true,
        Some(need) => super::lists::column_below(s, session, need),
    }
}

fn is_primitive_array(v: &Value) -> Option<&[Value]> {
    let arr = v.as_array()?;
    if arr.is_empty() || arr.len() > 8 {
        return None;
    }
    arr.iter()
        .all(|x| matches!(x, Value::String(_) | Value::Number(_) | Value::Bool(_)))
        .then_some(arr.as_slice())
}

#[inline(never)]
fn mcp_trigger_button_face(p: &Pal, c: &Call, d: Display, expandable: bool, title: El) -> El {
    let sum = c.summary();
    let ci = sum.input.custom();
    let arg_count = ci.map_or(0, |x| x.arg_count);
    let repeat = sum.repeat_count();
    let id = format!("tool-{}", c.id);
    let called = opencode_i18n::t!("ui.timeline.codemode.called");
    let mut words = row()
        .key("words")
        .gap(6.0)
        .center_y()
        .shrink()
        .min_w(0.0)
        .child_exit(rune::Transition::none())
        .child(title);
    if split_tool_namespace(c.name).is_some() {
        words = words.child(called_chip(p, c.name));
    }
    if let Some(ci) = ci.filter(|_| arg_count > 0 && !(expandable && d.open())) {
        // Build the entire `(k1: v1, k2: v2, ...)` preview as one styled text run so earlier
        // arguments stay intact and truncation/fade occurs only once at the far right edge
        // (`codemode-tools.tsx:161-177`, `timeline-next.css:760-769`).
        let mut buf = String::from("(");
        let mut spans: Vec<rune::Span> = vec![rune::Span::new(0, 1).color(p.faint)];
        for (idx, (k, preview)) in ci.mcp_args.iter().enumerate() {
            if idx > 0 {
                let at = buf.len();
                buf.push_str(", ");
                spans.push(rune::Span::new(at, buf.len()).color(p.faint));
            }
            let key_at = buf.len();
            buf.push_str(k);
            spans.push(rune::Span::new(key_at, buf.len()).color(p.muted));
            let colon_at = buf.len();
            buf.push_str(": ");
            spans.push(rune::Span::new(colon_at, buf.len()).color(p.faint));
            buf.push_str(preview);
        }
        if arg_count > 3 {
            let at = buf.len();
            buf.push_str(", \u{2026}");
            spans.push(rune::Span::new(at, buf.len()).color(p.faint));
        }
        let close_at = buf.len();
        buf.push(')');
        spans.push(rune::Span::new(close_at, buf.len()).color(p.faint));
        words = words.child(crate::style::align_baseline(
            readable(
                p,
                text(buf)
                    .key("codemode-inline-args")
                    .dir(rune::Direction::Ltr)
                    .font(CHIP_FONT)
                    .color(p.text)
                    .spans(spans)
                    .truncate_fade(),
            )
            .shrink()
            .min_w(0.0),
            UI,
            CHIP_FONT,
        ));
    }
    if let Some(badge) = repeat_badge(p, repeat) {
        words = words.child(badge);
    }
    let mut button = row()
        .key(id)
        .h(28.0)
        .gap(6.0)
        .center_y()
        .shrink()
        .min_w(0.0)
        .frame_motion(INSTANT)
        .child(words);
    if expandable {
        let a = el()
            .key("arrow")
            .w(16.0)
            .h(24.0)
            .center()
            .frame_motion(INSTANT)
            .child(arrow(p, d.open()));
        button = button
            .child(if d.open() || crate::style::hover_none() {
                a
            } else {
                a.group_opacity(0.0, 1.0)
            })
            .role("button")
            .label(format!("{called} {}", c.name))
            .expanded(d.open())
            .radius(4.0)
            .focus_default(p)
            .hover_group_focus()
            .hover_motion(HOVER_FADE, HOVER_FADE);
    }
    button
}

#[inline(never)]
fn mcp_params_card(p: &Pal, inp: &Value, copy_btn: El, large_body: &dyn Fn(&str) -> El) -> El {
    let entries: Vec<(&String, &Value)> = inp
        .as_object()
        .map(|m| m.iter().collect())
        .unwrap_or_default();
    // Match `grid-template-columns: auto minmax(0, 1fr); gap: 5px 14px;` (`timeline-next.css:811-815`)
    // by sizing every key cell to the widest measured key in this card.
    let key_w = entries
        .iter()
        .map(|(k, _)| rune::text::measure(k, &[], CHIP_FONT, None).0)
        .fold(0.0f32, f32::max)
        .ceil();
    let mut grid = col().key("codemode-params-grid").w_full().gap(5.0);
    for (k, v) in &entries {
        let mut key_el = text((*k).clone()).w(key_w).font(CHIP_FONT).color(p.muted);
        let val_el = if let Some(items) = is_primitive_array(v) {
            key_el = key_el.pt(2.0);
            let mut pills = row()
                .key("pills")
                .flex_wrap()
                .gap(4.0)
                .grow(1.0)
                .shrink()
                .min_w(0.0);
            for (idx, item) in items.iter().enumerate() {
                let s = match item {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                pills = pills.child(micro_badge(
                    p,
                    format!("pill-{idx}"),
                    whisper_tint(p),
                    p.border,
                    text(s).font(CHIP_FONT).color(p.text),
                ));
            }
            pills
        } else if v.is_array() || v.is_object() {
            key_el = key_el.pt(6.0);
            let pretty = serde_json::to_string_pretty(v).unwrap_or_default();
            let vp = col().w_full().max_h(180.0);
            let body_el = if pretty.len() >= 2048 {
                large_body(&pretty)
            } else {
                readable(p, text(pretty).font(CHIP_FONT).color(p.text).wrap())
            };
            let inner = col().w_full().px(8.0).py(6.0).child(body_el);
            // Axis-aligned `clip_soft(0.0)` + pinned inset ring avoids ancestor `clip_rounded`
            // (`Kind::Layer` slices that veto `PoseOnly`), matching `tools/files.rs:stacked_section`.
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .radius(4.0)
                .fill(p.bg_base)
                .clip_soft(0.0)
                .child(crate::scroller::scroller(format!("json-{k}")).hidden(vp, inner))
                .child(
                    el().key("border")
                        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                        .radius(4.0)
                        .box_shadow(Pal::ring_in(p.border))
                        .inert()
                        .a11y_hidden(),
                )
        } else {
            let (s, ink) = match v {
                Value::Null => ("null".into(), p.muted),
                Value::Bool(b) => (b.to_string(), p.muted),
                Value::Number(n) => (n.to_string(), p.muted),
                Value::String(s) => (s.clone(), p.text),
                other => (other.to_string(), p.text),
            };
            readable(p, text(s).font(CHIP_FONT).color(ink).wrap_anywhere())
                .grow(1.0)
                .shrink()
                .min_w(0.0)
        };
        grid = grid.child(
            row()
                .w_full()
                .gap(14.0)
                .items_start()
                .child(key_el)
                .child(val_el),
        );
    }
    let card = col()
        .key("codemode-params-card")
        .dir(rune::Direction::Ltr)
        .w_full()
        .px(12.0)
        .py(8.0)
        .radius(6.0)
        .fill(p.layer1)
        .border(crate::scroller::border_width(0.5), p.border)
        .border_layout()
        .hover_group()
        .hover_motion(INSTANT, INSTANT)
        .child(grid)
        .child(
            el().key("copy")
                .pin(None, Some(4.0), Some(4.0), None)
                .child(copy_btn.group_opacity(0.0, 1.0)),
        );
    // Open nested content starts the small gap below the trigger's 16 pt line (16 - 6 = 10 pt,
    // `timeline-next.css:479-484`, matching `tools/console.rs:62`).
    body(card, false, crate::timeline::rhythm::S - 6.0)
}

/// Arbitrary / MCP namespaced tool call (`McpTool`, `codemode-tools.tsx:114-224`):
/// `Called <namespace.method> (k: v, …) [×N]`, expanding into a structured parameter card only
/// when args overflow or contain nested values.
pub fn mcp_tool<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    let sum = c.summary();
    let expandable = mcp_expandable(s, cx.session, sum, c.name, sum.repeat_count());
    let d = Display::of(s, cx, c, expandable);
    let called = opencode_i18n::t!("ui.timeline.codemode.called");
    let title = if d.busy() {
        crate::working::shimmer(s, p, called, UI).key("title")
    } else {
        text(called).key("title").font(UI).color(p.muted)
    };
    let mut button = mcp_trigger_button_face(p, c, d, expandable, title);
    if expandable {
        button = button.on_press(crate::disclosure::set::<S>(
            super::key(c.id),
            super::default_open(s, c),
            format!("tool-{}", c.id),
        ));
    }
    let actions: Vec<El> = super::source_execute_code_action(s, p, cx.session, c)
        .into_iter()
        .chain(s.tool_row_action(p, cx.session, c))
        .collect();
    let line = super::action_line(
        row().key("line").w_full().h(28.0).gap(2.0).center_y(),
        button,
        actions,
    );
    if !expandable {
        return still(line);
    }
    disclosure(s, line, d, || {
        let inp = c.payload.input();
        let raw_json = serde_json::to_string_pretty(&inp).unwrap_or_else(|_| "{}".into());
        let copy_id = format!("codemode-params-{}", c.id);
        let glyph =
            crate::copied::glyph_of(s, &copy_id, 14.0, p.text, &rune_theme_opencode::icons::COPY);
        let copy_btn = crate::copied::icon_button::<S>(
            p,
            "copy-btn",
            copy_id.clone(),
            crate::copied::is_copied(s, &copy_id),
            opencode_i18n::t!("ui.message.copy"),
            true,
            glyph,
            raw_json,
        );
        let large_body =
            |pretty: &str| super::log::visible::<S>(p, pretty, CHIP_FONT, p.text, false, 16.0);
        mcp_params_card(p, &inp, copy_btn, &large_body)
    })
}

#[inline(never)]
fn codemode_search_row_wrap(
    id: &str,
    mut left: El,
    repeat: Option<El>,
    code_act: Option<El>,
) -> El {
    if let Some(b) = repeat {
        left = left.child(b);
    }
    let mut r = row()
        .key(format!("tool-{id}"))
        .w_full()
        .min_h(28.0)
        .gap(6.0)
        .center_y()
        .child(left);
    if let Some(act) = code_act {
        r = r
            .justify_between()
            .child(row().key("actions").gap(2.0).center_y().child(act));
    }
    still(r)
}

/// Code Mode `search()` catalog discovery row (`CodeModeSearchTool`, `codemode-tools.tsx:230-285`):
/// `Loaded <namespace> tools` when filtering by namespace, or `Searched tools <query>`.
pub fn codemode_search_tool<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    let d = Display::of(s, cx, c, false);
    let repeat = repeat_badge(p, c.summary().repeat_count());
    let code_act = super::source_execute_code_action(s, p, cx.session, c);
    let sum = c.summary();
    let left = if let Some(ns) = sum.namespace() {
        let marker = "__OPENCODE_LOADED_TOOLS__";
        let template = opencode_i18n::t!("ui.timeline.codemode.loadedTools", name = marker);
        let (before, after) = template.split_once(marker).unwrap_or(("Loaded", "tools"));
        let item = loaded_item(
            s,
            p,
            before.trim(),
            &[(ns.to_owned(), d.busy())],
            Some(after.trim()).filter(|a| !a.is_empty()),
        );
        row()
            .key("words")
            .gap(6.0)
            .center_y()
            .shrink()
            .min_w(0.0)
            .child(item)
    } else {
        let query = sum
            .query()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let label = opencode_i18n::t!("ui.timeline.codemode.searchedTools");
        let title = if d.busy() {
            crate::working::shimmer(s, p, label, UI).key("title")
        } else {
            text(label).key("title").font(UI).color(p.muted)
        };
        let mut w = row()
            .key("words")
            .gap(6.0)
            .center_y()
            .shrink()
            .min_w(0.0)
            .child(title);
        if let Some(q) = query {
            w = w.child(
                readable(
                    p,
                    text(q).key("value").font(UI).color(p.text).truncate_fade(),
                )
                .shrink()
                .min_w(0.0),
            );
        }
        w
    };
    codemode_search_row_wrap(c.id, left, repeat, code_act)
}

/// Code Mode `llm()` row (`CodeModeLlmTool`, `codemode-tools.tsx:288-323`): `Model <subtitle> [×N]`.
pub fn codemode_llm_tool<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    let d = Display::of(s, cx, c, false);
    let t = Trigger {
        title: opencode_i18n::t!("ui.timeline.codemode.modelCall").into(),
        compact: true,
        subtitle: c.summary().llm_subtitle().map(str::to_owned),
        ..Default::default()
    };
    still(trigger(s, p, cx, c, d, t, Press::None, None))
}

/// Repeated `read` call collapsed from a Code Mode loop (`RepeatedReadTool`,
/// `codemode-tools.tsx:326-358`): `Read app.ts offset=1 limit=2 ×60`.
pub fn repeated_read_tool<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    let d = Display::of(s, cx, c, false);
    let sum = c.summary();
    let t = Trigger {
        title: opencode_i18n::t!("ui.tool.read").into(),
        compact: true,
        subtitle: sum.input.path().map(|x| file_name(x).to_owned()),
        args: read_args_summary(sum),
        ..Default::default()
    };
    still(trigger(s, p, cx, c, d, t, Press::None, None))
}
