//! Provider model catalog metadata and native attachment capabilities.

use std::fmt;
use std::num::NonZeroU16;
use std::ops::Deref;
use std::sync::Arc;

const INPUT_NAMES: [&str; 5] = ["text", "image", "pdf", "audio", "video"];

const FLAG_HIDDEN: u8 = 1 << 0;
const FLAG_FREE: u8 = 1 << 1;
const FLAG_LATEST: u8 = 1 << 2;
const FLAG_PAID: u8 = 1 << 3;
const FLAG_TOOLS: u8 = 1 << 4;
const FLAG_IS_SPEED: u8 = 1 << 5;

/// Which server protocol transports audio (`packages/core/src/session/model-request.ts`
/// `AUDIO_APIS`). Chat Completions rejects it even on models that advertise audio.
#[derive(Clone, Copy, Debug, Default)]
enum AudioRoute {
    #[default]
    Unsupported,
    Gemini,
    Responses,
}

impl AudioRoute {
    /// `packages/core/src/provider-packages.generated.ts` and the aliases in
    /// `provider-packages.ts` / `aisdk-native.ts`. Unknown providers fall back to a file.
    fn from_package(package: &str) -> Self {
        let provider = package.strip_prefix("@opencode/ai/providers/")
            .or_else(|| package.strip_prefix("@opencode-ai/ai/providers/"));
        match provider {
            Some("google" | "google/interactions" | "google-vertex" | "google-vertex/gemini"
                | "google-vertex/interactions" | "google-vertex-interactions") => Self::Gemini,
            Some("openai" | "openai/responses" | "openai-compatible/responses" | "openai-compatible-responses"
                | "azure" | "azure/responses" | "google-vertex/responses" | "google-vertex-responses"
                | "alibaba/responses" | "amazon-bedrock/mantle" | "amazon-bedrock/mantle/responses"
                | "digitalocean/responses" | "meta" | "meta/responses" | "minimax/responses"
                | "moonshot/responses" | "openrouter/responses" | "venice/responses"
                | "vercel-ai-gateway/responses" | "xai" | "zai-coding-plan/responses") => Self::Responses,
            _ => Self::Unsupported,
        }
    }

    /// Same minimums as mobile: Gemini shipped first, then Responses (opencode#70188).
    fn supported_by(self, version: &str) -> bool {
        let patch = match self {
            Self::Unsupported => return false,
            Self::Gemini => 1,
            Self::Responses => 2,
        };
        if let Some(build) = version.strip_prefix("0.0.0-dev-") {
            return build.parse::<u32>().is_ok_and(|n| n >= 1437);
        }
        let mut parts = version.split('.').map(str::parse::<u32>);
        matches!((parts.next(), parts.next(), parts.next(), parts.next()),
            (Some(Ok(a)), Some(Ok(b)), Some(Ok(c)), None) if (a, b, c) >= (2, 5, patch))
    }
}

/// Compact `u8` bitmask of a model's native input modalities in Desktop's order
/// (`text`, `image`, `pdf`, `audio`, `video`; `details.tsx:13`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ModelInputs(u8);

impl ModelInputs {
    pub const EMPTY: Self = Self(0);
    pub const TEXT: u8 = 1 << 0;
    pub const IMAGE: u8 = 1 << 1;
    pub const PDF: u8 = 1 << 2;
    pub const AUDIO: u8 = 1 << 3;
    pub const VIDEO: u8 = 1 << 4;

    /// Builds a bitmask from explicit modality flags.
    #[inline]
    pub const fn from_flags(text: bool, image: bool, pdf: bool, audio: bool, video: bool) -> Self {
        let mut bits = 0u8;
        if text { bits |= Self::TEXT; }
        if image { bits |= Self::IMAGE; }
        if pdf { bits |= Self::PDF; }
        if audio { bits |= Self::AUDIO; }
        if video { bits |= Self::VIDEO; }
        Self(bits)
    }

