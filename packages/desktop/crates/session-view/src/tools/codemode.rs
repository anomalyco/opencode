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
use rune::{El, TextStyle, Tx, col, el, row, text};
use serde_json::Value;

use super::lists::{loaded_item, read_args};
use super::plain::one_line_prefix;
use super::{Call, Ctx, Display, Press, Trigger, body, disclosure, field, file_name, path, still, trigger};
use crate::TimelineHost;
use crate::focus::FocusExt;
use crate::palette::Pal;
use crate::activity::{BADGE_PX, micro_badge, whisper_tint};
use crate::style::{HOVER_FADE, INSTANT, UI, arrow, readable};
use crate::turns::codemode::{
    CODEMODE_LLM_TOOL, CODEMODE_SEARCH_TOOL, normalized_tool_name, repeat_count_of, script_runtime_error, split_tool_namespace,
};

const CHIP_FONT: TextStyle = TextStyle::new(12.0, 440.0).mono().lh(16.0);
const BADGE_FONT: TextStyle = TextStyle::new(11.0, 530.0).mono().lh(11.0).features("\"tnum\", \"lnum\"");

/// Optical `(dx, dy)` shift in points centering `label`'s rendered glyph ink inside its laid-out
/// text box at the active display scale (matching `opencode_ui::keycap::optical_offset`), so
/// `×N` mono glyphs (`×` flush-left, digit right side-bearing) sit dead-center inside the pill.
fn badge_optical_offset(label: &str, style: TextStyle) -> (f32, f32) {
    let (w, h) = rune::text::measure(label, &[], style, None);
    let scale = crate::scroller::device_scale().max(1.0);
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
    let Some([cx, cy]) = rune::text::ink(label, at_scale)
        .map(|coarse| coarse.centre().map(|v| v / f))
        .or_else(|| rune::text::ink(label, style).map(|fine| fine.centre()))
    else {
        return (0.0, 0.0);
    };
    let snap = |v: f32| (v * scale).round() / scale;
    (snap(snap(w) / 2.0 - cx), snap(snap(h) / 2.0 - cy))
}

