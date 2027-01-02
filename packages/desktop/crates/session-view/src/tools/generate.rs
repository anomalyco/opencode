//! First-class timeline rows for `generate_text` and `classify`, shared between direct calls and
//! flattened Code Mode calls (`generate.text` normalizes to `generate_text` in `opencode-kit`).

use opencode_kit::model::ModelRef;
use rune::{El, col, row, text};
use serde_json::Value;

use super::{Call, Ctx, Display, Press, Trigger, body, busy, disclosure, output, trigger};
use crate::TimelineHost;
use crate::palette::Pal;
use crate::style::{TOOL_CODE, UI, readable};

const PREVIEW_CHARS: usize = 120;
const MAX_INLINE_QUESTIONS: usize = 4;

/// Formats an explicit `input.model` override (`provider/id#variant`) using the catalog display
/// name when known, falling back to the bare model ID (never the picker's "unavailable" label,
/// since decision and media models may not live in the chat picker catalog).
pub(super) fn model_override_label(
    raw: Option<&str>,
    resolve: &dyn Fn(&ModelRef) -> String,
) -> Option<String> {
    let raw = raw.map(str::trim).filter(|s| !s.is_empty())?;
    let (reference, variant) = match raw.split_once('#') {
        Some((r, rest)) => (r, rest.split('#').next().map(str::trim)),
        None => (raw, None),
    };
    let (provider, id) = reference.split_once('/').unwrap_or(("", reference));
    if id.is_empty() {
        return None;
    }
    let m = ModelRef {
        provider: provider.to_owned(),
        id: id.to_owned(),
        variant: variant.unwrap_or_default().to_owned(),
    };
    let resolved = resolve(&m);
    let unavailable = opencode_i18n::t!("dialog.model.unavailable", model = id);
    let fallback = (resolved.is_empty() || resolved == unavailable).then(|| m.display());
    let name = fallback.as_deref().unwrap_or(resolved.as_str());
    match variant.filter(|v| !v.is_empty() && *v != "default") {
        Some(v) => Some(format!("{name} ({v})")),
        None => Some(name.to_owned()),
    }
}

/// Quiet right-aligned metadata label placed in a trigger row's trailing action slot.
pub(super) fn trailing_meta(p: &Pal, label: Option<String>) -> Option<El> {
    let label = label.filter(|s| !s.is_empty())?;
    Some(
        text(label)
            .key("trailing-meta")
            .font(TOOL_CODE)
            .color(p.faint)
            .pl(12.0)
            .pr(2.0),
    )
}

fn first_line_preview(s: &str) -> Option<String> {
    let line = s.lines().map(str::trim).find(|l| !l.is_empty())?;
    let mut cut = line
        .char_indices()
        .nth(PREVIEW_CHARS)
        .map_or(line, |(at, _)| &line[..at]);
    if cut.len() < line.len() {
        cut = cut.trim_end();
        return (!cut.is_empty()).then(|| format!("{cut}\u{2026}"));
    }
    Some(cut.to_owned())
}

