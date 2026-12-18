//! Only resolved reply mentions belong here. The spelling in Markdown determines placement;
//! the server path determines which file the tile and lightbox open.
use std::collections::HashMap;

#[derive(Debug)]
pub struct ReplyAsset {
    pub text: Box<str>,
    pub path: Box<str>,
}

impl ReplyAsset {
    // Match the server's literal spelling, not a suffix of another file's name.
    pub(super) fn occurs_in(&self, text: &str) -> bool {
        let path_char = |c: char| c.is_alphanumeric() || matches!(c, '/' | '\\' | '_' | '-');
        text.match_indices(self.text.as_ref()).any(|(start, value)| {
            !text[..start].ends_with(path_char) && !text[start + value.len()..].starts_with(path_char)
        })
    }
}

#[derive(Default, Debug)]
pub struct ReplyIndex(HashMap<Box<str>, Vec<ReplyAsset>>);

impl ReplyIndex {
    pub fn contains(&self, message: &str) -> bool {
        self.0.contains_key(message)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn insert(&mut self, message: &str, row: ReplyAsset) {
        self.0.entry(message.into()).or_default().push(row);
    }

    pub fn message(&self, id: &str) -> &[ReplyAsset] {
        self.0.get(id).map_or(&[], Vec::as_slice)
    }

    pub fn estimated_bytes(&self) -> usize {
        self.0.capacity() * size_of::<(Box<str>, Vec<ReplyAsset>)>()
            + self
                .0
                .iter()
                .map(|(key, rows)| {
                    key.len()
                        + rows.capacity() * size_of::<ReplyAsset>()
                        + rows.iter().map(|row| row.text.len() + row.path.len()).sum::<usize>()
                })
                .sum::<usize>()
    }
}
