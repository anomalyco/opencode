//! Live progress cards for media-generating tool calls (`generate_image`, `generate_video`,
//! `generate_speech`) and unified handoff of their finished outputs to [`crate::media::gallery`].
//!
//! While a render runs, a visual call (`generate_video`, `generate_image`) holds a fixed 16:9
//! monochrome frame from frame 0 (no height shift as progress metadata or window previews arrive),
//! with tabular rolling odometer counters (`rendered_s`, `eta_s`, `window`/`total_windows`) and
//! an optional preview-window action. Speech calls draw a compact monochrome bar.
//!
//! Once a call completes, its saved local paths (from typed `attachments`, `paths`/`mimeTypes`,
//! `path`, or output text) are deduplicated against prose mentions in the same turn and handed
//! directly to [`crate::media::gallery::render_gallery`], sharing one unified bento/lightbox,
//! video stage, and click-to-load audio player across the timeline.

use std::collections::HashMap;

use opencode_kit::model::{JobInfo, JobProgress, Message, Part, ToolPart, ToolPayload, ToolStatus};
use rune::{El, Tx, col, el, row, text};
use serde_json::Value;

use super::{Call, Ctx, Display, Press, Trigger, body, busy, output, still, trigger};
use crate::TimelineHost;
use crate::focus::FocusExt as _;
use crate::media::knobs::{Config as MediaConfig, Dedupe};
use crate::media::parse::{MediaTag, inline_media_tag, same_media_file};
use crate::odometer::{odometer, odometer_end};
use crate::palette::Pal;
use crate::style::{UI, UI_SMALL};

const SLOT_MIN_W: f32 = 240.0;
const SLOT_MAX_W: f32 = 400.0;
const SLOT_RADIUS: f32 = 6.0;

/// Which media modality a media-generating tool call produces, matching plain or namespaced
/// (`generate_image`, `generate_video`, `generate_speech`, `generate_audio`) tool names.
pub fn media_tool(name: &str) -> Option<MediaTag> {
    let base = crate::turns::codemode::split_tool_namespace(name).map_or(name, |(_, b)| b);
    match base {
        "generate_image" => Some(MediaTag::Image),
        "generate_video" => Some(MediaTag::Video),
        "generate_speech" | "generate_audio" => Some(MediaTag::Audio),
        _ => None,
    }
}

fn attachment_type(kind: MediaTag) -> &'static str {
    match kind {
        MediaTag::Image => "image",
        MediaTag::Video => "video",
        MediaTag::Audio => "audio",
    }
}

fn is_local_media(path: &str) -> bool {
    !path.is_empty() && !path.contains("://") && inline_media_tag(path).is_some()
}

fn output_paths(text: &str) -> Vec<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed) {
        let mut out = Vec::new();
        for key in [
            "path", "file", "output", "url", "paths", "files", "outputs", "urls",
        ] {
            match map.get(key) {
                Some(Value::String(s)) if is_local_media(s) => out.push(s.clone()),
                Some(Value::Array(items)) => {
                    out.extend(
                        items
                            .iter()
                            .filter_map(Value::as_str)
                            .filter(|s| is_local_media(s))
                            .map(str::to_owned),
                    );
                }
                _ => {}
            }
        }
        return out;
    }
    trimmed
        .split(|c: char| c.is_whitespace() || "`'\"<>[](),".contains(c))
        .map(|t| t.trim_end_matches('.'))
        .filter(|t| is_local_media(t))
        .map(str::to_owned)
        .collect()
}