    #[inline]
    fn bit(kind: &str) -> u8 {
        match kind {
            "text" => Self::TEXT,
            "image" => Self::IMAGE,
            "pdf" => Self::PDF,
            "audio" => Self::AUDIO,
            "video" => Self::VIDEO,
            s if s.starts_with("audio/") => Self::AUDIO,
            _ => 0,
        }
    }

    /// Both live catalogs and fixtures carry an array of names or a map of input flags.
    pub fn from_input(input: &serde_json::Value) -> Self {
        let mut inputs = Self::EMPTY;
        if let Some(list) = input.as_array() {
            for kind in list.iter().filter_map(serde_json::Value::as_str) {
                inputs.insert(kind);
            }
        } else if let Some(map) = input.as_object() {
            for (kind, enabled) in map {
                inputs.set(kind, enabled.as_bool().unwrap_or(false));
            }
        }
        inputs
    }

    pub fn set(&mut self, kind: &str, enabled: bool) {
        self.0 = set_bit(self.0, Self::bit(kind), enabled);
    }

    /// Sets the bit for `kind` when it names one of the five supported modalities.
    #[inline]
    pub fn insert(&mut self, kind: &str) {
        self.0 |= Self::bit(kind);
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub const fn supports_image(self) -> bool {
        self.0 & Self::IMAGE != 0
    }

    #[inline]
    pub const fn supports_pdf(self) -> bool {
        self.0 & Self::PDF != 0
    }

    #[inline]
    pub const fn supports_audio(self) -> bool {
        self.0 & Self::AUDIO != 0
    }

    /// Returns whether `kind` is enabled in this bitmask.
    #[inline]
    pub fn contains(self, kind: &str) -> bool {
        let b = Self::bit(kind);
        b != 0 && (self.0 & b) != 0
    }

    /// Yields enabled modality names in Desktop's canonical order (`details.tsx:13`).
    #[inline]
    pub fn iter(self) -> impl Iterator<Item = &'static str> {
        let bits = self.0;
        INPUT_NAMES.into_iter().enumerate().filter_map(move |(i, name)| (bits & (1u8 << i) != 0).then_some(name))
    }
}

/// Thin (`8 B`), shareable provider display name for [`Model::group`]. Empty names occupy zero
/// heap bytes; models under the same provider share one `Arc<Box<str>>`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ModelGroupName(Option<Arc<Box<str>>>);

impl ModelGroupName {
    pub const EMPTY: Self = Self(None);

    #[inline]
    pub fn new(s: &str) -> Self {
        if s.is_empty() {
            Self::EMPTY
        } else {
            Self(Some(Arc::new(Box::from(s))))
        }
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        self.0.as_deref().map_or("", Box::as_ref)
    }

    /// Allocation identity of the shared `Arc`, for deduplicated memory accounting.
    #[inline]
    pub fn arc_ptr(&self) -> Option<usize> {
        self.0.as_ref().map(|a| Arc::as_ptr(a).addr())
    }

    /// Heap bytes owned by this shared group name (excluding inline `size_of`).
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        let Some(arc) = self.0.as_ref() else { return 0 };
        size_of::<Box<str>>().saturating_add(arc.len())
    }
}

impl Deref for ModelGroupName {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for ModelGroupName {
    #[inline]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for ModelGroupName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<&str> for ModelGroupName {
    #[inline]
    fn from(s: &str) -> Self {
        Self::new(s)
    }
}

impl From<String> for ModelGroupName {
    #[inline]
    fn from(s: String) -> Self {
        if s.is_empty() {
            Self::EMPTY
        } else {
            Self(Some(Arc::new(s.into_boxed_str())))
        }
    }
}

impl From<Arc<str>> for ModelGroupName {
    #[inline]
    fn from(s: Arc<str>) -> Self {
        Self::new(&s)
    }
}

impl PartialEq<str> for ModelGroupName {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for ModelGroupName {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

/// Thin (`8 B`), shareable effort/variant list for [`Model`]. Empty variant lists occupy zero
/// heap bytes; identical non-empty variant lists can share one `Arc` across models in a catalog.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ModelVariants(Option<Arc<Box<[String]>>>);

impl ModelVariants {
    pub const EMPTY: Self = Self(None);

