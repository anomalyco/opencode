//! Zero-DOM streaming parsers and bounded byte-LRU cache for media tool metadata and output paths.

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use opencode_kit::json::lenient::{
    KeyStr, StrictIgnored, StrictLenientF64, StrictLenientStr, StrictLenientU64, lenient_arms,
    strict_drain_map, strict_drain_seq,
};
use opencode_kit::model::{ToolPayload, ToolStatus};
use serde::de::{self, Deserialize, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};

use crate::media::parse::{MediaTag, inline_media_tag};
use crate::tools::{byte_lru_cache, byte_lru_cache_bytes, byte_lru_rest_trim};

#[derive(Clone, Default)]
pub(super) struct RenderMeta {
    pub(super) progress: Option<f32>,
    pub(super) message: Option<Box<str>>,
    pub(super) message_value: Option<f64>,
    pub(super) window: Option<u64>,
    pub(super) total_windows: Option<u64>,
    pub(super) rendered_s: Option<f64>,
    pub(super) duration_s: Option<f64>,
    pub(super) eta_s: Option<f64>,
    pub(super) phase: Option<Box<str>>,
    pub(super) refine_step: Option<u64>,
    pub(super) refine_total: Option<u64>,
    pub(super) previews: Box<[Box<str>]>,
}

#[derive(Clone, Default)]
pub(super) struct ParsedInput {
    pub(super) prompt_preview: Option<Box<str>>,
    pub(super) duration: Option<f64>,
    pub(super) aspect: Option<Box<str>>,
    pub(super) model: Option<Box<str>>,
}

#[derive(Clone, Default)]
pub(super) struct MediaMeta {
    pub(super) job_id: Option<Box<str>>,
    pub(super) saved_paths: Box<[Box<str>]>,
    pub(super) render: RenderMeta,
    pub(super) input: Option<ParsedInput>,
}

impl MediaMeta {
    fn retained_bytes(&self) -> usize {
        let mut bytes = std::mem::size_of::<Self>();
        bytes = bytes.saturating_add(self.job_id.as_ref().map_or(0, |s| s.len()));
        if let Some(i) = &self.input {
            bytes = bytes
                .saturating_add(i.prompt_preview.as_deref().map_or(0, str::len))
                .saturating_add(i.aspect.as_deref().map_or(0, str::len))
                .saturating_add(i.model.as_deref().map_or(0, str::len));
        }
        bytes = bytes.saturating_add(
            self.saved_paths
                .len()
                .saturating_mul(std::mem::size_of::<Box<str>>()),
        );
        for p in &self.saved_paths {
            bytes = bytes.saturating_add(p.len());
        }
        bytes = bytes.saturating_add(self.render.message.as_ref().map_or(0, |s| s.len()));
        bytes = bytes.saturating_add(self.render.phase.as_ref().map_or(0, |s| s.len()));
        bytes = bytes.saturating_add(
            self.render
                .previews
                .len()
                .saturating_mul(std::mem::size_of::<Box<str>>()),
        );
        for u in &self.render.previews {
            bytes = bytes.saturating_add(u.len());
        }
        bytes
    }
}

const MEDIA_META_CAP: usize = 16;
const MEDIA_META_MAX_BYTES: usize = 256 << 10;
const MEDIA_META_MAINT_CAP: usize = 4;
const MEDIA_META_MAINT_BYTES: usize = 64 << 10;

#[derive(Clone, Copy, PartialEq, Eq)]
struct MediaMetaKey {
    metadata_hash: u64,
    input_hash: u64,
    ran: Option<i64>,
    completed_out_len: usize,
    running_out_len: usize,
    kind: u8,
}