/// Completed local file paths for a media tool call: typed `attachments` first, then `paths`
/// (filtered by extension or parallel `mimeTypes`), then `path`, then plain output text.
pub fn saved_paths(kind: MediaTag, metadata_raw: &str, output_text: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(metadata_raw) {
        if let Some(items) = map.get("attachments").and_then(Value::as_array) {
            for item in items {
                if item["type"].as_str() == Some(attachment_type(kind))
                    && let Some(path) = item["path"].as_str().filter(|p| is_local_media(p))
                {
                    out.push(path.to_owned());
                }
            }
        }
        if out.is_empty()
            && let Some(paths) = map
                .get("paths")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>())
        {
            let mimes = map.get("mimeTypes").and_then(Value::as_array).map(|a| {
                a.iter()
                    .map(|m| m.as_str().unwrap_or(""))
                    .collect::<Vec<_>>()
            });
            let mime_kind = |m: &str| match m.split(';').next().unwrap_or("") {
                m if m.starts_with("image/") => Some(MediaTag::Image),
                m if m.starts_with("video/") => Some(MediaTag::Video),
                m if m.starts_with("audio/") => Some(MediaTag::Audio),
                _ => None,
            };
            out = paths
                .iter()
                .enumerate()
                .filter(|(i, p)| {
                    !p.contains("://")
                        && (inline_media_tag(p) == Some(kind)
                            || mimes.as_ref().is_some_and(|m| {
                                mime_kind(m.get(*i).copied().unwrap_or("")) == Some(kind)
                            }))
                })
                .map(|(_, p)| (*p).to_owned())
                .collect();
        }
        if out.is_empty()
            && let Some(path) = map
                .get("path")
                .and_then(Value::as_str)
                .filter(|p| is_local_media(p))
        {
            out.push(path.to_owned());
        }
    }
    if out.is_empty() {
        out = output_paths(output_text);
    }
    out
}

/// Completed saved media paths for `part`, used by [`crate::media::turn::turn_tool_media`] so
/// turn-level galleries can deduplicate against media tools when `Dedupe::Tools` is active.
pub fn saved_tool_paths(part: &ToolPart) -> Vec<String> {
    let Some(kind) = media_tool(&part.name) else {
        return Vec::new();
    };
    if part.status != ToolStatus::Completed {
        return Vec::new();
    }
    let meta = part.payload.raw_metadata();
    let out = part.payload.output(&part.status);
    saved_paths(kind, &meta, out.as_deref().unwrap_or(""))
}

/// Whether completed media call `name` hands its own saved outputs to the unified gallery under
/// its tool row, so the sibling `ToolPart.files` strip doesn't render the same asset twice.
pub fn own_media(name: &str, status: &ToolStatus, payload: &ToolPayload) -> bool {
    let Some(kind) = media_tool(name) else {
        return false;
    };
    if *status != ToolStatus::Completed {
        return false;
    }
    let meta = payload.raw_metadata();
    let out = payload.output(status);
    !saved_paths(kind, &meta, out.as_deref().unwrap_or("")).is_empty()
}