    /// Packs `variants` into an exact-fit shared slice (shrinking each string to fit).
    pub fn from_vec(mut variants: Vec<String>) -> Self {
        if variants.is_empty() {
            return Self::EMPTY;
        }
        for v in &mut variants {
            v.shrink_to_fit();
        }
        Self(Some(Arc::new(variants.into_boxed_slice())))
    }

    #[inline]
    pub fn as_slice(&self) -> &[String] {
        self.0.as_deref().map_or(&[], Box::as_ref)
    }

    /// Allocation identity of the shared `Arc`, for deduplicated memory accounting.
    #[inline]
    pub fn arc_ptr(&self) -> Option<usize> {
        self.0.as_ref().map(|a| Arc::as_ptr(a).addr())
    }

    /// Heap bytes owned by this shared variant slice (excluding inline `size_of`).
    pub fn heap_bytes(&self) -> usize {
        let Some(arc) = self.0.as_ref() else { return 0 };
        let slice: &[String] = arc;
        size_of::<Box<[String]>>()
            .saturating_add(slice.len().saturating_mul(size_of::<String>()))
            .saturating_add(slice.iter().fold(0usize, |a, s| a.saturating_add(s.capacity())))
    }
}

impl Deref for ModelVariants {
    type Target = [String];

    #[inline]
    fn deref(&self) -> &[String] {
        self.as_slice()
    }
}

impl From<Vec<String>> for ModelVariants {
    fn from(variants: Vec<String>) -> Self {
        Self::from_vec(variants)
    }
}

impl<'a> IntoIterator for &'a ModelVariants {
    type Item = &'a String;
    type IntoIter = std::slice::Iter<'a, String>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

/// One selectable model from `/api/provider` (`64 B` on 64-bit targets).
///
/// Stores `"{provider}:{id}"` once in `key` alongside its `colon` split offset (`< u16::MAX` is
/// exact even if `provider` or `id` contains `:`; providers `>= 65_535 B` use `u16::MAX` and
/// fall back safely to `split_once(':')`), shares `group` per provider via thin [`ModelGroupName`],
/// and packs all six boolean flags into a single `u8`.
#[derive(Clone, Debug, Default)]
pub struct Model {
    pub key: Box<str>,
    pub name: Box<str>,
    /// What the model's group header says: its provider's name from `/api/provider`, or the
    /// provider's id when the server names it nothing better. Shared per provider.
    pub group: ModelGroupName,
    pub variants: ModelVariants,
    /// One-based index into the shared list. Models with the same levels can differ here.
    default_variant: Option<NonZeroU16>,
    /// When the server says the model was released (epoch milliseconds, 0 when it gives no
    /// date): the picker lists the newest release first.
    pub released: i64,
    colon: u16,
    /// What it reads, in Desktop's order (text, image, pdf, audio, video), packed into a `u8`
    /// bitmask: the flyout's summary under its efforts (`details.tsx:32-43`).
    pub inputs: ModelInputs,
    audio_route: AudioRoute,
    flags: u8,
}

/// A model that is another model (`base`) served faster or slower (`experimental.speed`, `opencode#69456`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ModelSpeed {
    pub base: String,
    pub id: String,
    pub faster: bool,
}

/// A temporary discount on a model (`experimental.promotion`, `opencode#69456`): `factor` is the
/// share of the regular price (0 is free), valid through `until` (`YYYY-MM-DD`).
#[derive(Clone, Debug, PartialEq)]
pub struct ModelPromotion {
    pub factor: f64,
    pub until: String,
}

impl Model {
    /// Builds a compact `Model` from `(provider, id, group, name)` with default flags/variants.
    pub fn new(
        provider: &str,
        id: &str,
        group: impl Into<ModelGroupName>,
        name: impl Into<Box<str>>,
    ) -> Self {
        let mut key = String::with_capacity(provider.len() + 1 + id.len());
        key.push_str(provider);
        key.push(':');
        key.push_str(id);
        let colon = u16::try_from(provider.len())
            .ok()
            .filter(|&c| c != u16::MAX)
            .unwrap_or(u16::MAX);
        Self {
            key: key.into_boxed_str(),
            name: name.into(),
            group: group.into(),
            variants: ModelVariants::EMPTY,
            default_variant: None,
            released: 0,
            colon,
            inputs: ModelInputs::EMPTY,
            audio_route: AudioRoute::Unsupported,
            flags: 0,
        }
    }

