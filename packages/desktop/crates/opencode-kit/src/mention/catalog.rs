//! Snapshot the picked identity: renames and provider changes must not retarget drafts.
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::{UserMention, utf16_to_byte};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum MentionKind {
    Agent,
    Skill,
    File,
    /// An image file or inline/path image attachment (`image/*` or image file extension).
    Image,
    /// A file mention whose mime is `application/x-directory` (or a folder path ending in `/`).
    Directory,
    Session,
    Catalog(Arc<CatalogRef>),
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum CatalogRef {
    Project { id: String, name: String, directory: String },
    Model { provider: String, id: String, name: String },
    /// The model a subagent runs on, named by its tag (`fable5.1-xhigh`).
    Subagent {
        provider: String,
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        variant: Option<String>,
        name: String,
    },
}

impl CatalogRef {
    pub fn key(&self) -> String {
        format!("catalog:{}", serde_json::to_string(self).expect("string fields"))
    }

    pub fn from_key(key: &str) -> Option<Self> {
        serde_json::from_str(key.strip_prefix("catalog:")?).ok()
    }

    pub fn name(&self) -> &str {
        match self {
            Self::Project { name, .. } | Self::Model { name, .. } | Self::Subagent { name, .. } => name,
        }
    }

    pub fn expansion(&self) -> String {
        match self {
            Self::Project { name, directory, .. } => format!("@project:{name} ({directory})"),
            Self::Model { provider, id, .. } => format!("@{provider}/{id}"),
            // The main model reads this and passes the reference to its subagent tool as `model`.
            Self::Subagent { provider, id, variant: None, .. } => format!("@subagent(model: {provider}/{id})"),
            Self::Subagent { provider, id, variant: Some(variant), .. } => format!("@subagent(model: {provider}/{id}#{variant})"),
        }
    }

    pub(super) fn heap_bytes(&self) -> usize {
        size_of::<Self>() + match self {
            Self::Project { name, id, directory } => name.capacity() + id.capacity() + directory.capacity(),
            Self::Model { name, id, provider } => name.capacity() + id.capacity() + provider.capacity(),
            Self::Subagent { name, id, provider, variant } => {
                name.capacity() + id.capacity() + provider.capacity() + variant.as_ref().map_or(0, String::capacity)
            }
        }
    }
}

/// UTF-16 offsets in the expanded prompt and in the queue editor's displayText.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CatalogMention {
    pub start: usize,
    pub display_start: usize,
    pub target: CatalogRef,
}

impl CatalogMention {
    pub fn read(value: &serde_json::Value) -> Vec<Self> {
        value.as_array().into_iter().flatten().filter_map(|v| Self::deserialize(v).ok()).collect()
    }

    pub fn recorded(self, body: &str) -> Option<UserMention> {
        let at = utf16_to_byte(body, self.start)?;
        let expansion = self.target.expansion();
        let range = at..at.checked_add(expansion.len())?;
        (body.get(range.clone())? == expansion).then(|| UserMention {
            range,
            kind: MentionKind::Catalog(Arc::new(self.target)),
        })
    }

    /// Convert a mention boundary in the expanded body to a byte offset in displayText.
    /// Both UTF-16 offsets are absolute, so only the last preceding expansion matters.
    pub fn display_byte(refs: &[Self], display: &str, offset: usize) -> Option<usize> {
        let Some(m) = refs.iter().rev().find(|m| m.start < offset) else {
            return utf16_to_byte(display, offset);
        };
        let tail = (offset - m.start).checked_sub(m.target.expansion().encode_utf16().count())?;
        let end = m.display_range(display)?.end;
        Some(end + utf16_to_byte(&display[end..], tail)?)
    }

    pub(crate) fn displayed(self, display: &str) -> Option<UserMention> {
        Some(UserMention {
            range: self.display_range(display)?,
            kind: MentionKind::Catalog(Arc::new(self.target)),
        })
    }

    pub fn display_range(&self, display: &str) -> Option<std::ops::Range<usize>> {
        let at = utf16_to_byte(display, self.display_start)?;
        let shown = format!("@{}", self.target.name());
        let range = at..at.checked_add(shown.len())?;
        (display.get(range.clone())? == shown).then_some(range)
    }
}
