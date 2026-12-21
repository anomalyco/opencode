//! Files on user messages and tool results, and the user files the app keeps per message.

use super::*;
use std::borrow::Cow;
use std::fmt;
use std::sync::RwLock;

use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

use crate::json::lenient::{Atom, KeyStr, drain_seq, lenient_arms, map_visitor, seq_visitor};

/// Borrowed/owned fields extracted directly from a JSON file or tool-content object without
/// building an intermediate `serde_json::Value` DOM.
#[derive(Default)]
pub(crate) struct WireFileFields<'de> {
    pub(crate) ty: Option<Cow<'de, str>>,
    pub(crate) text: Option<Cow<'de, str>>,
    pub(crate) mime: Option<Cow<'de, str>>,
    pub(crate) name: Option<Cow<'de, str>>,
    pub(crate) description: Option<Cow<'de, str>>,
    pub(crate) uri: Option<Cow<'de, str>>,
    pub(crate) data: Option<Cow<'de, str>>,
    pub(crate) source_uri: Option<Cow<'de, str>>,
    pub(crate) has_mention: bool,
    pub(crate) mention_start: Option<u64>,
    pub(crate) mention_end: Option<u64>,
    pub(crate) mention_text: Option<Cow<'de, str>>,
}

#[derive(Default)]
struct WireSourceUri<'de>(Option<Cow<'de, str>>);

map_visitor!('de, WireSourceUri<'de>, WireSourceUri(None), |map| {
    let mut uri = None;
    while let Some(k) = map.next_key::<KeyStr<'de>>()? {
        if &*k == "uri" {
            uri = map.next_value::<Atom<'de>>()?.into_cow();
        } else {
            map.next_value::<IgnoredAny>()?;
        }
    }
    Ok(WireSourceUri(uri))
});

#[derive(Default)]
struct WireMentionField<'de> {
    present: bool,
    start: Option<u64>,
    end: Option<u64>,
    text: Option<Cow<'de, str>>,
}

impl<'de> de::Deserialize<'de> for WireMentionField<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = WireMentionField<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON mention value")
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(WireMentionField::default())
            }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(WireMentionField::default())
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(WireMentionField { present: true, ..Default::default() })
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(WireMentionField { present: true, ..Default::default() })
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(WireMentionField { present: true, ..Default::default() })
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(WireMentionField { present: true, ..Default::default() })
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(WireMentionField { present: true, ..Default::default() })
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(WireMentionField { present: true, ..Default::default() })
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = WireMentionField { present: true, ..Default::default() };
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    match &*k {
                        "start" => out.start = map.next_value::<Atom<'de>>()?.as_u64(),
                        "end" => out.end = map.next_value::<Atom<'de>>()?.as_u64(),
                        "text" => out.text = map.next_value::<Atom<'de>>()?.into_cow(),
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(out)
            }
        }
        d.deserialize_any(V)
    }
}

pub(crate) struct WireOptFileFields<'de>(pub(crate) Option<WireFileFields<'de>>);

impl<'de> de::Deserialize<'de> for WireOptFileFields<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            lenient_arms!(WireOptFileFields<'de>, WireOptFileFields(None));
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(WireOptFileFields(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = WireFileFields::default();
                while let Some(k) = map.next_key::<KeyStr<'de>>()? {
                    match &*k {
                        "type" => out.ty = map.next_value::<Atom<'de>>()?.into_cow(),
                        "text" => out.text = map.next_value::<Atom<'de>>()?.into_cow(),
                        "mime" => out.mime = map.next_value::<Atom<'de>>()?.into_cow(),
                        "name" => out.name = map.next_value::<Atom<'de>>()?.into_cow(),
                        "description" => out.description = map.next_value::<Atom<'de>>()?.into_cow(),
                        "uri" => out.uri = map.next_value::<Atom<'de>>()?.into_cow(),
                        "data" => out.data = map.next_value::<Atom<'de>>()?.into_cow(),
                        "source" => out.source_uri = map.next_value::<WireSourceUri<'de>>()?.0,
                        "mention" => {
                            let m = map.next_value::<WireMentionField<'de>>()?;
                            out.has_mention = m.present;
                            out.mention_start = m.start;
                            out.mention_end = m.end;
                            out.mention_text = m.text;
                        }
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(WireOptFileFields(Some(out)))
            }
        }
        d.deserialize_any(V)
    }
}

pub(crate) struct WireFileSeq<'de>(pub(crate) Option<Vec<WireFileFields<'de>>>);

