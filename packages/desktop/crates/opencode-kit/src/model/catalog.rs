//! Provider model catalog metadata and native attachment capabilities.

use std::ops::Deref;
use std::sync::Arc;

const INPUT_NAMES: [&str; 5] = ["text", "image", "pdf", "audio", "video"];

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
            _ => 0,
        }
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
    pub const fn supports_text(self) -> bool {
        self.0 & Self::TEXT != 0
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

    #[inline]
    pub const fn supports_video(self) -> bool {
        self.0 & Self::VIDEO != 0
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
        self.0.as_ref().map(|a| Arc::as_ptr(a) as usize)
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

/// One selectable model from `/api/provider`.
#[derive(Clone, Debug, Default)]
pub struct Model {
    pub key: Box<str>,
    pub id: String,
    pub provider: String,
    /// What the model's group header says: its provider's name from `/api/provider`, or the
    /// provider's id when the server names it nothing better. Shared per provider via `Arc<str>`.
    pub group: Arc<str>,
    pub name: String,
    pub variants: ModelVariants,
    /// Left out of the list unless Manage models shows it (Desktop's default `visible`).
    pub hidden: bool,
    /// OpenCode's free models (Desktop's `isFreeModel`).
    pub free: bool,
    /// Named "(latest)" by the server: its row says Latest (`models.tsx:110`).
    pub latest: bool,
    /// Whether any cost tier of this model costs money (> 0).
    pub paid: bool,
    /// When the server says the model was released (epoch milliseconds, 0 when it gives no
    /// date): the picker lists the newest release first.
    pub released: i64,
    /// What it reads, in Desktop's order (text, image, pdf, audio, video), packed into a `u8`
    /// bitmask, and whether it calls tools: the flyout's summary under its efforts (`details.tsx:32-43`).
    pub inputs: ModelInputs,
    pub tools: bool,
    /// True when this entry is another catalog model served faster or slower (`experimental.speed`),
    /// so model lists and settings show the base model once instead of listing speeds separately.
    pub is_speed: bool,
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
    /// Builds a packed [`ModelInputs`] bitmask from modality flags without requiring callers to
    /// import `ModelInputs` directly.
    #[inline]
    pub const fn inputs_from_flags(text: bool, image: bool, pdf: bool, audio: bool, video: bool) -> ModelInputs {
        ModelInputs::from_flags(text, image, pdf, audio, video)
    }

    /// Packs a variant list into a thin, shareable [`ModelVariants`] handle.
    #[inline]
    pub fn pack_variants(variants: Vec<String>) -> ModelVariants {
        ModelVariants::from_vec(variants)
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

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<ModelInputs>() == 1);
    assert!(size_of::<ModelVariants>() == 8);
    assert!(size_of::<Model>() <= 128);
};

/// What a model reads natively besides text (`AttachmentDestination.input`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AttachmentInput {
    pub image: bool,
    pub pdf: bool,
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
            if m.free {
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