thread_local! {
    static MEDIA_META_CACHE: RefCell<Vec<(MediaMetaKey, usize, Rc<MediaMeta>)>> =
        const { RefCell::new(Vec::new()) };
    static MEDIA_META_REST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn rest_media_meta_cache() {
    rest_trim(true);
}

pub(in crate::tools) fn rest_trim(full_rest: bool) {
    byte_lru_rest_trim(
        &MEDIA_META_CACHE,
        full_rest,
        MEDIA_META_MAINT_CAP,
        MEDIA_META_MAINT_BYTES,
    );
}

pub(in crate::tools) fn cache_bytes() -> usize {
    byte_lru_cache_bytes(&MEDIA_META_CACHE)
}

fn kind_tag(kind: MediaTag) -> u8 {
    match kind {
        MediaTag::Image => 0,
        MediaTag::Video => 1,
        MediaTag::Audio => 2,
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

#[inline(never)]
fn local_media_boxed(val: StrictLenientStr<'_>) -> Option<Box<str>> {
    val.0
        .filter(|p| is_local_media(p))
        .map(|p| p.into_owned().into_boxed_str())
}

fn mime_kind(mime: &str) -> Option<MediaTag> {
    match mime.split(';').next().unwrap_or("") {
        m if m.starts_with("image/") => Some(MediaTag::Image),
        m if m.starts_with("video/") => Some(MediaTag::Video),
        m if m.starts_with("audio/") => Some(MediaTag::Audio),
        _ => None,
    }
}

fn trim_non_empty(s: &str) -> Option<Box<str>> {
    let t = s.trim();
    (!t.is_empty()).then(|| Box::from(t))
}

fn non_neg_f64(pair: [Option<f64>; 2]) -> Option<f64> {
    pair[0].or(pair[1]).filter(|v| v.is_finite() && *v >= 0.0)
}

struct WireLocalMediaField(Vec<String>);

impl<'de> Deserialize<'de> for WireLocalMediaField {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = WireLocalMediaField;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("string or array of strings")
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(WireLocalMediaField(Vec::new()))
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(WireLocalMediaField(Vec::new()))
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(WireLocalMediaField(Vec::new()))
            }

            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(WireLocalMediaField(Vec::new()))
            }

            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(WireLocalMediaField(Vec::new()))
            }

            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(WireLocalMediaField(Vec::new()))
            }

            fn visit_str<E: de::Error>(self, s: &str) -> Result<Self::Value, E> {
                Ok(WireLocalMediaField(if is_local_media(s) {
                    vec![s.to_owned()]
                } else {
                    Vec::new()
                }))
            }

            fn visit_string<E: de::Error>(self, s: String) -> Result<Self::Value, E> {
                Ok(WireLocalMediaField(if is_local_media(&s) {
                    vec![s]
                } else {
                    Vec::new()
                }))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(StrictLenientStr(opt)) = seq.next_element()? {
                    if let Some(s) = opt
                        && is_local_media(&s)
                    {
                        out.push(s.into_owned());
                    }
                }
                Ok(WireLocalMediaField(out))
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                strict_drain_map(map)?;
                Ok(WireLocalMediaField(Vec::new()))
            }
        }
        d.deserialize_any(V)
    }
}

#[inline(never)]
fn output_path_slot(key: &str) -> Option<usize> {
    match key {
        "path" => Some(0),
        "file" => Some(1),
        "output" => Some(2),
        "url" => Some(3),
        "paths" => Some(4),
        "files" => Some(5),
        "outputs" => Some(6),
        "urls" => Some(7),
        _ => None,
    }
}

#[inline(never)]
fn finish_output_paths(slots: [Vec<String>; 8]) -> WireOutputPaths {
    WireOutputPaths(Some(slots.into_iter().flatten().collect()))
}

struct WireOutputPaths(Option<Vec<String>>);

impl<'de> Deserialize<'de> for WireOutputPaths {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireOutputPaths, WireOutputPaths(None));

            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                strict_drain_seq(seq)?;
                Ok(WireOutputPaths(None))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut slots: [Vec<String>; 8] = Default::default();
                while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                    if let Some(i) = output_path_slot(&key) {
                        let vals = map.next_value::<WireLocalMediaField>()?.0;
                        if let Some(slot) = slots.get_mut(i) {
                            *slot = vals;
                        }
                    } else {
                        map.next_value::<StrictIgnored>()?;
                    }
                }
                Ok(finish_output_paths(slots))
            }
        }
        d.deserialize_any(V)
    }
}