seq_visitor!('de, WireFileSeq<'de>, WireFileSeq(None), |seq| {
    let mut out = Vec::new();
    while let Some(WireOptFileFields(item)) = seq.next_element()? {
        if let Some(f) = item {
            out.push(f);
        }
    }
    Ok(WireFileSeq(Some(out)))
});

impl<'a> WireFileFields<'a> {
    fn from_value(f: &'a Value) -> Self {
        Self {
            ty: f["type"].as_str().map(Cow::Borrowed),
            text: None,
            mime: f["mime"].as_str().map(Cow::Borrowed),
            name: f["name"].as_str().map(Cow::Borrowed),
            description: f["description"].as_str().map(Cow::Borrowed),
            uri: f["uri"].as_str().map(Cow::Borrowed),
            data: f["data"].as_str().map(Cow::Borrowed),
            source_uri: f["source"]["uri"].as_str().map(Cow::Borrowed),
            has_mention: !f["mention"].is_null(),
            mention_start: f["mention"]["start"].as_u64(),
            mention_end: f["mention"]["end"].as_u64(),
            mention_text: f["mention"]["text"].as_str().map(Cow::Borrowed),
        }
    }
}

/// Builds an [`Attachment`] directly from streamed or borrowed [`WireFileFields`] without
/// allocating a `serde_json::Value`.
pub(crate) fn parse_attachment_fields(f: &WireFileFields<'_>) -> Option<Attachment> {
    if f.source_uri.as_deref().is_some_and(|u| u.starts_with("file:")) {
        return None;
    }
    if f.has_mention && !f.mime.as_deref().is_some_and(Attachment::is_inline_media) {
        return None;
    }
    if let Some(hash) = f.uri.as_deref().and_then(media_hash) {
        return Some(Attachment {
            mime: f.mime.as_deref().unwrap_or("").to_owned(),
            name: f.name.as_deref().unwrap_or("").to_owned(),
            media: Some(hash.to_owned()),
            ..Default::default()
        });
    }
    let (mime, bytes) = match (f.data.as_deref(), f.uri.as_deref()) {
        (Some(data), _) => (f.mime.as_deref().unwrap_or("").to_owned(), base64_decode(data)?),
        (None, Some(uri)) => {
            let (head, data) = uri.strip_prefix("data:")?.split_once(',')?;
            let head_mime = head.split(';').next().unwrap_or("");
            if !head.ends_with(";base64") {
                return None;
            }
            let mime = f.mime.as_deref().unwrap_or(head_mime).to_owned();
            (mime, base64_decode(data)?)
        }
        _ => return None,
    };
    Some(Attachment {
        mime,
        name: f.name.as_deref().unwrap_or("").to_owned(),
        bytes: bytes.into(),
        media: None,
    })
}

/// Zero-DOM counterpart to [`parse_user_attachments`], deduplicating repeated inline media
/// entries directly from streamed [`WireFileFields`] while preserving each mention's UTF-16 start
/// index (`opencode#71123`).
pub(crate) fn parse_user_attachments_from_wire(
    items: &[WireFileFields<'_>],
) -> (Vec<Attachment>, Vec<(usize, usize)>) {
    let mut seen = HashMap::new();
    let mut mentions = Vec::new();
    let mut out = Vec::new();
    for item in items.iter().filter(|c| c.ty.as_deref().is_none_or(|t| t == "file")) {
        let Some(att) = parse_attachment_fields(item) else { continue };
        if let Some(mention_text) = item.mention_text.as_deref().filter(|t| !t.is_empty()) {
            let mime = item.mime.as_deref().unwrap_or_else(|| {
                item.uri
                    .as_deref()
                    .and_then(|u| u.strip_prefix("data:")?.split_once(',')?.0.split(';').next())
                    .unwrap_or("")
            });
            let name = item.name.as_deref().unwrap_or("");
            let desc = item.description.as_deref().unwrap_or("");
            let payload = item
                .uri
                .as_deref()
                .or(item.source_uri.as_deref())
                .or(item.data.as_deref())
                .unwrap_or("");
            let index = *seen
                .entry((mime, name, desc, mention_text, payload))
                .or_insert(out.len());
            if let Some(start) = item.mention_start {
                mentions.push((start as usize, index));
            }
            if index != out.len() {
                continue;
            }
        }
        out.push(att);
    }
    out.shrink_to_fit();
    (out, mentions)
}

pub(crate) fn record_user_files_from_wire(id: &str, items: &[WireFileFields<'_>]) {
    let (files, mentions) = parse_user_attachments_from_wire(items);
    if !files.is_empty() {
        store_user_files(id, files, mentions);
    }
}
/// A file on a user message or a tool result. The server inlines its bytes, or, for a client
/// that opts in (see [`crate::client::MEDIA_CAPABILITY`]) on a session with
/// `experimental.media_blob` on, sends a `media:<hash>` ref: then `media` is the hash, `bytes`
/// is empty, and `GET /api/experimental/media/:hash` has the bytes.
#[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Attachment {
    pub mime: String,
    pub name: String,
    pub bytes: Arc<[u8]>,
    pub media: Option<String>,
}

impl std::fmt::Debug for Attachment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.media {
            Some(hash) => write!(f, "Attachment({}, {}, media:{hash})", self.mime, self.name),
            None => write!(f, "Attachment({}, {}, {} bytes)", self.mime, self.name, self.bytes.len()),
        }
    }
}