type BadgeOffsetCache = (u64, std::collections::HashMap<(u64, u32, &'static str), (f32, f32)>);

fn cached_badge_offset(n: u64, label: &str) -> (f32, f32) {
    thread_local! {
        static OFFSETS: std::cell::RefCell<BadgeOffsetCache> =
            std::cell::RefCell::new((0, std::collections::HashMap::new()));
    }
    let epoch = rune::text::font_epoch();
    let key = (n, crate::scroller::device_scale().max(1.0).to_bits(), opencode_i18n::locale().id());
    OFFSETS.with_borrow_mut(|(cached_epoch, map)| {
        if *cached_epoch != epoch {
            map.clear();
            *cached_epoch = epoch;
        } else if let Some(&off) = map.get(&key) {
            return off;
        }
        if map.len() >= 64 {
            map.clear();
        }
        let off = badge_optical_offset(label, BADGE_FONT);
        map.insert(key, off);
        off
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
            text(label.clone()).font(BADGE_FONT).color(p.muted).offset(dx, dy).a11y_hidden(),
        )
        .role("status")
        .label(label),
    )
}

/// Collapsed activity summary server chip: borderless whisper-tint pill in proportional `UI` font
/// with `p.text` ink and an `"MCP tool"` hover tooltip.
pub fn namespace_chip(p: &Pal, name: &str) -> El {
    micro_badge(
        p,
        format!("ns-{name}"),
        whisper_tint(p),
        p.border,
        text(name.to_owned()).font(UI).color(p.text),
    )
    .help(opencode_i18n::t!("rune.timeline.mcpTool"))
    .help_above()
}

/// Expanded `Called` row chip: borderless whisper-tint monospace pill styling `namespace` in
/// `p.muted`, `.` in `p.faint`, and `method` in `p.text`.
fn called_chip(p: &Pal, name: &str) -> El {
    let mut lbl = text(name.to_owned()).dir(rune::Direction::Ltr).font(CHIP_FONT).color(p.text);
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
/// optional Failed badge + `</>` view-code button; never renders an inline Output row.
pub fn script_tool<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    let d = Display::of(s, cx, c, false);
    let summary = script_summary(c.metadata, c.status);
    let failed = script_runtime_error(c.status, c.metadata).is_some();
    let tag = failed.then(|| (opencode_i18n::t!("ui.toolErrorCard.failed").to_owned(), true));
    let code = field(c.input, "code").map(str::trim_end).filter(|x| !x.is_empty());
    let view_code = code
        .filter(|_| *c.status != ToolStatus::Pending)
        .map(|_| super::execute::view_code_button::<S>(p, cx.session, c.id).ml(4.0));
    let t = Trigger {
        title: opencode_i18n::t!("ui.timeline.script.title").into(),
        compact: true,
        subtitle: summary,
        tag,
        ..Default::default()
    };
    still(trigger(s, p, cx, c, d, t, Press::None, view_code))
}

fn script_summary(metadata: &Value, status: &ToolStatus) -> Option<String> {
    if metadata.get("jobID").is_some_and(|v| !v.is_null())
        || (*status == ToolStatus::Completed && metadata["background"].as_bool() == Some(true))
    {
        return Some(opencode_i18n::t!("ui.timeline.script.backgrounded").to_owned());
    }
    let raw = metadata["toolCalls"].as_array()?;
    let total = raw.len();
    if total == 0 {
        return None;
    }
    let (mut valid, mut reads, mut searches, mut commands, mut model_calls, mut subagents, mut edits) =
        (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    let mut namespaces: Vec<String> = Vec::new();
    for item in raw {
        let Some((tool, _)) = normalized_tool_name(item) else {
            continue;
        };
        valid += 1;
        match tool.as_ref() {
            "read" => reads += 1,
            "glob" | "grep" | "list" | CODEMODE_SEARCH_TOOL => searches += 1,
            "shell" => commands += 1,
            CODEMODE_LLM_TOOL => model_calls += 1,
            "subagent" => subagents += 1,
            "edit" | "write" | "patch" => edits += 1,
            other => {
                if let Some((ns, _)) = split_tool_namespace(other)
                    && !namespaces.iter().any(|seen| seen == ns)
                {
                    namespaces.push(ns.to_owned());
                }
            }
        }
    }
    if valid == 0 {
        return Some(opencode_i18n::plural!("ui.tool.execute.calls", total));
    }
    let mut parts: Vec<String> = Vec::new();
    if reads > 0 {
        parts.push(opencode_i18n::plural!("ui.timeline.activity.reads", reads));
    }
    if searches > 0 {
        parts.push(opencode_i18n::plural!("ui.timeline.activity.searches", searches));
    }
    if commands > 0 {
        parts.push(opencode_i18n::plural!("ui.timeline.activity.commands", commands));
    }
    if model_calls > 0 {
        parts.push(opencode_i18n::plural!("ui.timeline.activity.modelCalls", model_calls));
    }
    if subagents > 0 {
        parts.push(opencode_i18n::plural!("ui.timeline.activity.subagents", subagents));
    }
    if edits > 0 {
        parts.push(opencode_i18n::plural!("ui.timeline.activity.editedFiles", edits));
    }
    for ns in namespaces {
        parts.push(ns);
    }
    if parts.is_empty() {
        Some(opencode_i18n::plural!("ui.tool.execute.calls", total))
    } else {
        Some(parts.join(", "))
    }
}

/// Minimum column width needed to keep `mcp_tool`'s inline preview on one line without expanding.
/// Returns `None` when there are no args (never expands), `Some(INFINITY)` when args always
/// expand (> 3 entries or long/multiline/nested values), or the exact overflow threshold.
fn mcp_min_width(input: &Value, tool_name: &str, repeat: Option<u64>) -> Option<f32> {
    let obj = input.as_object()?;
    if obj.is_empty() {
        return None;
    }
    if obj.len() > 3 || obj.values().any(|v| inline_value_preview(v).1) {
        return Some(f32::INFINITY);
    }
    let called_w = rune::text::measure(opencode_i18n::t!("ui.timeline.codemode.called"), &[], UI, None).0;
    let pad = 2.0 * BADGE_PX;
    let chip_w = if split_tool_namespace(tool_name).is_some() {
        rune::text::measure(tool_name, &[], CHIP_FONT, None).0 + pad + 6.0
    } else {
        0.0
    };
    let badge_w = repeat.filter(|&n| n > 1).map_or(0.0, |n| {
        let lbl = opencode_i18n::t!("ui.timeline.codemode.repeatCount", count = n.to_string());
        rune::text::measure(&lbl, &[], BADGE_FONT, None).0 + pad + 6.0
    });
    let mut inline = String::from("(");
    for (idx, (k, v)) in obj.iter().take(3).enumerate() {
        if idx > 0 {
            inline.push_str(", ");
        }
        inline.push_str(k);
        inline.push_str(": ");
        inline.push_str(&inline_value_preview(v).0);
    }
    inline.push(')');
    let args_w = rune::text::measure(&inline, &[], CHIP_FONT, None).0;
    // Account for 6 pt gaps, group rail indent (14 pt), and 16 pt chevron + 6 pt gap room.
    Some(called_w + chip_w + 6.0 + args_w + badge_w + 42.0)
}

/// Whether `mcp_tool` has args that warrant an expandable parameter card (`codemode-tools.tsx:130-143`):
/// true when args exceed 3 entries, contain multiline/long/nested values, OR when the inline
/// preview overflows `available_w` horizontally.
pub fn mcp_expandable_in(input: &Value, tool_name: &str, repeat: Option<u64>, available_w: f32) -> bool {
    mcp_min_width(input, tool_name, repeat).is_some_and(|need| need > available_w)
}

/// Like [`mcp_expandable_in`], comparing against session `session`'s timeline column via a boolean
/// `layout_with` predicate so MCP tool rows skip 1 px drag invalidations.
pub fn mcp_expandable<S: TimelineHost>(s: &S, session: &str, input: &Value, tool_name: &str, repeat: Option<u64>) -> bool {
    match mcp_min_width(input, tool_name, repeat) {
        None => false,
        Some(need) if !need.is_finite() => true,
        Some(need) => super::lists::column_below(s, session, need),
    }
}

fn is_short_primitive(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(_) | Value::Number(_) => true,
        Value::String(s) => !s.contains('\n') && s.chars().count() <= 32,
        _ => false,
    }
}

fn inline_value_preview(value: &Value) -> (String, bool) {
    match value {
        Value::Null => ("null".into(), false),
        Value::Bool(b) => (b.to_string(), false),
        Value::Number(n) => (n.to_string(), false),
        Value::String(s) => {
            let (mut clipped, over) = one_line_prefix(s, 32);
            if over {
                clipped.pop();
                clipped.push('\u{2026}');
            }
            let expand = over || s.contains('\n');
            (serde_json::to_string(&clipped).unwrap_or(clipped), expand)
        }
        Value::Array(items) => {
            if items.is_empty() {
                return ("[]".into(), false);
            }
            if items.len() <= 3 && items.iter().all(is_short_primitive) {
                let joined: Vec<String> = items
                    .iter()
                    .map(|v| match v {
                        Value::String(s) => serde_json::to_string(s).unwrap_or_else(|_| s.clone()),
                        other => other.to_string(),
                    })
                    .collect();
                let s = joined.join(", ");
                if s.len() <= 30 {
                    return (format!("[{s}]"), false);
                }
            }
            (format!("[\u{2026}{}]", items.len()), true)
        }
        Value::Object(map) => {
            if map.is_empty() {
                ("{}".into(), false)
            } else {
                ("{\u{2026}}".into(), true)
            }
        }
    }
}

fn is_primitive_array(v: &Value) -> Option<&[Value]> {
    let arr = v.as_array()?;
    if arr.is_empty() || arr.len() > 8 {
        return None;
    }
    arr.iter().all(|x| matches!(x, Value::String(_) | Value::Number(_) | Value::Bool(_))).then_some(arr.as_slice())
}

/// Arbitrary / MCP namespaced tool call (`McpTool`, `codemode-tools.tsx:114-224`):
/// `Called <namespace.method> (k: v, …) [×N]`, expanding into a structured parameter card only
/// when args overflow or contain nested values.
pub fn mcp_tool<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    let entries: Vec<(&String, &Value)> = c.input.as_object().map(|m| m.iter().collect()).unwrap_or_default();
    let repeat = repeat_count_of(c.metadata);
    let expandable = mcp_expandable(s, cx.session, c.input, c.name, repeat);
    let d = Display::of(s, cx, c, expandable);
    let id = format!("tool-{}", c.id);
    let called = opencode_i18n::t!("ui.timeline.codemode.called");
    let title = if d.busy() {
        crate::working::shimmer(s, p, called, UI).key("title")
    } else {
        text(called).key("title").font(UI).color(p.muted)
    };
    let mut words = row().key("words").gap(6.0).center_y().shrink().min_w(0.0).child_exit(rune::Transition::none()).child(title);
    if split_tool_namespace(c.name).is_some() {
        words = words.child(called_chip(p, c.name));
    }
    if !entries.is_empty() && !(expandable && d.open()) {
        // Build the entire `(k1: v1, k2: v2, ...)` preview as one styled text run so earlier
        // arguments stay intact and truncation/fade occurs only once at the far right edge
        // (`codemode-tools.tsx:161-177`, `timeline-next.css:760-769`).
        let mut buf = String::from("(");
        let mut spans: Vec<rune::Span> = vec![rune::Span::new(0, 1).color(p.faint)];
        for (idx, (k, v)) in entries.iter().take(3).enumerate() {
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
            let (preview, _) = inline_value_preview(v);
            buf.push_str(&preview);
        }
        if entries.len() > 3 {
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
    let mut button = row().key(id.clone()).h(28.0).gap(6.0).center_y().shrink().min_w(0.0).frame_motion(INSTANT).child(words);
    if expandable {
        let k = super::key(c.id);
        let a = el().key("arrow").w(16.0).h(24.0).center().frame_motion(INSTANT).child(arrow(p, d.open()));
        button = button
            .child(if d.open() || crate::style::hover_none() { a } else { a.group_opacity(0.0, 1.0) })
            .role("button")
            .label(format!("{called} {}", c.name))
            .expanded(d.open())
            .radius(4.0)
            .focus_default(p)
            .hover_group_focus()
            .hover_motion(HOVER_FADE, HOVER_FADE)
            .on_press_tx(crate::disclosure::set::<S>(k, super::default_open(s, c), id));
    }
    let actions: Vec<El> = super::source_execute_code_action(s, p, cx.session, c)
        .into_iter()
        .chain(s.tool_row_action(p, cx.session, c))
        .collect();
    let line = if actions.is_empty() {
        row().key("line").w_full().h(28.0).gap(2.0).center_y().child(button.grow(1.0))
    } else {
        row().key("line").w_full().h(28.0).gap(2.0).center_y().justify_between().child(button).child(row().key("actions").gap(2.0).center_y().children(actions))
    };
    if !expandable {
        return still(line);
    }
    disclosure(s, line, d, || {
        let raw_json = serde_json::to_string_pretty(c.input).unwrap_or_else(|_| "{}".into());
        let copy_id = format!("codemode-params-{}", c.id);
        let done = crate::copied::is_copied(s, &copy_id);
        let copy_label = if done { opencode_i18n::t!("ui.message.copied") } else { opencode_i18n::t!("ui.message.copy") };
        let copy_btn = row()
            .key("copy-btn")
            .role("button")
            .label(copy_label)
            .help(copy_label)
            .help_above()
            .help_open(done)
            .size(24.0, 24.0)
            .center()
            .radius(6.0)
            .focus_default(p)
            .hover(p.hover)
            .press(p.pressed)
            .hover_motion(INSTANT, INSTANT)
            .on_press_tx({
                let copy_id = copy_id.clone();
                move |s: &mut S, tx: &mut Tx| {
                    tx.copy(raw_json.clone());
                    crate::copied::mark_copied(s, copy_id.clone(), tx);
                }
            })
            .child(crate::copied::glyph_of(s, &copy_id, 14.0, p.text, &rune_theme_opencode::icons::COPY));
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
                key_el = key_el.pt(1.0);
                let mut pills = row().key("pills").flex_wrap().gap(4.0).grow(1.0).shrink().min_w(0.0);
                for (idx, item) in items.iter().enumerate() {
                    let s = match item {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    pills = pills.child(micro_badge(p, format!("pill-{idx}"), whisper_tint(p), p.border, text(s).font(CHIP_FONT).color(p.text)));
                }
                pills
            } else if v.is_array() || v.is_object() {
                key_el = key_el.pt(6.0);
                let pretty = serde_json::to_string_pretty(v).unwrap_or_default();
                let vp = col().w_full().max_h(180.0);
                let body_el = if pretty.len() >= 2048 {
                    super::log::visible::<S>(p, &pretty, CHIP_FONT, p.text, false, 16.0)
                } else {
                    readable(p, text(pretty).font(CHIP_FONT).color(p.text).wrap())
                };
                let inner = col().w_full().px(8.0).py(6.0).child(body_el);
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .radius(4.0)
                    .fill(p.bg_base)
                    .box_shadow(Pal::ring_in(p.border))
                    .clip_rounded(4.0)
                    .child(crate::scroller::scroller(format!("json-{k}")).hidden(vp, inner))
            } else {
                let (s, ink) = match v {
                    Value::Null => ("null".into(), p.muted),
                    Value::Bool(b) => (b.to_string(), p.muted),
                    Value::Number(n) => (n.to_string(), p.muted),
                    Value::String(s) => (s.clone(), p.text),
                    other => (other.to_string(), p.text),
                };
                readable(p, text(s).font(CHIP_FONT).color(ink).wrap_anywhere()).grow(1.0).shrink().min_w(0.0)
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
            .child(el().key("copy").pin(None, Some(4.0), Some(4.0), None).child(copy_btn.group_opacity(0.0, 1.0)));
        // Open nested content starts the small gap below the trigger's 16 pt line (16 - 6 = 10 pt,
        // `timeline-next.css:479-484`, matching `tools/console.rs:62`).
        body(card, false, crate::timeline::rhythm::S - 6.0)
    })
}

/// Code Mode `search()` catalog discovery row (`CodeModeSearchTool`, `codemode-tools.tsx:230-285`):
/// `Loaded <namespace> tools` when filtering by namespace, or `Searched tools <query>`.
pub fn codemode_search_tool<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    let d = Display::of(s, cx, c, false);
    let repeat = repeat_badge(p, repeat_count_of(c.metadata));
    let code_act = super::source_execute_code_action(s, p, cx.session, c);
    if let Some(ns) = field(c.input, "namespace").map(str::trim).filter(|s| !s.is_empty()) {
        let marker = "__OPENCODE_LOADED_TOOLS__";
        let template = opencode_i18n::t!("ui.timeline.codemode.loadedTools", name = marker);
        let (before, after) = template.split_once(marker).unwrap_or(("Loaded", "tools"));
        let item = loaded_item(s, p, before.trim(), &[(ns.to_owned(), d.busy())], Some(after.trim()).filter(|a| !a.is_empty()));
        let mut left = row().key("words").gap(6.0).center_y().shrink().min_w(0.0).child(item);
        if let Some(b) = repeat {
            left = left.child(b);
        }
        let mut r = row().key(format!("tool-{}", c.id)).w_full().min_h(28.0).gap(6.0).center_y().child(left);
        if let Some(act) = code_act {
            r = r.justify_between().child(row().key("actions").gap(2.0).center_y().child(act));
        }
        return still(r);
    }
    let query = field(c.input, "query").map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let label = opencode_i18n::t!("ui.timeline.codemode.searchedTools");
    let title = if d.busy() {
        crate::working::shimmer(s, p, label, UI).key("title")
    } else {
        text(label).key("title").font(UI).color(p.muted)
    };
    let mut left = row().key("words").gap(6.0).center_y().shrink().min_w(0.0).child(title);
    if let Some(q) = query {
        left = left.child(readable(p, text(q).key("value").font(UI).color(p.text).truncate_fade()).shrink().min_w(0.0));
    }
    if let Some(b) = repeat {
        left = left.child(b);
    }
    let mut r = row().key(format!("tool-{}", c.id)).w_full().min_h(28.0).gap(6.0).center_y().child(left);
    if let Some(act) = code_act {
        r = r.justify_between().child(row().key("actions").gap(2.0).center_y().child(act));
    }
    still(r)
}

/// Code Mode `llm()` row (`CodeModeLlmTool`, `codemode-tools.tsx:288-323`): `Model <subtitle> [×N]`.
pub fn codemode_llm_tool<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    let d = Display::of(s, cx, c, false);
    let subtitle = field(c.input, "label")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| field(c.input, "model").map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned))
        .or_else(|| {
            field(c.input, "prompt").and_then(|pr| {
                let line = pr.trim().lines().next().unwrap_or("").trim();
                if line.is_empty() {
                    return None;
                }
                if line.chars().count() > 100 {
                    let prefix: String = line.chars().take(99).collect();
                    Some(format!("{prefix}\u{2026}"))
                } else {
                    Some(line.to_owned())
                }
            })
        });
    let t = Trigger {
        title: opencode_i18n::t!("ui.timeline.codemode.modelCall").into(),
        compact: true,
        subtitle,
        ..Default::default()
    };
    still(trigger(s, p, cx, c, d, t, Press::None, None))
}

/// Repeated `read` call collapsed from a Code Mode loop (`RepeatedReadTool`,
/// `codemode-tools.tsx:326-358`): `Read app.ts offset=1 limit=2 ×60`.
pub fn repeated_read_tool<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    let d = Display::of(s, cx, c, false);
    let t = Trigger {
        title: opencode_i18n::t!("ui.tool.read").into(),
        compact: true,
        subtitle: path(c.input).map(|x| file_name(x).to_owned()),
        args: read_args(c.input),
        ..Default::default()
    };
    still(trigger(s, p, cx, c, d, t, Press::None, None))
}