fn output_paths(text: &str) -> Vec<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.starts_with('{')
        && let Ok(WireOutputPaths(Some(paths))) = serde_json::from_str::<WireOutputPaths>(trimmed)
    {
        return paths;
    }
    trimmed
        .split(|c: char| c.is_whitespace() || "`'\"<>[](),".contains(c))
        .map(|t| t.trim_end_matches('.'))
        .filter(|t| is_local_media(t))
        .map(str::to_owned)
        .collect()
}

struct AttachmentItemSeed(MediaTag);

impl<'de> DeserializeSeed<'de> for AttachmentItemSeed {
    type Value = Option<Box<str>>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        struct V(MediaTag);
        impl<'de> Visitor<'de> for V {
            lenient_arms!(Option<Box<str>>, None);

            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                strict_drain_seq(seq)?;
                Ok(None)
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut type_match = false;
                let mut path: Option<Box<str>> = None;
                while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                    match &*key {
                        "type" => {
                            type_match = map.next_value::<StrictLenientStr<'de>>()?.0.as_deref()
                                == Some(attachment_type(self.0));
                        }
                        "path" => path = local_media_boxed(map.next_value::<StrictLenientStr<'de>>()?),
                        _ => {
                            map.next_value::<StrictIgnored>()?;
                        }
                    }
                }
                Ok(if type_match { path } else { None })
            }
        }
        d.deserialize_any(V(self.0))
    }
}

struct WireAttachmentsSeed(MediaTag);

impl<'de> DeserializeSeed<'de> for WireAttachmentsSeed {
    type Value = Vec<Box<str>>;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        struct V(MediaTag);
        impl<'de> Visitor<'de> for V {
            lenient_arms!(Vec<Box<str>>, Vec::new());

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                strict_drain_map(map)?;
                Ok(Vec::new())
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(item) = seq.next_element_seed(AttachmentItemSeed(self.0))? {
                    if let Some(path) = item {
                        out.push(path);
                    }
                }
                Ok(out)
            }
        }
        d.deserialize_any(V(self.0))
    }
}

struct WireStrSeq(Vec<Box<str>>);

impl<'de> Deserialize<'de> for WireStrSeq {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireStrSeq, WireStrSeq(Vec::new()));

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                strict_drain_map(map)?;
                Ok(WireStrSeq(Vec::new()))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(StrictLenientStr(opt)) = seq.next_element()? {
                    if let Some(s) = opt {
                        out.push(s.into_owned().into_boxed_str());
                    }
                }
                Ok(WireStrSeq(out))
            }
        }
        d.deserialize_any(V)
    }
}

struct WireMimeSeq(Vec<Option<MediaTag>>);

impl<'de> Deserialize<'de> for WireMimeSeq {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireMimeSeq, WireMimeSeq(Vec::new()));

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                strict_drain_map(map)?;
                Ok(WireMimeSeq(Vec::new()))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(StrictLenientStr(opt)) = seq.next_element()? {
                    out.push(opt.as_deref().and_then(mime_kind));
                }
                Ok(WireMimeSeq(out))
            }
        }
        d.deserialize_any(V)
    }
}

struct WireHttpUrls(Option<Box<[Box<str>]>>);

impl<'de> Deserialize<'de> for WireHttpUrls {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireHttpUrls, WireHttpUrls(None));

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                strict_drain_map(map)?;
                Ok(WireHttpUrls(None))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(StrictLenientStr(opt)) = seq.next_element()? {
                    if let Some(s) = opt
                        && (s.starts_with("http://") || s.starts_with("https://"))
                    {
                        out.push(s.into_owned().into_boxed_str());
                    }
                }
                Ok(WireHttpUrls(Some(out.into_boxed_slice())))
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Clone, Copy)]
enum MediaValueKind {
    Str,
    F64,
    U64,
    Preview(usize),
}