impl Attachment {
    pub fn is_image(&self) -> bool {
        self.mime.starts_with("image/")
    }

    /// Inline media stays attached even when mentioned, unlike a text `@file` reference
    /// (`packages/session-ui/src/components/message-file.ts` `attached`, extended to audio).
    pub(crate) fn is_inline_media(mime: &str) -> bool {
        mime.starts_with("image/") || mime.starts_with("audio/") || mime == "application/pdf"
    }

    /// The server's `[media unavailable: <name> (<mime>)]`, which stands in for a ref whose
    /// stored bytes are gone.
    pub fn unavailable(&self) -> Option<&str> {
        if self.mime != "text/plain" || self.media.is_some() {
            return None;
        }
        std::str::from_utf8(&self.bytes).ok().filter(|t| t.starts_with("[media unavailable: ") && t.ends_with(']'))
    }
}

/// The blob hash in a `media:<hash>` ref (64 lowercase hex digits), the only form the server
/// sends stored media in.
pub fn media_hash(uri: &str) -> Option<&str> {
    uri.strip_prefix("media:").filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}

/// Standard base64, padding optional; None on anything else.
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    use base64::{
        Engine as _, alphabet,
        engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
    };
    const ENGINE: GeneralPurpose = GeneralPurpose::new(
        &alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_padding_mode(DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    );
    ENGINE.decode(s.trim_end_matches('=')).ok()
}

/// One file: `{data, mime, name}` (base64), `{uri: "data:…;base64,…", mime, name}` or a
/// `{uri: "media:<hash>", mime, name, bytes}` ref. Other URIs (`file://`) are skipped.
pub fn parse_attachment(f: &Value) -> Option<Attachment> {
    parse_attachment_fields(&WireFileFields::from_value(f))
}

pub(super) fn parse_attachments(list: &Value) -> Vec<Attachment> {
    let mut out: Vec<Attachment> = list.as_array().into_iter().flatten().filter(|c| c["type"].as_str().is_none_or(|t| t == "file")).filter_map(parse_attachment).collect();
    out.shrink_to_fit();
    out
}

/// Parses a user message's `files[]`, deduplicating repeated entries emitted when the same inline
/// media attachment is `@`-mentioned multiple times (`deduplicateAttached`,
/// `packages/session-ui/src/components/message-file.ts`, `opencode#68157`).
/// Keep each mention's UTF-16 start tied to its attachment even if names collide.
pub(super) fn parse_user_attachments(list: &Value) -> (Vec<Attachment>, Vec<(usize, usize)>) {
    let items: Vec<WireFileFields<'_>> = list
        .as_array()
        .into_iter()
        .flatten()
        .map(WireFileFields::from_value)
        .collect();
    parse_user_attachments_from_wire(&items)
}

/// Explicit two-sweep grace phase for active-sweep `USER_FILES` retention so entries written by
/// an in-flight background page worker right before `poll_pages` adopts the page are never dropped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum OrphanPhase {
    /// Referenced on the last retention sweep or freshly written by `set_user_files`.
    #[default]
    Live,
    /// Observed unreferenced on one active grace sweep; evicted if still unreferenced on the next.
    GraceOnce,
}

fn step_orphan(phase: &mut OrphanPhase, kept: bool) -> bool {
    match (*phase, kept) {
        (_, true) => {
            *phase = OrphanPhase::Live;
            true
        }
        (OrphanPhase::Live, false) => {
            *phase = OrphanPhase::GraceOnce;
            true
        }
        (OrphanPhase::GraceOnce, false) => false,
    }
}

struct UserFileEntry {
    files: Arc<[Attachment]>,
    mentions: Vec<(usize, usize)>,
    phase: OrphanPhase,
}

