//! A Word file's pictures, retained as compact encoded bytes and decoded lazily on page render
//! into a bounded decoded-RGBA LRU (`16 MiB`) with proportional downscaling for oversized photos.
//! After BetterOffice's native viewer (`images.rs`, Apache-2.0).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Result;
use base64::Engine as _;
use docx_parse::{
    RelationshipTarget, is_footer_relationship, is_header_relationship, is_image_relationship,
    parse_docx_relationship_parts, resolve_relationship_target,
};
use docx_raster::{ImageScope, MAX_DATA_URL_BYTES, NoteKind, scoped_image_key};
use vello::peniko::ImageData;

use crate::media::{DECODED_IMAGE_CACHE_BYTES, DecodedImageCache, decode_image};

pub struct ImageRegistry {
    encoded: HashMap<String, Arc<[u8]>>,
    cache: RefCell<DecodedImageCache>,
}

impl ImageRegistry {
    pub fn load(docx: &[u8]) -> Result<Self> {
        let parts = ooxml_opc::unzip_parts(docx).map_err(anyhow::Error::msg)?;
        let mut package = parts
            .into_iter()
            .map(|(path, bytes)| (lowercase_owned(path), bytes))
            .collect::<HashMap<_, _>>();
        let relationships = parse_docx_relationship_parts(docx)?;
        let body_part = relationships.relationship_parts.iter().find(|part| {
            part.path
                .eq_ignore_ascii_case("word/_rels/document.xml.rels")
        });
        let mut header_footer_ids = HashMap::new();
        if let Some(body_part) = body_part {
            for (_, relationship) in &body_part.relationships {
                if !(is_header_relationship(relationship) || is_footer_relationship(relationship)) {
                    continue;
                }
                if let RelationshipTarget::Internal(target) =
                    resolve_relationship_target(&body_part.path, relationship)?
                {
                    header_footer_ids.insert(lowercase_owned(target), relationship.id.clone());
                }
            }
        }

        // Deduplicate encoded media blobs by lowercase target path so repeated references across
        // headers, footers, or body share one compact `Arc<[u8]>`.
        let mut shared_targets: HashMap<String, Arc<[u8]>> = HashMap::new();
        let mut encoded = HashMap::new();
        for part in &relationships.relationship_parts {
            let Some(owner) = relationship_owner(&part.path) else {
                continue;
            };
            let scope = if owner.eq_ignore_ascii_case("word/document.xml") {
                ImageScope::Body
            } else if owner.eq_ignore_ascii_case("word/footnotes.xml") {
                ImageScope::Notes(NoteKind::Footnote)
            } else if owner.eq_ignore_ascii_case("word/endnotes.xml") {
                ImageScope::Notes(NoteKind::Endnote)
            } else {
                let owner_lower = lowercase_owned(owner);
                let Some(r_id) = header_footer_ids.get(&owner_lower) else {
                    continue;
                };
                ImageScope::HeaderFooter(r_id.as_str())
            };
            for (_, relationship) in &part.relationships {
                if !is_image_relationship(relationship) {
                    continue;
                }
                let RelationshipTarget::Internal(target) =
                    resolve_relationship_target(&part.path, relationship)?
                else {
                    continue;
                };
                let target_lower = lowercase_owned(target);
                let key = scoped_image_key(scope, &relationship.id);
                let bytes = if let Some(existing) = shared_targets.get(&target_lower) {
                    Arc::clone(existing)
                } else if let Some(raw) = package.remove(&target_lower) {
                    let shared: Arc<[u8]> = Arc::from(raw);
                    shared_targets.insert(target_lower, Arc::clone(&shared));
                    shared
                } else {
                    continue;
                };
                encoded.insert(key, bytes);
            }
        }
        Ok(Self {
            encoded,
            cache: RefCell::new(DecodedImageCache::new(DECODED_IMAGE_CACHE_BYTES)),
        })
    }

    pub fn get(&self, scope: ImageScope<'_>, rel_id: &str) -> Option<ImageData> {
        if rel_id.starts_with("data:") {
            return self
                .cache
                .borrow_mut()
                .get_or_decode(rel_id, || decode_data_url(rel_id))
                .ok();
        }
        let key = scoped_image_key(scope, rel_id);
        let bytes = self.encoded.get(&key)?;
        self.cache
            .borrow_mut()
            .get_or_decode(&key, || decode_image(bytes, rel_id))
            .ok()
    }
}

fn decode_data_url(source: &str) -> Result<ImageData, String> {
    let (metadata, payload) = source
        .split_once(',')
        .ok_or_else(|| "invalid data URL".to_owned())?;
    if !metadata.ends_with(";base64") {
        return Err("unsupported non-base64 data URL".to_owned());
    }
    let declared = payload.len() as u64 / 4 * 3;
    if declared > MAX_DATA_URL_BYTES {
        return Err("data URL exceeds byte limit".to_owned());
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(payload)
        .map_err(|e| format!("invalid base64 data URL: {e}"))?;
    decode_image(&bytes, "data URL")
}

fn lowercase_owned(mut s: String) -> String {
    if s.is_ascii() {
        s.make_ascii_lowercase();
        s
    } else {
        s.to_lowercase()
    }
}

fn relationship_owner(path: &str) -> Option<String> {
    let normalized = if path.contains('\\') {
        std::borrow::Cow::Owned(path.replace('\\', "/"))
    } else {
        std::borrow::Cow::Borrowed(path)
    };
    if let Some((directory, file)) = normalized.rsplit_once("/_rels/") {
        return Some(format!("{directory}/{}", file.strip_suffix(".rels")?));
    }
    let file = normalized.strip_prefix("_rels/")?;
    Some(file.strip_suffix(".rels")?.to_owned())
}