#[derive(Default)]
struct WireMediaFields {
    attachments: Vec<Box<str>>,
    paths: Vec<Box<str>>,
    mimes: Vec<Option<MediaTag>>,
    single_path: Option<Box<str>>,
    job_id_camel: Option<Box<str>>,
    job_id_snake: Option<Box<str>>,
    raw_progress: Option<f64>,
    total: Option<f64>,
    message: Option<Box<str>>,
    phase: Option<Box<str>>,
    window: Option<u64>,
    total_windows: [Option<u64>; 2],
    rendered_s: [Option<f64>; 2],
    duration_s: [Option<f64>; 2],
    eta_s: [Option<f64>; 2],
    refine_step: [Option<u64>; 2],
    refine_total: [Option<u64>; 2],
    previews: [Option<Box<[Box<str>]>>; 3],
}

#[inline(never)]
fn media_value_kind(key: &str) -> Option<MediaValueKind> {
    match key {
        "path" | "jobID" | "job_id" | "message" | "phase" => Some(MediaValueKind::Str),
        "progress" | "total" | "renderedSeconds" | "rendered_s" | "durationSeconds"
        | "duration_s" | "etaSeconds" | "eta_s" => Some(MediaValueKind::F64),
        "window" | "totalWindows" | "total_windows" | "refineStep" | "refine_step"
        | "refineTotal" | "refine_total" => Some(MediaValueKind::U64),
        "previews" => Some(MediaValueKind::Preview(0)),
        "previewUrls" => Some(MediaValueKind::Preview(1)),
        "preview_urls" => Some(MediaValueKind::Preview(2)),
        _ => None,
    }
}

#[inline(never)]
fn apply_media_str(f: &mut WireMediaFields, key: &str, val: StrictLenientStr<'_>) {
    match key {
        "path" => f.single_path = local_media_boxed(val),
        "jobID" => f.job_id_camel = val.0.map(|s| s.into_owned().into_boxed_str()),
        "job_id" => f.job_id_snake = val.0.map(|s| s.into_owned().into_boxed_str()),
        "message" => f.message = val.0.as_deref().and_then(trim_non_empty),
        "phase" => f.phase = val.0.as_deref().and_then(trim_non_empty),
        _ => {}
    }
}

#[inline(never)]
fn apply_media_f64(f: &mut WireMediaFields, key: &str, val: Option<f64>) {
    match key {
        "progress" => f.raw_progress = val,
        "total" => f.total = val,
        "renderedSeconds" => f.rendered_s[0] = val,
        "rendered_s" => f.rendered_s[1] = val,
        "durationSeconds" => f.duration_s[0] = val,
        "duration_s" => f.duration_s[1] = val,
        "etaSeconds" => f.eta_s[0] = val,
        "eta_s" => f.eta_s[1] = val,
        _ => {}
    }
}

#[inline(never)]
fn apply_media_u64(f: &mut WireMediaFields, key: &str, val: Option<u64>) {
    match key {
        "window" => f.window = val,
        "totalWindows" => f.total_windows[0] = val,
        "total_windows" => f.total_windows[1] = val,
        "refineStep" => f.refine_step[0] = val,
        "refine_step" => f.refine_step[1] = val,
        "refineTotal" => f.refine_total[0] = val,
        "refine_total" => f.refine_total[1] = val,
        _ => {}
    }
}