static USER_FILE_STORE: OnceLock<RwLock<FxHashMap<String, UserFileEntry>>> = OnceLock::new();
static USER_FILE_COUNT: AtomicUsize = AtomicUsize::new(0);
static EMPTY_FILES: OnceLock<Arc<[Attachment]>> = OnceLock::new();

/// User messages' files, by message id. `Message::User` has no field for them, so apps that
/// build one as a literal keep compiling; `parse_message` fills this and apps read it.
fn user_file_store() -> &'static RwLock<FxHashMap<String, UserFileEntry>> {
    USER_FILE_STORE.get_or_init(Default::default)
}

fn empty_files() -> Arc<[Attachment]> {
    Arc::clone(EMPTY_FILES.get_or_init(|| Arc::from([])))
}

/// Returns `true` when `USER_FILES` currently holds at least one entry.
pub fn has_user_files() -> bool {
    USER_FILE_COUNT.load(Ordering::Acquire) > 0
}

/// Approximate heap bytes retained by the global `USER_FILES` store, deduplicating shared
/// `Arc<[u8]>` payloads against `seen_bytes`.
pub fn user_files_bytes(seen_bytes: &mut std::collections::HashSet<usize>) -> usize {
    let Some(lock) = USER_FILE_STORE.get() else { return 0 };
    let store = lock.read().unwrap_or_else(PoisonError::into_inner);
    let mut total = store
        .capacity()
        .saturating_mul(std::mem::size_of::<String>() + std::mem::size_of::<UserFileEntry>() + 1);
    for (id, entry) in store.iter() {
        total = total
            .saturating_add(id.capacity())
            .saturating_add(entry.mentions.capacity() * size_of::<(usize, usize)>())
            .saturating_add(entry.files.len().saturating_mul(std::mem::size_of::<Attachment>()));
        for att in entry.files.iter() {
            let raw = if !att.bytes.is_empty()
                && seen_bytes.insert(Arc::as_ptr(&att.bytes).cast::<()>() as usize)
            {
                att.bytes.len()
            } else {
                0
            };
            total = total
                .saturating_add(att.mime.capacity())
                .saturating_add(att.name.capacity())
                .saturating_add(raw)
                .saturating_add(att.media.as_ref().map_or(0, String::capacity));
        }
    }
    total
}

/// Keeps only the user messages `keep` says are still held (`model::retain_user_messages`),
/// returning evicted attachment slices so callers can drop multi-MiB blobs outside the lock and
/// off the UI thread.
pub(crate) fn retain_user_files_detached(keep: &dyn Fn(&str) -> bool) -> Vec<Arc<[Attachment]>> {
    if USER_FILE_COUNT.load(Ordering::Acquire) == 0 {
        return Vec::new();
    }
    let mut store = user_file_store().write().unwrap_or_else(PoisonError::into_inner);
    let evicted: Vec<Arc<[Attachment]>> = store
        .extract_if(|id, entry| {
            if keep(id) {
                entry.phase = OrphanPhase::Live;
                false
            } else {
                true
            }
        })
        .map(|(_, entry)| entry.files)
        .collect();
    USER_FILE_COUNT.store(store.len(), Ordering::Release);
    if store.capacity() > store.len().saturating_mul(2).saturating_add(64) {
        store.shrink_to_fit();
    }
    evicted
}

/// Two-sweep grace retention for `USER_FILES` on active periodic sweeps: an unreferenced entry
/// moves from `Live` to `GraceOnce` on the first sweep and is evicted only if still unreferenced
/// on a later grace sweep (callers enforce the inter-sweep delay). Returns whether any entry
/// remains in `GraceOnce` awaiting confirmation, plus evicted attachment slices for off-UI drops.
pub fn retain_user_files_grace_detached(keep: &dyn Fn(&str) -> bool) -> (bool, Vec<Arc<[Attachment]>>) {
    if USER_FILE_COUNT.load(Ordering::Acquire) == 0 {
        return (false, Vec::new());
    }
    let mut store = user_file_store().write().unwrap_or_else(PoisonError::into_inner);
    if store.is_empty() {
        return (false, Vec::new());
    }
    let mut has_graced = false;
    let evicted: Vec<Arc<[Attachment]>> = store
        .extract_if(|id, entry| {
            let keep_entry = step_orphan(&mut entry.phase, keep(id) || super::cold_chunks::is_live_user_id(id));
            if keep_entry && entry.phase == OrphanPhase::GraceOnce {
                has_graced = true;
            }
            !keep_entry
        })
        .map(|(_, entry)| entry.files)
        .collect();
    USER_FILE_COUNT.store(store.len(), Ordering::Release);
    if store.capacity() > store.len().saturating_mul(2).saturating_add(64) {
        store.shrink_to_fit();
    }
    let dropped = !evicted.is_empty();
    drop(store);
    if dropped {
        extras_changed();
    }
    (has_graced, evicted)
}