    #[inline]
    pub fn provider(&self) -> &str {
        let c = usize::from(self.colon);
        if self.colon != u16::MAX && self.key.as_bytes().get(c) == Some(&b':') {
            &self.key[..c]
        } else {
            self.key.split_once(':').map_or("", |(p, _)| p)
        }
    }

    #[inline]
    pub fn id(&self) -> &str {
        let c = usize::from(self.colon);
        if self.colon != u16::MAX && self.key.as_bytes().get(c) == Some(&b':') {
            &self.key[c + 1..]
        } else {
            self.key.split_once(':').map_or(self.key.as_ref(), |(_, id)| id)
        }
    }

    /// Left out of the list unless Manage models shows it (Desktop's default `visible`).
    #[inline]
    pub const fn hidden(&self) -> bool { self.flags & FLAG_HIDDEN != 0 }
    #[inline]
    pub fn set_hidden(&mut self, v: bool) { self.set_flag(FLAG_HIDDEN, v); }
    #[inline]
    pub const fn with_hidden(mut self, v: bool) -> Self { self.flags = set_bit(self.flags, FLAG_HIDDEN, v); self }

    /// OpenCode's free models (Desktop's `isFreeModel`).
    #[inline]
    pub const fn free(&self) -> bool { self.flags & FLAG_FREE != 0 }
    #[inline]
    pub fn set_free(&mut self, v: bool) { self.set_flag(FLAG_FREE, v); }
    #[inline]
    pub const fn with_free(mut self, v: bool) -> Self { self.flags = set_bit(self.flags, FLAG_FREE, v); self }

    /// Named "(latest)" by the server: its row says Latest (`models.tsx:110`).
    #[inline]
    pub const fn latest(&self) -> bool { self.flags & FLAG_LATEST != 0 }
    #[inline]
    pub fn set_latest(&mut self, v: bool) { self.set_flag(FLAG_LATEST, v); }
    #[inline]
    pub const fn with_latest(mut self, v: bool) -> Self { self.flags = set_bit(self.flags, FLAG_LATEST, v); self }

    /// Whether any cost tier of this model costs money (> 0).
    #[inline]
    pub const fn paid(&self) -> bool { self.flags & FLAG_PAID != 0 }
    #[inline]
    pub fn set_paid(&mut self, v: bool) { self.set_flag(FLAG_PAID, v); }
    #[inline]
    pub const fn with_paid(mut self, v: bool) -> Self { self.flags = set_bit(self.flags, FLAG_PAID, v); self }

    /// Whether this model supports tool calling (`details.tsx:32-43`).
    #[inline]
    pub const fn tools(&self) -> bool { self.flags & FLAG_TOOLS != 0 }
    #[inline]
    pub fn set_tools(&mut self, v: bool) { self.set_flag(FLAG_TOOLS, v); }
    #[inline]
    pub const fn with_tools(mut self, v: bool) -> Self { self.flags = set_bit(self.flags, FLAG_TOOLS, v); self }

    /// True when this entry is another catalog model served faster or slower (`experimental.speed`),
    /// so model lists and settings show the base model once instead of listing speeds separately.
    #[inline]
    pub const fn is_speed(&self) -> bool { self.flags & FLAG_IS_SPEED != 0 }
    #[inline]
    pub fn set_is_speed(&mut self, v: bool) { self.set_flag(FLAG_IS_SPEED, v); }
    #[inline]
    pub const fn with_is_speed(mut self, v: bool) -> Self { self.flags = set_bit(self.flags, FLAG_IS_SPEED, v); self }