#[inline(never)]
fn finish_media_meta(kind: MediaTag, f: WireMediaFields) -> MediaMeta {
    let mut saved_paths = f.attachments;
    if saved_paths.is_empty() && !f.paths.is_empty() {
        saved_paths = f
            .paths
            .into_iter()
            .enumerate()
            .filter(|(i, p)| {
                !p.contains("://")
                    && (inline_media_tag(p) == Some(kind)
                        || f.mimes.get(*i).copied().flatten() == Some(kind))
            })
            .map(|(_, p)| p)
            .collect();
    }
    if saved_paths.is_empty()
        && let Some(p) = f.single_path
    {
        saved_paths.push(p);
    }

    let job_id = f.job_id_camel.or(f.job_id_snake).as_deref().and_then(trim_non_empty);
    let raw_progress = f.raw_progress.filter(|v| v.is_finite() && *v >= 0.0);
    let total = f.total.filter(|v| v.is_finite() && *v >= 0.0);
    let progress = match (raw_progress, total) {
        (Some(p), Some(t)) if t > 0.0 => Some((p / t).clamp(0.0, 1.0) as f32),
        (Some(v), _) => Some((if v > 1.0 { v / 100.0 } else { v }).clamp(0.0, 1.0) as f32),
        _ => None,
    };

    let render = RenderMeta {
        progress,
        message: f.message,
        message_value: raw_progress,
        window: f.window,
        total_windows: f.total_windows[0].or(f.total_windows[1]),
        rendered_s: non_neg_f64(f.rendered_s),
        duration_s: non_neg_f64(f.duration_s),
        eta_s: non_neg_f64(f.eta_s),
        phase: f.phase,
        refine_step: f.refine_step[0].or(f.refine_step[1]),
        refine_total: f.refine_total[0].or(f.refine_total[1]),
        previews: f.previews.into_iter().flatten().next().unwrap_or_default(),
    };

    MediaMeta { job_id, saved_paths: saved_paths.into_boxed_slice(), render, input: None }
}

struct WireMediaMetaSeed(MediaTag);

impl<'de> DeserializeSeed<'de> for WireMediaMetaSeed {
    type Value = MediaMeta;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        struct V(MediaTag);
        impl<'de> Visitor<'de> for V {
            lenient_arms!(MediaMeta, MediaMeta::default());

            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                strict_drain_seq(seq)?;
                Ok(MediaMeta::default())
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let kind = self.0;
                let mut f = WireMediaFields::default();
                while let Some(KeyStr(key)) = map.next_key::<KeyStr<'de>>()? {
                    match &*key {
                        "attachments" => f.attachments = map.next_value_seed(WireAttachmentsSeed(kind))?,
                        "paths" => f.paths = map.next_value::<WireStrSeq>()?.0,
                        "mimeTypes" => f.mimes = map.next_value::<WireMimeSeq>()?.0,
                        k => match media_value_kind(k) {
                            Some(MediaValueKind::Str) => apply_media_str(&mut f, k, map.next_value::<StrictLenientStr<'de>>()?),
                            Some(MediaValueKind::F64) => apply_media_f64(&mut f, k, map.next_value::<StrictLenientF64>()?.0),
                            Some(MediaValueKind::U64) => apply_media_u64(&mut f, k, map.next_value::<StrictLenientU64>()?.0),
                            Some(MediaValueKind::Preview(i)) => {
                                let urls = map.next_value::<WireHttpUrls>()?.0;
                                if let Some(slot) = f.previews.get_mut(i) {
                                    *slot = urls;
                                }
                            }
                            None => { map.next_value::<StrictIgnored>()?; }
                        },
                    }
                }
                Ok(finish_media_meta(kind, f))
            }
        }
        d.deserialize_any(V(self.0))
    }
}

fn parse_metadata(kind: MediaTag, metadata_raw: &str) -> MediaMeta {
    let mut de = serde_json::Deserializer::from_str(metadata_raw);
    match WireMediaMetaSeed(kind).deserialize(&mut de) {
        Ok(meta) if de.end().is_ok() => meta,
        _ => MediaMeta::default(),
    }
}

/// Parses completed local media paths directly from raw metadata/output text without building a
/// `serde_json::Value` DOM.
pub(super) fn parse_saved_paths(
    kind: MediaTag,
    metadata_raw: &str,
    output_text: &str,
) -> Vec<String> {
    let meta = parse_metadata(kind, metadata_raw);
    if !meta.saved_paths.is_empty() {
        return meta.saved_paths.iter().map(|s| (&**s).to_owned()).collect();
    }
    output_paths(output_text)
}

fn parse_prompt_preview(input: &serde_json::Value) -> Option<Box<str>> {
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
        if cut.len() < line.len() {
            format!("{cut}\u{2026}").into_boxed_str()
        } else {
            Box::from(cut)
        }
    })
}

