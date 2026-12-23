//! TLS-buffered cold-chunk decompression and atomic suffix unpacking for [`Transcript`].

#![forbid(unsafe_code)]

use super::codec::decode_messages_into;
use super::{ChunkPayload, ColdChunk, PackEvent};
use crate::model::tool::ColdStr;
use crate::model::{Message, Transcript};

impl ColdChunk {
    fn decode_into(&self, out: &mut Vec<Message>) -> Option<()> {
        match &self.0.payload {
            ChunkPayload::Raw(bytes) => decode_messages_into(bytes, out),
            ChunkPayload::Compressed(bytes) => {
                ColdStr::with_zstd_decompressed_tls(bytes, self.0.raw_len as usize, |raw| {
                    decode_messages_into(raw, out)
                })
                .flatten()
            }
        }
    }
}

impl Transcript {
    /// Decodes `self.cold[from_idx..]` **before** mutating `self.cold` or `self.messages`, so a
    /// decode failure never discards chunks or unregisters `LIVE_COLD_USERS`.
    pub(super) fn unpack_suffix(&mut self, from_idx: usize, event: PackEvent) -> usize {
        let chunks = self.cold.chunks();
        if from_idx >= chunks.len() {
            return 0;
        }
        let target = &chunks[from_idx..];
        let expected: usize = target.iter().map(ColdChunk::msg_count).sum();
        let mut restored = Vec::with_capacity(expected.saturating_add(self.messages.len()));
        for c in target {
            if c.decode_into(&mut restored).is_none() {
                return 0;
            }
        }
        let added = restored.len();
        if added == 0 {
            return 0;
        }
        let was_synced = self
            .index
            .get_mut()
            .is_synced(&self.messages, self.structural_rev);
        restored.append(&mut self.messages);
        self.messages = restored;
        self.advance_structural_rev();
        self.index
            .get_mut()
            .on_prepend(was_synced, added, &self.messages, self.structural_rev);
        // Release chunks AFTER `self.messages` holds the restored `Message::User` entries.
        let released = self.cold.step(event);
        drop(released);
        added
    }
}