    #[inline]
    pub fn with_variants(mut self, variants: ModelVariants) -> Self {
        self.variants = variants;
        self.default_variant = None;
        self
    }

    pub fn with_default_variant(mut self, id: Option<&str>) -> Self {
        self.default_variant = id
            .filter(|id| !super::is_default_effort(id))
            .and_then(|id| self.variants.iter().position(|v| v == id))
            .and_then(|i| NonZeroU16::new(u16::try_from(i + 1).ok()?));
        self
    }

    pub fn default_variant(&self) -> Option<&str> {
        let index = usize::from(self.default_variant?.get()) - 1;
        self.variants.get(index).map(String::as_str)
    }

    /// The preset picker excludes legacy placeholders without changing the classic catalog.
    pub fn effort_levels(&self) -> impl Iterator<Item = &str> {
        self.variants.iter().map(String::as_str).filter(|v| !super::is_default_effort(v))
    }

    /// Whether `level` is a non-default effort level offered by this model.
    #[inline]
    pub fn supports_effort(&self, level: &str) -> bool {
        !super::is_default_effort(level) && self.effort_levels().any(|v| v == level)
    }

    /// Resolve a candidate effort against the levels the provider offers, falling back to
    /// [`Self::starting_effort`] when the candidate is absent or unsupported.
    pub fn resolve_effort(&self, selected: Option<&str>) -> Option<&str> {
        selected
            .and_then(|id| self.effort_levels().find(|v| *v == id))
            .or_else(|| self.starting_effort())
    }

    /// Resolves an effort when `self` has no saved or configured effort: uses the catalog's
    /// declared `default_variant` when present, otherwise carries `carried` if `self` supports it,
    /// otherwise falls back to [`Self::starting_effort`].
    pub fn fallback_effort(&self, carried: &str) -> Option<&str> {
        self.default_variant()
            .or_else(|| (!super::is_default_effort(carried)).then(|| self.effort_levels().find(|v| *v == carried)).flatten())
            .or_else(|| self.starting_effort())
    }

    /// Clamps `selected` onto an effort level this model actually offers (`""` when it offers none,
    /// or when `allow_default` is true and `selected` is unset, `"default"`, or unsupported).
    pub fn clamp_effort(&self, selected: Option<&str>, allow_default: bool) -> &str {
        if let Some(id) = selected
            && !super::is_default_effort(id)
            && let Some(found) = self.effort_levels().find(|v| *v == id)
        {
            return found;
        }
        if allow_default {
            return "";
        }
        self.starting_effort().unwrap_or("")
    }

    /// The effort level a model starts on when none was chosen: the catalog's declared default
    /// when present, otherwise the lower middle of its offered effort levels (ordered lowest to
    /// highest) so even-length lists never default to the most expensive level.
    pub fn starting_effort(&self) -> Option<&str> {
        if let Some(default) = self.default_variant() {
            return Some(default);
        }
        let mut iter = self.effort_levels();
        let first = iter.next()?;
        let Some(second) = iter.next() else {
            return Some(first);
        };
        let mut levels = Vec::with_capacity(self.variants.len());
        levels.push(first);
        levels.push(second);
        levels.extend(iter);
        levels.sort_unstable_by(|a, b| (effort_rank(a), *a).cmp(&(effort_rank(b), *b)));
        levels.dedup();
        levels.get((levels.len() - 1) / 2).copied()
    }

    #[inline]
    pub const fn with_released(mut self, released: i64) -> Self {
        self.released = released;
        self
    }

    #[inline]
    pub const fn with_inputs(mut self, inputs: ModelInputs) -> Self {
        self.inputs = inputs;
        self
    }

    pub fn with_audio_package(mut self, package: Option<&str>) -> Self {
        self.audio_route = package.map_or(AudioRoute::Unsupported, AudioRoute::from_package);
        self
    }