fn parse_input(payload: &ToolPayload) -> ParsedInput {
    // `ToolPayload` exposes only `input(&self) -> Value` (no `raw_input(&self)`), delegating to
    // `opencode_kit::json::from_str` already compiled in `opencode-kit` (preserving lone-surrogate
    // sanitization, duplicate-key last-wins, and invalid-JSON semantics without adding a
    // `serde_json::Value` `Deserialize` monomorphization in `session-view`).
    let input = payload.input();
    ParsedInput {
        prompt_preview: parse_prompt_preview(&input),
        duration: input["duration"]
            .as_f64()
            .filter(|v| v.is_finite() && *v > 0.0),
        aspect: input["aspect"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(Box::from),
        model: input["model"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(Box::from),
    }
}

/// Returns cached parsed media metadata, job ID, progress fields, and completed saved paths for
/// `(kind, payload)` without touching `payload.input()` (used by `job_stamp`, `shows_body`,
/// `own_media`, and `saved_tool_paths`). Preserves `input` if an entry was already upgraded via
/// [`media_meta_with_input`].
pub(super) fn media_meta(kind: MediaTag, payload: &ToolPayload) -> Rc<MediaMeta> {
    media_meta_inner(kind, payload, false)
}

/// Like [`media_meta`], also ensuring `MediaMeta::input` (`prompt_preview` and `duration`) is
/// populated for `tool` row rendering. Reuses any resident `Some(ParsedInput)` sharing the same
/// `input_hash` across metadata-only updates, and re-inserts upgraded entries through
/// `byte_lru_cache` so byte accounting and eviction stay exact.
pub(super) fn media_meta_with_input(kind: MediaTag, payload: &ToolPayload) -> Rc<MediaMeta> {
    media_meta_inner(kind, payload, true)
}

fn media_meta_inner(kind: MediaTag, payload: &ToolPayload, need_input: bool) -> Rc<MediaMeta> {
    let summary = payload.summary();
    let completed_out_len = payload.output_len(&ToolStatus::Completed);
    let key = MediaMetaKey {
        metadata_hash: summary.metadata_hash,
        input_hash: summary.input.input_hash,
        ran: summary.ran(),
        completed_out_len,
        running_out_len: payload.output_len(&ToolStatus::Running),
        kind: kind_tag(kind),
    };
    let mut upgrade_meta: Option<Rc<MediaMeta>> = None;
    let mut cached_input: Option<ParsedInput> = None;
    if let Some(hit) = MEDIA_META_CACHE.with_borrow_mut(|cache| {
        if let Some(pos) = cache.iter().rposition(|(k, _, _)| *k == key) {
            let entry = cache.remove(pos);
            if !need_input || entry.2.input.is_some() {
                let out = Rc::clone(&entry.2);
                cache.push(entry);
                return Some(out);
            }
            upgrade_meta = Some(entry.2);
        }
        if need_input {
            cached_input = cache.iter().rev().find_map(|(k, _, v)| {
                if k.input_hash == key.input_hash {
                    v.input.clone()
                } else {
                    None
                }
            });
        }
        None
    }) {
        return hit;
    }
    byte_lru_cache(
        &MEDIA_META_CACHE,
        &MEDIA_META_REST,
        rest_media_meta_cache,
        MEDIA_META_CAP,
        MEDIA_META_MAX_BYTES,
        |k| *k == key,
        || {
            let mut meta_rc = upgrade_meta.unwrap_or_else(|| {
                let raw_meta = payload.raw_metadata();
                let mut meta = parse_metadata(kind, &raw_meta);
                if meta.saved_paths.is_empty() && completed_out_len > 0 {
                    let out = payload.output(&ToolStatus::Completed);
                    let paths = output_paths(out.as_deref().unwrap_or(""));
                    if !paths.is_empty() {
                        meta.saved_paths = paths.into_iter().map(String::into_boxed_str).collect();
                    }
                }
                Rc::new(meta)
            });
            if need_input {
                let parsed = cached_input.unwrap_or_else(|| parse_input(payload));
                Rc::make_mut(&mut meta_rc).input = Some(parsed);
            }
            let bytes = meta_rc.retained_bytes();
            (key, bytes, meta_rc)
        },
    )
}