/// Moves whenever a prompt's files, comments or path attachments change: what a prompt's row
/// shows beside its words, held outside the transcript. A projection of the timeline that read
/// them keeps while it holds.
pub fn prompt_extras_generation() -> u64 {
    EXTRAS.load(Ordering::Acquire)
}

static EXTRAS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Records that a prompt's extras changed ([`prompt_extras_generation`]).
pub(crate) fn extras_changed() {
    EXTRAS.fetch_add(1, Ordering::AcqRel);
}

/// The files on user message `id` (empty when it has none).
pub fn user_files(id: &str) -> Arc<[Attachment]> {
    if USER_FILE_COUNT.load(Ordering::Acquire) == 0 {
        return empty_files();
    }
    user_file_store()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .get(id)
        .map(|entry| entry.files.clone())
        .unwrap_or_else(empty_files)
}

/// Records the files on user message `id`, as a local echo of a sent prompt has them.
pub fn set_user_files(id: &str, files: Vec<Attachment>) {
    store_user_files(id, files, Vec::new());
}

pub(super) fn record_user_files(id: &str, list: &Value) {
    let (files, mentions) = parse_user_attachments(list);
    if !files.is_empty() {
        store_user_files(id, files, mentions);
    }
}

/// Inline and path attachment keys for prompt `id`, by UTF-16 mention start.
pub fn user_file_mentions(id: &str) -> HashMap<usize, String> {
    let mut keys = HashMap::new();
    for path in crate::mention::user_path_attachments(id).iter() {
        for mark in &path.mentions {
            keys.insert(mark.start, crate::prompt::path_attachment_key(&path.path));
        }
    }
    if USER_FILE_COUNT.load(Ordering::Acquire) == 0 { return keys; }
    let store = user_file_store().read().unwrap_or_else(PoisonError::into_inner);
    if let Some(entry) = store.get(id) {
        for &(start, index) in &entry.mentions {
            keys.insert(start, crate::prompt::inline_attachment_key(&entry.files[index]));
        }
    }
    keys
}

/// Seeds `USER_FILES` for `id` from a cached preview or copy without downgrading an already-loaded
/// entry. Previews omit inline bytes above `preview::INLINE_MAX` and drop file-mention offsets,
/// so a late or concurrent preview decode must never overwrite live bytes parsed from the server
/// or a local send echo (`opencode#72415`).
pub(super) fn restore_user_files(id: &str, files: Vec<Attachment>) {
    if files.is_empty() {
        return;
    }
    let mut store = user_file_store().write().unwrap_or_else(PoisonError::into_inner);
    if let Some(old) = store.get_mut(id)
        && !old.files.is_empty()
    {
        old.phase = OrphanPhase::Live;
        return;
    }
    store.insert(id.to_owned(), UserFileEntry { files: files.into(), mentions: Vec::new(), phase: OrphanPhase::Live });
    USER_FILE_COUNT.store(store.len(), Ordering::Release);
    drop(store);
    extras_changed();
}

pub(super) fn store_user_files(id: &str, files: Vec<Attachment>, mentions: Vec<(usize, usize)>) {
    if files.is_empty() && USER_FILE_COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut store = user_file_store().write().unwrap_or_else(PoisonError::into_inner);
    // A cached page and its refresh describe the same immutable prompt. Preserve the bytes'
    // identity so clients can keep already-decoded images while the refresh is parsed, and clear
    // any pending `GraceOnce` mark so an in-flight refresh is never dropped on the next sweep.
    if let Some(old) = store.get_mut(id)
        && old.files.as_ref() == files.as_slice()
    {
        old.phase = OrphanPhase::Live;
        if !mentions.is_empty() {
            old.mentions = mentions;
        }
        return;
    }
    if files.is_empty() {
        if store.remove(id).is_some() {
            USER_FILE_COUNT.store(store.len(), Ordering::Release);
            drop(store);
            extras_changed();
        }
    } else {
        store.insert(id.to_owned(), UserFileEntry { files: files.into(), mentions, phase: OrphanPhase::Live });
        USER_FILE_COUNT.store(store.len(), Ordering::Release);
        drop(store);
        extras_changed();
    }
}