    /// The catalog advertises the modality separately from the API that actually carries it.
    pub fn supports_audio_on(&self, version: Option<&str>) -> bool {
        self.inputs.supports_audio() && match version {
            Some(version) => self.audio_route.supported_by(version),
            None => !matches!(self.audio_route, AudioRoute::Unsupported),
        }
    }

    #[inline]
    fn set_flag(&mut self, bit: u8, v: bool) {
        self.flags = set_bit(self.flags, bit, v);
    }

    /// Builds a packed [`ModelInputs`] bitmask from modality flags without requiring callers to
    /// import `ModelInputs` directly.
    #[inline]
    pub const fn inputs_from_flags(text: bool, image: bool, pdf: bool, audio: bool, video: bool) -> ModelInputs {
        ModelInputs::from_flags(text, image, pdf, audio, video)
    }

    /// Reuses an existing shared variant slice from `pool` when `variants` matches one already interned.
    pub fn intern_variants(pool: &mut Vec<ModelVariants>, variants: Vec<String>) -> ModelVariants {
        if variants.is_empty() {
            return ModelVariants::EMPTY;
        }
        if let Some(hit) = pool.iter().find(|existing| existing.as_slice() == variants.as_slice()) {
            return hit.clone();
        }
        let packed = ModelVariants::from_vec(variants);
        pool.push(packed.clone());
        packed
    }
}

#[inline]
fn effort_rank(level: &str) -> usize {
    super::EFFORT_ORDER.iter().position(|name| *name == level).unwrap_or(usize::MAX)
}

#[inline]
const fn set_bit(flags: u8, bit: u8, on: bool) -> u8 {
    if on { flags | bit } else { flags & !bit }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<ModelInputs>() == 1);
    assert!(size_of::<ModelVariants>() == 8);
    assert!(size_of::<ModelGroupName>() == 8);
    assert!(size_of::<Model>() == 64);
};

/// What a model reads natively besides text (`AttachmentDestination.input`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AttachmentInput {
    pub image: bool,
    pub pdf: bool,
    pub audio: bool,
}

/// The free models' group key when paid OpenCode models are listed too, so the two keep their own
/// collapsed states (`packages/app/src/providers/models/picker-sections.ts` `FREE_GROUP_KEY`).
pub const FREE_GROUP_KEY: &str = "free:opencode";

/// A provider (or synthetic free) group of models.
pub struct ModelGroup<'a> {
    pub category: String,
    pub items: Vec<&'a Model>,
}

/// Paid/non-free provider groups plus an optional synthetic Free group (`splitFreeModels`,
/// `packages/app/src/providers/models/picker-sections.ts`).
pub struct FreeSplit<'a> {
    pub groups: Vec<ModelGroup<'a>>,
    pub free: Option<ModelGroup<'a>>,
}

/// Takes free models out of their provider into a group of their own, which lists last. When
/// OpenCode has no paid models listed, the free group keeps `"opencode"` as its key so its
/// collapsed state and a Settings › Providers reveal of OpenCode still find it.
pub fn split_free_models<'a>(groups: Vec<(String, Vec<&'a Model>)>) -> FreeSplit<'a> {
    let mut paid: Vec<ModelGroup<'a>> = Vec::with_capacity(groups.len());
    let mut free_items: Vec<&'a Model> = Vec::new();
    for (category, items) in groups {
        let mut kept: Vec<&'a Model> = Vec::new();
        for m in items {
            if m.free() {
                free_items.push(m);
            } else {
                kept.push(m);
            }
        }
        if !kept.is_empty() {
            paid.push(ModelGroup { category, items: kept });
        }
    }
    let free = (!free_items.is_empty()).then(|| {
        let has_paid_opencode = paid.iter().any(|g| g.category == "opencode");
        ModelGroup {
            category: if has_paid_opencode { FREE_GROUP_KEY.to_owned() } else { "opencode".to_owned() },
            items: free_items,
        }
    });
    FreeSplit { groups: paid, free }
}