fn job_id_of(metadata_raw: &str) -> Option<String> {
    let value = serde_json::from_str::<Value>(metadata_raw).ok()?;
    let obj = value.as_object()?;
    ["jobID", "job_id"]
        .iter()
        .find_map(|k| obj.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Stamp of the background job a completed media call follows, so its row rebuilds as job
/// progress arrives and again when the job leaves the running set.
pub fn job_stamp<S: TimelineHost>(s: &S, name: &str, payload: &ToolPayload) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    media_tool(name)?;
    let id = job_id_of(&payload.raw_metadata())?;
    let mut h = std::hash::DefaultHasher::new();
    match s.running_job(&id).filter(JobInfo::is_running) {
        Some(job) => {
            true.hash(&mut h);
            if let Some(p) = job.progress.as_ref() {
                [p.progress, p.total, p.eta_seconds]
                    .map(|v| v.map(f64::to_bits))
                    .hash(&mut h);
                (&p.message, &p.phase, &p.previews).hash(&mut h);
            }
        }
        None => false.hash(&mut h),
    }
    Some(h.finish())
}

fn live_job<S: TimelineHost>(s: &S, c: &Call) -> Option<JobInfo> {
    let meta = c.payload.raw_metadata();
    let id = job_id_of(&meta)?;
    s.running_job(&id).filter(JobInfo::is_running)
}

/// Whether media call `c` currently displays a body below its trigger row (live monochrome
/// progress card while running or tracking an active background job, or unified gallery handoff
/// once completed).
pub fn shows_body<S: TimelineHost>(s: &S, cx: Ctx, c: &Call) -> bool {
    let Some(kind) = media_tool(c.name) else {
        return false;
    };
    if busy(c.status, cx.live) || live_job(s, c).is_some() {
        return true;
    }
    if *c.status != ToolStatus::Completed {
        return false;
    }
    !filtered_paths(s, &cx, c, kind).is_empty()
}

struct Render {
    progress: Option<f32>,
    message: Option<String>,
    message_value: Option<f64>,
    window: Option<u64>,
    total_windows: Option<u64>,
    rendered_s: Option<f64>,
    duration_s: Option<f64>,
    eta_s: Option<f64>,
    phase: Option<String>,
    refine_step: Option<u64>,
    refine_total: Option<u64>,
    previews: Vec<String>,
}

fn render_from_job(job: &JobProgress, input: &Value) -> Render {
    let progress = match (job.progress, job.total) {
        (Some(p), Some(t)) if p.is_finite() && t.is_finite() && t > 0.0 => {
            Some((p / t).clamp(0.0, 1.0) as f32)
        }
        (Some(p), None) if p.is_finite() && p >= 0.0 => {
            let norm = if p > 1.0 { p / 100.0 } else { p };
            Some(norm.clamp(0.0, 1.0) as f32)
        }
        _ => None,
    };
    let previews = job
        .previews
        .iter()
        .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
        .cloned()
        .collect::<Vec<_>>();
    Render {
        progress,
        message: job.message.clone(),
        message_value: job.progress.filter(|v| v.is_finite()),
        window: None,
        total_windows: None,
        rendered_s: None,
        duration_s: input["duration"]
            .as_f64()
            .filter(|v| v.is_finite() && *v > 0.0),
        eta_s: job.eta_seconds.filter(|v| v.is_finite() && *v >= 0.0),
        phase: job.phase.clone(),
        refine_step: None,
        refine_total: None,
        previews,
    }
}

fn render_progress(raw: &str, input: &Value) -> Render {
    let map = serde_json::from_str::<Value>(raw).ok();
    let obj = map.as_ref().and_then(Value::as_object);
    let num = |keys: &[&str]| {
        let obj = obj?;
        keys.iter()
            .find_map(|k| obj.get(*k).and_then(Value::as_f64))
            .filter(|v| v.is_finite() && *v >= 0.0)
    };
    let whole = |keys: &[&str]| {
        let obj = obj?;
        keys.iter()
            .find_map(|k| obj.get(*k).and_then(Value::as_u64))
    };
    let text_field = |keys: &[&str]| {
        let obj = obj?;
        keys.iter()
            .find_map(|k| obj.get(*k).and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let previews = obj
        .and_then(|o| {
            ["previews", "previewUrls", "preview_urls"]
                .iter()
                .find_map(|k| o.get(*k).and_then(Value::as_array))
        })
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let raw_progress = num(&["progress"]);
    let total = num(&["total"]);
    let progress = match (raw_progress, total) {
        (Some(p), Some(t)) if t > 0.0 => Some((p / t).clamp(0.0, 1.0) as f32),
        (Some(v), _) => {
            let norm = if v > 1.0 { v / 100.0 } else { v };
            Some(norm.clamp(0.0, 1.0) as f32)
        }
        _ => None,
    };
    Render {
        progress,
        message: text_field(&["message"]),
        message_value: raw_progress,
        window: whole(&["window"]),
        total_windows: whole(&["totalWindows", "total_windows"]),
        rendered_s: num(&["renderedSeconds", "rendered_s"]),
        duration_s: num(&["durationSeconds", "duration_s"]).or_else(|| {
            input["duration"]
                .as_f64()
                .filter(|v| v.is_finite() && *v > 0.0)
        }),
        eta_s: num(&["etaSeconds", "eta_s"]),
        phase: text_field(&["phase"]),
        refine_step: whole(&["refineStep", "refine_step"]),
        refine_total: whole(&["refineTotal", "refine_total"]),
        previews,
    }
}

fn whole_s(v: f64) -> u64 {
    v.round().max(0.0) as u64
}

fn prompt_of(c: &Call) -> Option<String> {
    let input = c.payload.input();
    let line = input["prompt"]
        .as_str()
        .or_else(|| input["input"].as_str())
        .or_else(|| input["script"].as_str())?
        .lines()
        .next()?
        .trim();
    let mut cut = line
        .char_indices()
        .nth(100)
        .map_or(line, |(at, _)| &line[..at]);
    if cut.len() < line.len() {
        cut = cut.trim_end();
    }
    (!cut.is_empty()).then(|| {
        format!(
            "{cut}{}",
            if cut.len() < line.len() {
                "\u{2026}"
            } else {
                ""
            }
        )
    })
}

#[inline(never)]
fn turn_prose_media_in(t: &opencode_kit::model::Transcript, call_id: &str) -> Option<Vec<String>> {
    let idx = t.messages.iter().position(|m| match m {
        Message::Assistant(a) => a
            .parts
            .iter()
            .any(|part| matches!(part, Part::Tool(tp) if &*tp.id == call_id)),
        Message::Note { step, .. } => step
            .parts
            .iter()
            .any(|part| matches!(part, Part::Tool(tp) if &*tp.id == call_id)),
        _ => false,
    })?;
    let range = crate::media::turn::turn_range(t, idx);
    Some(crate::media::turn::turn_media(&t.messages[range], "", &[]))
}

/// Media paths already named in assistant prose of the same turn, used to suppress duplicate
/// tool-row media when `Dedupe::Reply` is enabled.
fn turn_prose_media<S: TimelineHost>(s: &S, session: &str, call_id: &str) -> Vec<String> {
    s.with_transcript(session, |t| turn_prose_media_in(t, call_id))
        .flatten()
        .unwrap_or_default()
}

fn filtered_paths<S: TimelineHost>(s: &S, cx: &Ctx, c: &Call, kind: MediaTag) -> Vec<String> {
    let meta = c.payload.raw_metadata();
    let out = output(c);
    let paths = saved_paths(kind, &meta, &out);
    if paths.is_empty() {
        return paths;
    }
    let cfg = MediaConfig::read(s.transcript_media(), s.knobs());
    if cfg.enabled && cfg.dedupe == Dedupe::Reply {
        let prose = turn_prose_media(s, cx.session, c.id);
        if !prose.is_empty() {
            return paths
                .into_iter()
                .filter(|path| !prose.iter().any(|other| same_media_file(other, path)))
                .collect();
        }
    }
    paths
}

/// Renders a media tool row: its trigger plus either the live monochrome progress card while
/// running or the unified gallery handoff once completed.
pub fn tool<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    let Some(kind) = media_tool(c.name) else {
        return super::lists::generic(s, p, cx, c);
    };
    let title = match kind {
        MediaTag::Image => opencode_i18n::t!("rune.mediaTool.image"),
        MediaTag::Video => opencode_i18n::t!("rune.mediaTool.video"),
        MediaTag::Audio => opencode_i18n::t!("rune.mediaTool.speech"),
    };
    let d = Display::of(s, cx, c, false);
    let t = Trigger {
        title: title.into(),
        subtitle: prompt_of(c),
        ..Default::default()
    };
    let card = still(trigger(s, p, cx, c, d, t, Press::None, None));
    let job = live_job(s, c);
    if busy(c.status, cx.live) || job.is_some() {
        return card.child(running_body(
            s,
            p,
            c,
            kind,
            job.as_ref().and_then(|j| j.progress.as_ref()),
        ));
    }
    match finished_body(s, p, &cx, c, kind) {
        Some(done) => card.child(done),
        None => card,
    }
}

#[inline(never)]
fn preview_button_face(p: &Pal, url: &str) -> El {
    let label = opencode_i18n::t!("rune.mediaTool.render.preview");
    el().key("preview-btn")
        .role("button")
        .h(24.0)
        .px(10.0)
        .center_y()
        .radius(5.0)
        .fill(p.layer3)
        .hover(p.hover)
        .press(p.pressed)
        .box_shadow(Pal::ring_in(p.border))
        .focusable(true)
        .focus_default(p)
        .label(label)
        .help(url.to_owned())
        .child(text(label.to_owned()).font(UI_SMALL).color(p.text))
}

#[inline(never)]
fn running_body_frame(
    p: &Pal,
    call_id: &str,
    kind: MediaTag,
    r: &Render,
    avail: f32,
    preview_btn: Option<El>,
) -> El {
    let slot_w = if avail > 0.0 {
        avail.min(SLOT_MAX_W).max(SLOT_MIN_W.min(avail))
    } else {
        SLOT_MAX_W
    }
    .round();
    let slot_h = (slot_w * 9.0 / 16.0).round();

    let mut meta_left = row()
        .key("meta-left")
        .gap(10.0)
        .center_y()
        .shrink()
        .min_w(0.0);
    let mut has_left = false;

    if let Some(msg) = &r.message {
        has_left = true;
        let child = match r.message_value {
            Some(val) => odometer(
                format!("media-msg-{call_id}"),
                msg.clone(),
                val,
                UI_SMALL,
                p.muted,
            ),
            None => text(msg.clone()).font(UI_SMALL).color(p.muted),
        };
        meta_left = meta_left.child(child);
    } else {
        let refining = r
            .phase
            .as_deref()
            .is_some_and(|ph| ph.eq_ignore_ascii_case("refining"));
        if refining && let (Some(step), Some(total)) = (r.refine_step, r.refine_total) {
            has_left = true;
            let label = opencode_i18n::t!(
                "rune.mediaTool.render.refiningStep",
                step = step,
                total = total
            )
            .to_string();
            meta_left = meta_left.child(odometer(
                format!("media-refine-{call_id}"),
                label,
                step as f64,
                UI_SMALL,
                p.muted,
            ));
        } else if refining {
            has_left = true;
            meta_left = meta_left.child(
                text(opencode_i18n::t!("rune.mediaTool.render.refining").to_string())
                    .font(UI_SMALL)
                    .color(p.muted),
            );
        } else if let (Some(w), Some(total)) = (r.window, r.total_windows) {
            has_left = true;
            let label =
                opencode_i18n::t!("rune.mediaTool.render.window", window = w, total = total)
                    .to_string();
            meta_left = meta_left.child(odometer(
                format!("media-win-{call_id}"),
                label,
                w as f64,
                UI_SMALL,
                p.muted,
            ));
        }

        if let Some(now) = r.rendered_s {
            has_left = true;
            let secs = whole_s(now);
            let label = match r.duration_s {
                Some(total) => format!("{secs}s / {}s", whole_s(total)),
                None => format!("{secs}s"),
            };
            meta_left = meta_left.child(odometer(
                format!("media-rendered-{call_id}"),
                label,
                secs as f64,
                UI_SMALL,
                p.text,
            ));
        }
    }

    if !has_left {
        let fallback = match r.progress {
            Some(frac) => {
                let pct = (frac * 100.0).round() as u64;
                odometer(
                    format!("media-pct-{call_id}"),
                    format!("{pct}%"),
                    pct as f64,
                    UI_SMALL,
                    p.muted,
                )
            }
            None => text(opencode_i18n::t!("rune.mediaTool.render.rendering").to_string())
                .font(UI_SMALL)
                .color(p.muted),
        };
        meta_left = meta_left.child(fallback);
    }

    let mut meta_bar = row()
        .key("meta")
        .w_full()
        .gap(10.0)
        .center_y()
        .justify_between()
        .child(meta_left);
    if let Some(eta) = r.eta_s {
        let secs = whole_s(eta);
        let eta_label = opencode_i18n::t!("rune.mediaTool.render.eta", seconds = secs).to_string();
        meta_bar = meta_bar.child(odometer_end(
            format!("media-eta-{call_id}"),
            eta_label,
            secs as f64,
            UI_SMALL,
            p.muted,
        ));
    }

    let frac = r.progress.unwrap_or(0.0);
    let track = el()
        .key("track")
        .w_full()
        .h(3.0)
        .radius(1.5)
        .fill(p.layer3)
        .child(
            el().key("fill")
                .h(3.0)
                .w_frac(frac)
                .radius(1.5)
                .fill(p.muted)
                .inert(),
        );

    if kind == MediaTag::Audio {
        let compact = col()
            .key("render-audio")
            .w(slot_w)
            .px(10.0)
            .py(10.0)
            .gap(8.0)
            .radius(SLOT_RADIUS)
            .fill(p.layer2)
            .box_shadow(Pal::ring_in(p.border))
            .child(meta_bar)
            .child(track);
        return body(compact, true, 8.0);
    }

    let center_label = match r.progress {
        Some(f) if f > 0.0 => {
            let pct = (f * 100.0).round() as u64;
            odometer(
                format!("media-stage-pct-{call_id}"),
                format!("{pct}%"),
                pct as f64,
                UI,
                p.muted,
            )
        }
        _ => text(opencode_i18n::t!("rune.mediaTool.render.rendering").to_string())
            .font(UI)
            .color(p.faint),
    };

    let stage = col()
        .key("stage-16x9")
        .w(slot_w)
        .h(slot_h)
        .px(12.0)
        .py(12.0)
        .justify_between()
        .radius(SLOT_RADIUS)
        .fill(p.layer2)
        .box_shadow(Pal::ring_in(p.border))
        .child(
            row()
                .key("stage-top")
                .w_full()
                .justify_end()
                .children(preview_btn),
        )
        .child(
            el().key("stage-center")
                .w_full()
                .center()
                .child(center_label),
        )
        .child(
            col()
                .key("stage-foot")
                .w_full()
                .gap(6.0)
                .child(meta_bar)
                .child(track),
        )
        .shrink();
    body(stage, true, 8.0)
}

/// Monochrome live progress card. Visual renders (`Video`, `Image`) reserve a fixed 16:9 slot
/// from frame 0 so progress updates and previews never cause vertical layout shift; generic
/// [`JobProgress`] labels and `eta_s` roll through Rune's tabular odometer.
fn running_body<S: TimelineHost>(
    s: &S,
    p: &Pal,
    c: &Call,
    kind: MediaTag,
    job_progress: Option<&JobProgress>,
) -> El {
    let meta = c.payload.raw_metadata();
    let input = c.payload.input();
    let r = match job_progress {
        Some(jp) => render_from_job(jp, &input),
        None => render_progress(&meta, &input),
    };
    let preview_btn = r.previews.last().map(|url| {
        let target = url.clone();
        preview_button_face(p, url).on_press(move |s: &mut S, tx: &mut Tx| s.open_link(&target, tx))
    });
    running_body_frame(p, c.id, kind, &r, crate::genui::width(s), preview_btn)
}

/// Hands completed image/video/audio files directly to the unified [`crate::media::gallery`]
/// renderer after deduplicating against prose mentions in the same turn.
fn finished_body<S: TimelineHost>(
    s: &S,
    p: &Pal,
    cx: &Ctx,
    c: &Call,
    kind: MediaTag,
) -> Option<El> {
    if *c.status != ToolStatus::Completed {
        return None;
    }
    let paths = filtered_paths(s, cx, c, kind);
    if paths.is_empty() {
        return None;
    }
    let cfg = MediaConfig::read(true, s.knobs());
    let width = crate::genui::width(s).max(320.0);
    let gallery_key = format!("tool-media-{}", c.id);
    let folders = HashMap::new();
    let content = crate::media::gallery::render_gallery(
        s,
        p,
        cx.session,
        &gallery_key,
        &gallery_key,
        &paths,
        &[],
        &folders,
        &cfg,
        width,
        false,
        None,
    )
    .unwrap_or_else(|| {
        let names: Vec<_> = paths
            .iter()
            .map(|path| (opencode_kit::path::basename(path).to_owned(), false))
            .collect();
        super::lists::loaded_item(
            s,
            p,
            opencode_i18n::t!("rune.mediaTool.saved"),
            &names,
            None,
        )
        .w_full()
    });
    Some(body(content, true, 8.0))
}