fn classify_input_text(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => (!s.trim().is_empty()).then(|| s.clone()),
        Value::Array(parts) => {
            let joined: Vec<&str> = parts
                .iter()
                .filter_map(|p| {
                    p.as_str()
                        .or_else(|| p.get("text").and_then(Value::as_str))
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .collect();
            (!joined.is_empty()).then(|| joined.join("\n"))
        }
        Value::Object(_) => serde_json::to_string_pretty(val).ok(),
        _ => None,
    }
}

fn classify_question_names(input: &Value) -> Option<String> {
    let names: Vec<&str> = input
        .get("questions")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(|q| q.get("name").and_then(Value::as_str).map(str::trim))
        .filter(|s| !s.is_empty())
        .collect();
    if names.is_empty() {
        return None;
    }
    if names.len() <= MAX_INLINE_QUESTIONS {
        return Some(names.join(", "));
    }
    let head = names[..MAX_INLINE_QUESTIONS - 1].join(", ");
    Some(format!("{head}, +{}", names.len() - (MAX_INLINE_QUESTIONS - 1)))
}

fn classify_files_summary(input: &Value) -> Option<String> {
    let names: Vec<&str> = input
        .get("files")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(|item| {
            let raw = item.as_str()?.trim();
            if raw.is_empty() {
                return None;
            }
            let clean = raw.split(['?', '#']).next().unwrap_or(raw);
            Some(clean.rsplit(['/', '\\']).find(|s| !s.is_empty()).unwrap_or(raw))
        })
        .collect();
    let first = *names.first()?;
    Some(if names.len() == 1 { first.to_owned() } else { format!("{first}, +{}", names.len() - 1) })
}

/// One-line subtitle for a failed `classify` call's error card.
pub(super) fn classify_subtitle(c: &Call<'_>) -> Option<String> {
    let inp = c.payload.input();
    inp.get("input")
        .and_then(classify_input_text)
        .and_then(|s| first_line_preview(&s))
        .or_else(|| classify_files_summary(&inp))
}

#[inline(never)]
fn section(p: &Pal, key: &'static str, label: &str, value: String, mono: bool) -> El {
    let font = if mono { TOOL_CODE } else { UI };
    col()
        .key(key)
        .w_full()
        .gap(3.0)
        .child(text(label).font(TOOL_CODE).color(p.muted))
        .child(readable(p, text(value).font(font).color(p.text).wrap_anywhere()).w_full())
}

#[inline(never)]
fn detail_card(p: &Pal, sections: Vec<El>, footer: Option<String>) -> El {
    let mut card = col()
        .key("generate-detail-card")
        .w_full()
        .px(12.0)
        .py(10.0)
        .gap(10.0)
        .radius(6.0)
        .fill(p.layer1)
        .border(crate::scroller::border_width(0.5), p.border)
        .border_layout()
        .children(sections);
    if let Some(foot) = footer.filter(|s| !s.is_empty()) {
        card = card.child(
            row()
                .key("footer")
                .w_full()
                .pt(2.0)
                .child(text(foot).font(TOOL_CODE).color(p.faint)),
        );
    }
    body(card, false, crate::timeline::rhythm::S - 6.0)
}

fn resolved_model_footer(c: &Call<'_>, input_model: Option<&str>) -> Option<String> {
    let meta = c.payload.metadata();
    meta.get("model")
        .and_then(Value::as_str)
        .or(input_model)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Renders a `generate_text` row (`Generate text <prompt>` / `Generating text <prompt>`),
/// showing the trailing model display name only when `input.model` is explicitly passed.
pub fn text_tool<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    let inp = c.payload.input();
    let running = busy(c.status, cx.live);
    let prompt = inp.get("prompt").and_then(Value::as_str);
    let input_model = inp.get("model").and_then(Value::as_str);
    let opens = !running && (!c.summary().input.empty_input || super::output_len(c) > 0);
    let d = Display::of(s, cx, c, opens);
    let title = if d.busy() {
        opencode_i18n::t!("rune.generateTool.textRunning")
    } else {
        opencode_i18n::t!("rune.generateTool.text")
    };
    let subtitle = prompt
        .and_then(first_line_preview)
        .or_else(|| c.summary().input.prompt_title_line().filter(|s| !s.is_empty()).map(str::to_owned));
    let trailing = trailing_meta(p, model_override_label(input_model, &|m| s.model_name(m)));
    let t = Trigger {
        title: title.into(),
        subtitle,
        ..Default::default()
    };
    let press = if opens { Press::Toggle(super::key(c.id)) } else { Press::None };
    let line = trigger(s, p, cx, c, d, t, press, trailing);
    disclosure(s, line, d, || {
        let mut sections = Vec::new();
        if let Some(sys) = inp.get("system").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            sections.push(section(p, "system", opencode_i18n::t!("rune.generateTool.system"), sys.to_owned(), false));
        }
        if let Some(pr) = prompt.map(str::trim).filter(|s| !s.is_empty()) {
            sections.push(section(p, "prompt", opencode_i18n::t!("rune.generateTool.prompt"), pr.to_owned(), false));
        }
        let out = output(c);
        let out = out.trim();
        if !out.is_empty() {
            sections.push(section(p, "output", opencode_i18n::t!("rune.generateTool.output"), out.to_owned(), false));
        }
        let mut foot_parts = Vec::new();
        if let Some(m) = resolved_model_footer(c, input_model) {
            foot_parts.push(m);
        }
        if inp.get("schema").is_some_and(|v| !v.is_null()) {
            foot_parts.push("schema".to_owned());
        }
        let footer = (!foot_parts.is_empty()).then(|| foot_parts.join(" · "));
        detail_card(p, sections, footer)
    })
}

/// Renders a `classify` row (`Classify <input> · <questions>` / `Classifying <input> · <questions>`),
/// showing the trailing model display name only when `input.model` is explicitly passed.
pub fn classify_tool<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    let inp = c.payload.input();
    let running = busy(c.status, cx.live);
    let raw_input = inp.get("input").and_then(classify_input_text);
    let input_model = inp.get("model").and_then(Value::as_str);
    let opens = !running && (!c.summary().input.empty_input || super::output_len(c) > 0);
    let d = Display::of(s, cx, c, opens);
    let title = if d.busy() {
        opencode_i18n::t!("rune.classifyTool.running")
    } else {
        opencode_i18n::t!("rune.classifyTool.title")
    };
    let subtitle = raw_input
        .as_deref()
        .and_then(first_line_preview)
        .or_else(|| classify_files_summary(&inp));
    let matches = classify_question_names(&inp);
    let trailing = trailing_meta(p, model_override_label(input_model, &|m| s.model_name(m)));
    let t = Trigger {
        title: title.into(),
        subtitle,
        matches,
        ..Default::default()
    };
    let press = if opens { Press::Toggle(super::key(c.id)) } else { Press::None };
    let line = trigger(s, p, cx, c, d, t, press, trailing);
    disclosure(s, line, d, || {
        let mut sections = Vec::new();
        if let Some(txt) = raw_input.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            sections.push(section(p, "input", opencode_i18n::t!("rune.generateTool.input"), txt.to_owned(), false));
        }
        if let Some(files) = inp.get("files").and_then(Value::as_array) {
            let lines: Vec<&str> = files.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).collect();
            if !lines.is_empty() {
                sections.push(section(p, "files", opencode_i18n::t!("rune.generateTool.files"), lines.join("\n"), true));
            }
        }
        if let Some(qs) = inp.get("questions").and_then(Value::as_array) {
            let lines: Vec<String> = qs
                .iter()
                .filter_map(|q| {
                    let name = q.get("name").and_then(Value::as_str)?.trim();
                    if name.is_empty() {
                        return None;
                    }
                    let inst = q.get("instructions").and_then(Value::as_str).map(str::trim).unwrap_or("");
                    Some(if inst.is_empty() { name.to_owned() } else { format!("{name} — {inst}") })
                })
                .collect();
            if !lines.is_empty() {
                sections.push(section(p, "questions", opencode_i18n::t!("rune.generateTool.questions"), lines.join("\n"), false));
            }
        }
        let out = output(c);
        let out = out.trim();
        if !out.is_empty() {
            sections.push(section(p, "output", opencode_i18n::t!("rune.generateTool.output"), out.to_owned(), true));
        }
        detail_card(p, sections, resolved_model_footer(c, input_model))
    })
}