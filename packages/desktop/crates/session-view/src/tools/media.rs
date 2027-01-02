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

mod wire;

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
pub(super) use wire::{cache_bytes, rest_trim};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(super) fn cache_bytes() -> usize {
    crate::diagram::DetailsSplitBridge::media_tool_cache_bytes()
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(super) fn rest_trim(full_rest: bool) {
    crate::diagram::DetailsSplitBridge::media_tool_rest_trim(full_rest);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn cache_bytes_impl() -> usize {
    wire::cache_bytes()
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn rest_trim_impl(full_rest: bool) {
    wire::rest_trim(full_rest);
}

use std::collections::HashMap;

use opencode_kit::model::{JobInfo, JobProgress, Message, Part, ToolPart, ToolPayload, ToolStatus};
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, col, el, row, text, text_static};

use super::{Call, Ctx, Trigger, body, busy};
use crate::TimelineHost;
use crate::focus::FocusExt as _;
use crate::media::knobs::{Config as MediaConfig, Dedupe};
use crate::media::parse::{MediaTag, same_media_file};
use crate::odometer::{odometer, odometer_end};
use crate::palette::Pal;
use crate::style::{UI, UI_SMALL};

const SLOT_MIN_W: f32 = 240.0;
const SLOT_MAX_W: f32 = 400.0;
const SLOT_RADIUS: f32 = 6.0;

/// Which media modality a media-generating tool call produces, matching plain or namespaced
/// (`generate.image`, `generate.video`, `generate_image`, `generate_video`, `generate_speech`,
/// `generate_audio`) tool names.
pub fn media_tool(name: &str) -> Option<MediaTag> {
    match name {
        "generate.image" => return Some(MediaTag::Image),
        "generate.video" => return Some(MediaTag::Video),
        _ => {}
    }
    let base = crate::turns::codemode::split_tool_namespace(name).map_or(name, |(_, b)| b);
    match base {
        "generate_image" => Some(MediaTag::Image),
        "generate_video" => Some(MediaTag::Video),
        "generate_speech" | "generate_audio" => Some(MediaTag::Audio),
        _ => None,
    }
}

/// Completed local file paths for a media tool call: typed `attachments` first, then `paths`
/// (filtered by extension or parallel `mimeTypes`), then `path`, then plain output text.
pub fn saved_paths(kind: MediaTag, metadata_raw: &str, output_text: &str) -> Vec<String> {
    wire::parse_saved_paths(kind, metadata_raw, output_text)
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
    wire::media_meta(kind, &part.payload)
        .saved_paths
        .iter()
        .map(|s| (&**s).to_owned())
        .collect()
}

/// Whether completed media call `name` hands its own saved outputs to the unified gallery under
/// its tool row, so the sibling `ToolPart.files` strip doesn't render the same asset twice.
#[inline]
pub fn own_media(name: &str, status: &ToolStatus, payload: &ToolPayload) -> bool {
    let Some(kind) = media_tool(name) else {
        return false;
    };
    if *status != ToolStatus::Completed {
        return false;
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { !wire::media_meta(kind, payload).saved_paths.is_empty() }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { crate::diagram::DetailsSplitBridge::media_tool_own_media(kind, payload) }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn own_media_impl(kind: MediaTag, payload: &ToolPayload) -> bool {
    !wire::media_meta(kind, payload).saved_paths.is_empty()
}

struct ToolGalleryArgs<'a> {
    session: &'a str,
    gallery_key: &'a str,
    paths: &'a [String],
    folders: &'a HashMap<String, String>,
    cfg: &'a MediaConfig,
    width: f32,
    call_id: &'a str,
}

mod ops {
    use opencode_kit::model::{JobInfo, Transcript};
    use rune::{El, Tx};
    use rune_knobs::Knobs;

    use super::super::lists::loaded_item;
    use super::super::{Call, Ctx, Display, Press, Trigger, still, trigger};
    use super::ToolGalleryArgs;
    use crate::TimelineHost;
    use crate::palette::Pal;

    pub(super) trait MediaToolOps: 'static {
        fn running_job(&self, job_id: &str) -> Option<JobInfo>;
        fn transcript_media(&self) -> bool;
        fn knobs(&self) -> &Knobs;
        fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript));
        fn display_of(&self, cx: Ctx<'_>, c: &Call<'_>, opens: bool) -> Display;
        fn trigger_still(&self, p: &Pal, cx: Ctx<'_>, c: &Call<'_>, d: Display, t: Trigger, action: Option<El>) -> El;
        fn model_name(&self, model: &opencode_kit::model::ModelRef) -> String;
        fn genui_width(&self) -> f32;
        fn wire_open_link(&self, btn: El, target: String) -> El;
        fn render_gallery(&self, p: &Pal, a: ToolGalleryArgs<'_>) -> Option<El>;
        fn loaded_item(&self, p: &Pal, label: &str, values: &[(&str, bool)]) -> El;
    }

    const _: Option<&dyn MediaToolOps> = None;

    impl<S: TimelineHost> MediaToolOps for S {
        fn running_job(&self, job_id: &str) -> Option<JobInfo> {
            <S as TimelineHost>::running_job(self, job_id)
        }

        fn transcript_media(&self) -> bool {
            <S as TimelineHost>::transcript_media(self)
        }

        fn knobs(&self) -> &Knobs {
            <S as TimelineHost>::knobs(self)
        }

        fn visit_transcript(&self, session: &str, f: &mut dyn FnMut(&Transcript)) {
            let _ = <S as TimelineHost>::with_transcript(self, session, f);
        }

        fn display_of(&self, cx: Ctx<'_>, c: &Call<'_>, opens: bool) -> Display { Display::of(self, cx, c, opens) }
        fn trigger_still(&self, p: &Pal, cx: Ctx<'_>, c: &Call<'_>, d: Display, t: Trigger, action: Option<El>) -> El {
            still(trigger(self, p, cx, c, d, t, Press::None, action))
        }
        fn model_name(&self, model: &opencode_kit::model::ModelRef) -> String {
            <S as TimelineHost>::model_name(self, model)
        }
        fn genui_width(&self) -> f32 { crate::genui::width(self) }
        fn wire_open_link(&self, btn: El, target: String) -> El {
            btn.on_press(move |s: &mut S, tx: &mut Tx| s.open_link(&target, tx))
        }
        fn render_gallery(&self, p: &Pal, a: ToolGalleryArgs<'_>) -> Option<El> {
            crate::media::gallery::render_gallery(
                self, p, a.session, a.gallery_key, a.gallery_key, a.paths, &[], a.folders, a.cfg,
                a.width, false, crate::media::turn::Origin::Tool(a.call_id),
            )
        }
        fn loaded_item(&self, p: &Pal, label: &str, values: &[(&str, bool)]) -> El {
            loaded_item(self, p, label, values, None)
        }
    }
}

/// Stamp of the background job a completed media call follows, so its row rebuilds as job
/// progress arrives and again when the job leaves the running set.
#[inline]
pub fn job_stamp<S: TimelineHost>(s: &S, name: &str, payload: &ToolPayload) -> Option<u64> {
    let kind = media_tool(name)?;
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { job_stamp_inner(s, kind, payload) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { crate::diagram::DetailsSplitBridge::media_tool_job_stamp(s, kind, payload) }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn job_stamp_impl<S: TimelineHost>(
    s: &S,
    kind: MediaTag,
    payload: &ToolPayload,
) -> Option<u64> {
    job_stamp_inner(s, kind, payload)
}

#[inline(never)]
fn job_stamp_inner(s: &dyn ops::MediaToolOps, kind: MediaTag, payload: &ToolPayload) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let meta = wire::media_meta(kind, payload);
    let id = meta.job_id.as_deref()?;
    let mut h = std::hash::DefaultHasher::new();
    match s.running_job(id).filter(JobInfo::is_running) {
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

#[inline(never)]
fn live_job(s: &dyn ops::MediaToolOps, meta: &wire::MediaMeta) -> Option<JobInfo> {
    let id = meta.job_id.as_deref()?;
    s.running_job(id).filter(JobInfo::is_running)
}

/// Whether media call `c` currently displays a body below its trigger row (live monochrome
/// progress card while running or tracking an active background job, or unified gallery handoff
/// once completed).
#[inline]
pub fn shows_body<S: TimelineHost>(s: &S, cx: Ctx, c: &Call) -> bool {
    let Some(kind) = media_tool(c.name) else {
        return false;
    };
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { shows_body_inner(s, cx, c, kind) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { crate::diagram::DetailsSplitBridge::media_tool_shows_body(s, cx, c, kind) }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn shows_body_impl<S: TimelineHost>(
    s: &S,
    cx: Ctx<'_>,
    c: &Call<'_>,
    kind: MediaTag,
) -> bool {
    shows_body_inner(s, cx, c, kind)
}

#[inline(never)]
fn shows_body_inner(s: &dyn ops::MediaToolOps, cx: Ctx, c: &Call, kind: MediaTag) -> bool {
    if busy(c.status, cx.live) {
        return true;
    }
    let meta = wire::media_meta(kind, c.payload);
    if live_job(s, &meta).is_some() {
        return true;
    }
    if *c.status != ToolStatus::Completed {
        return false;
    }
    has_filtered_paths(s, &cx, c, &meta)
}

struct Render<'a> {
    progress: Option<f32>,
    message: Option<&'a str>,
    message_value: Option<f64>,
    window: Option<u64>,
    total_windows: Option<u64>,
    rendered_s: Option<f64>,
    duration_s: Option<f64>,
    eta_s: Option<f64>,
    phase: Option<&'a str>,
    refine_step: Option<u64>,
    refine_total: Option<u64>,
    last_preview: Option<&'a str>,
}

fn render_from_job(job: &JobProgress, duration_s: Option<f64>) -> Render<'_> {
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
    let last_preview = job
        .previews
        .iter()
        .rfind(|u| u.starts_with("http://") || u.starts_with("https://"))
        .map(String::as_str);
    Render {
        progress,
        message: job.message.as_deref(),
        message_value: job.progress.filter(|v| v.is_finite()),
        window: None,
        total_windows: None,
        rendered_s: None,
        duration_s,
        eta_s: job.eta_seconds.filter(|v| v.is_finite() && *v >= 0.0),
        phase: job.phase.as_deref(),
        refine_step: None,
        refine_total: None,
        last_preview,
    }
}

fn render_from_meta(meta: &wire::RenderMeta, input_duration: Option<f64>) -> Render<'_> {
    Render {
        progress: meta.progress,
        message: meta.message.as_deref(),
        message_value: meta.message_value,
        window: meta.window,
        total_windows: meta.total_windows,
        rendered_s: meta.rendered_s,
        duration_s: meta.duration_s.or(input_duration),
        eta_s: meta.eta_s,
        phase: meta.phase.as_deref(),
        refine_step: meta.refine_step,
        refine_total: meta.refine_total,
        last_preview: meta.previews.last().map(|s| &**s),
    }
}

fn whole_s(v: f64) -> u64 {
    v.round().max(0.0) as u64
}

#[inline(never)]
pub(crate) fn call_index(t: &opencode_kit::model::Transcript, call_id: &str) -> Option<usize> {
    // Scan from the newest message first (matching `super::console::with_call`).
    t.messages.iter().rposition(|m| match m {
        Message::Assistant(a) => a
            .parts
            .iter()
            .any(|part| matches!(part, Part::Tool(tp) if &*tp.id == call_id)),
        Message::Note { step, .. } => step
            .parts
            .iter()
            .any(|part| matches!(part, Part::Tool(tp) if &*tp.id == call_id)),
        _ => false,
    })
}

fn turn_prose_media_in(t: &opencode_kit::model::Transcript, call_id: &str) -> Option<Vec<String>> {
    let idx = call_index(t, call_id)?;
    let range = crate::media::turn::turn_range(t, idx);
    Some(crate::media::turn::turn_media(&t.messages[range], "", &[]))
}

/// Media paths already named in assistant prose of the same turn, used to suppress duplicate
/// tool-row media when `Dedupe::Reply` is enabled.
#[inline(never)]
fn turn_prose_media(s: &dyn ops::MediaToolOps, session: &str, call_id: &str) -> Vec<String> {
    let mut out = None;
    s.visit_transcript(session, &mut |t| out = turn_prose_media_in(t, call_id));
    out.unwrap_or_default()
}

fn has_filtered_paths(s: &dyn ops::MediaToolOps, cx: &Ctx, c: &Call, meta: &wire::MediaMeta) -> bool {
    if meta.saved_paths.is_empty() {
        return false;
    }
    let cfg = MediaConfig::read(s.transcript_media(), s.knobs());
    if !cfg.enabled || cfg.dedupe != Dedupe::Reply {
        return true;
    }
    let prose = turn_prose_media(s, cx.session, c.id);
    prose.is_empty()
        || meta.saved_paths.iter().any(|path| !prose.iter().any(|other| same_media_file(other, path)))
}

#[inline(never)]
fn filtered_paths(
    s: &dyn ops::MediaToolOps,
    cx: &Ctx,
    c: &Call,
    meta: &wire::MediaMeta,
) -> Vec<String> {
    if meta.saved_paths.is_empty() {
        return Vec::new();
    }
    let cfg = MediaConfig::read(s.transcript_media(), s.knobs());
    if cfg.enabled && cfg.dedupe == Dedupe::Reply {
        let prose = turn_prose_media(s, cx.session, c.id);
        if !prose.is_empty() {
            return meta
                .saved_paths
                .iter()
                .map(|s| &**s)
                .filter(|&path| !prose.iter().any(|other| same_media_file(other, path)))
                .map(str::to_owned)
                .collect();
        }
    }
    meta.saved_paths.iter().map(|s| (&**s).to_owned()).collect()
}

#[inline(never)]
fn tool_inner(
    s: &dyn ops::MediaToolOps,
    p: &Pal,
    cx: Ctx<'_>,
    c: &Call<'_>,
    kind: MediaTag,
) -> El {
    let meta = wire::media_meta_with_input(kind, c.payload);
    let job = live_job(s, &meta);
    let d = s.display_of(cx, c, false);
    let running = d.busy() || job.is_some();
    let title = match (kind, running) {
        (MediaTag::Image, true) => opencode_i18n::t!("rune.mediaTool.imageRunning"),
        (MediaTag::Image, false) => opencode_i18n::t!("rune.mediaTool.image"),
        (MediaTag::Video, true) => opencode_i18n::t!("rune.mediaTool.videoRunning"),
        (MediaTag::Video, false) => opencode_i18n::t!("rune.mediaTool.video"),
        (MediaTag::Audio, true) => opencode_i18n::t!("rune.mediaTool.speechRunning"),
        (MediaTag::Audio, false) => opencode_i18n::t!("rune.mediaTool.speech"),
    };
    let mut tail = Vec::new();
    if let Some(inp) = &meta.input {
        if let Some(aspect) = inp.aspect.as_deref() {
            tail.push(aspect.to_owned());
        }
        if let Some(dur) = inp.duration {
            tail.push(if dur.fract() == 0.0 { format!("{}s", dur as u64) } else { format!("{dur:.1}s") });
        }
        if let Some(model) = super::generate::model_override_label(inp.model.as_deref(), &|m| s.model_name(m)) {
            tail.push(model);
        }
    }
    let trailing = super::generate::trailing_meta(p, (!tail.is_empty()).then(|| tail.join(" · ")));
    let t = Trigger {
        title: title.into(),
        subtitle: meta.input.as_ref().and_then(|i| i.prompt_preview.as_deref()).map(str::to_owned),
        ..Default::default()
    };
    let card = s.trigger_still(p, cx, c, d, t, trailing);
    if busy(c.status, cx.live) || job.is_some() {
        return card.child(running_body(s, p, c, kind, &meta, job.as_ref().and_then(|j| j.progress.as_ref())));
    }
    match finished_body(s, p, &cx, c, &meta) {
        Some(done) => card.child(done),
        None => card,
    }
}

/// Renders a media tool row: its trigger plus either the live monochrome progress card while
/// running or the unified gallery handoff once completed.
#[inline]
pub fn tool<S: TimelineHost>(s: &S, p: &Pal, cx: Ctx, c: &Call) -> El {
    let Some(kind) = media_tool(c.name) else {
        return super::lists::generic(s, p, cx, c);
    };
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { tool_inner(s, p, cx, c, kind) }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        crate::diagram::DetailsSplitBridge::media_tool_view(s, p, cx, c, kind)
            .unwrap_or_else(|| super::lists::generic(s, p, cx, c))
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) fn tool_impl<S: TimelineHost>(
    s: &S,
    p: &Pal,
    cx: Ctx<'_>,
    c: &Call<'_>,
    kind: MediaTag,
) -> El {
    tool_inner(s, p, cx, c, kind)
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
        .label_static(label)
        .help(url)
        .child(text_static(label).font(UI_SMALL).color(p.text))
}

#[inline(never)]
fn running_body_frame(
    p: &Pal,
    call_id: &str,
    kind: MediaTag,
    r: &Render<'_>,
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

    if let Some(msg) = r.message {
        has_left = true;
        let child = match r.message_value {
            Some(val) => odometer(
                ["media-msg-", call_id].concat(),
                msg,
                val,
                UI_SMALL,
                p.muted,
            ),
            None => text(msg).font(UI_SMALL).color(p.muted),
        };
        meta_left = meta_left.child(child);
    } else {
        let refining = r
            .phase
            .is_some_and(|ph| ph.eq_ignore_ascii_case("refining"));
        if refining && let (Some(step), Some(total)) = (r.refine_step, r.refine_total) {
            has_left = true;
            let label = opencode_i18n::t!(
                "rune.mediaTool.render.refiningStep",
                step = step,
                total = total
            );
            meta_left = meta_left.child(odometer(
                ["media-refine-", call_id].concat(),
                label,
                step as f64,
                UI_SMALL,
                p.muted,
            ));
        } else if refining {
            has_left = true;
            meta_left = meta_left.child(
                text_static(opencode_i18n::t!("rune.mediaTool.render.refining"))
                    .font(UI_SMALL)
                    .color(p.muted),
            );
        } else if let (Some(w), Some(total)) = (r.window, r.total_windows) {
            has_left = true;
            let label = opencode_i18n::t!("rune.mediaTool.render.window", window = w, total = total);
            meta_left = meta_left.child(odometer(
                ["media-win-", call_id].concat(),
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
                ["media-rendered-", call_id].concat(),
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
                    ["media-pct-", call_id].concat(),
                    format!("{pct}%"),
                    pct as f64,
                    UI_SMALL,
                    p.muted,
                )
            }
            None => text_static(opencode_i18n::t!("rune.mediaTool.render.rendering"))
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
        let eta_label = opencode_i18n::t!("rune.mediaTool.render.eta", seconds = secs);
        meta_bar = meta_bar.child(odometer_end(
            ["media-eta-", call_id].concat(),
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
                ["media-stage-pct-", call_id].concat(),
                format!("{pct}%"),
                pct as f64,
                UI,
                p.muted,
            )
        }
        _ => text_static(opencode_i18n::t!("rune.mediaTool.render.rendering"))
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
#[inline(never)]
fn running_body(
    s: &dyn ops::MediaToolOps,
    p: &Pal,
    c: &Call,
    kind: MediaTag,
    meta: &wire::MediaMeta,
    job_progress: Option<&JobProgress>,
) -> El {
    let input_duration = meta.input.as_ref().and_then(|i| i.duration);
    let r = match job_progress {
        Some(jp) => render_from_job(jp, input_duration),
        None => render_from_meta(&meta.render, input_duration),
    };
    let preview_btn = r.last_preview.map(|url| s.wire_open_link(preview_button_face(p, url), url.to_owned()));
    running_body_frame(p, c.id, kind, &r, s.genui_width(), preview_btn)
}

/// Hands completed image/video/audio files directly to the unified [`crate::media::gallery`]
/// renderer after deduplicating against prose mentions in the same turn.
#[inline(never)]
fn finished_body(
    s: &dyn ops::MediaToolOps,
    p: &Pal,
    cx: &Ctx,
    c: &Call,
    meta: &wire::MediaMeta,
) -> Option<El> {
    if *c.status != ToolStatus::Completed {
        return None;
    }
    let paths = filtered_paths(s, cx, c, meta);
    if paths.is_empty() {
        return None;
    }
    let cfg = MediaConfig::read(true, s.knobs());
    let width = s.genui_width().max(320.0);
    let folders = HashMap::new();
    let content = with_prefixed_key("tool-media-", c.id, |gallery_key| {
        s.render_gallery(
            p,
            ToolGalleryArgs { session: cx.session, gallery_key, paths: &paths, folders: &folders, cfg: &cfg, width, call_id: c.id },
        )
    })
        .unwrap_or_else(|| {
            let names: Vec<_> = paths.iter().map(|path| (opencode_kit::path::basename(path), false)).collect();
            s.loaded_item(p, opencode_i18n::t!("rune.mediaTool.saved"), &names).w_full()
        });
    Some(body(content, true, 8.0))
}
