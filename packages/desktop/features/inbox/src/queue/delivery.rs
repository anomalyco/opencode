//! Where a prompt lands: the keys the timeline mounts once the server delivers a prompt, and
//! the row the open tray's room hands off to.
//!
//! A queued prompt's strip row is keyed `queued-{origin}` (its prompt's id as first queued), while
//! the timeline mounts `u-{id}` for words or comments and `ui-{id}` for files alone. Neither can
//! be synthesized from the delivery's inbox id: an edit can leave `queued-A` drawn for a prompt
//! the wire calls B, and a files-only prompt never draws a bubble. Both are read from the same
//! facts the projection uses (`delivery::rows`, `prompt_images_in`) before the inbox drops the
//! item, so an automatic delivery flies from the row that is actually there into the row that
//! actually mounts.

use opencode_kit::model;

use super::view::Row;

/// The timeline keys one prompt mounts when delivered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelineEnds {
    /// The delivered prompt's id (the transcript message's).
    pub id: String,
    /// The row the tray's room hands off to (`delivery::rows`).
    pub row: String,
    /// The face a launch lands on: `u-{id}/bubble` or `ui-{id}/attachments`.
    pub face: String,
}

/// Resolves the timeline row and face for prompt `id` from its words (`has_words`) and inline
/// files (`has_files`) plus stored comments, user files, path attachments and secrets, matching
/// `session_view::timeline::delivery::rows` and `session_view::timeline::attachments::any`.
pub fn ends_for(id: &str, has_words: bool, has_files: bool) -> Option<TimelineEnds> {
    if has_words || !model::user_comments(id).is_empty() {
        return Some(TimelineEnds {
            id: id.to_owned(),
            row: format!("u-{id}"),
            face: format!("u-{id}/bubble"),
        });
    }
    if has_files
        || !model::user_files(id).is_empty()
        || !opencode_kit::mention::user_path_attachments(id).is_empty()
        || !model::user_secrets(id).is_empty()
    {
        return Some(TimelineEnds {
            id: id.to_owned(),
            row: format!("ui-{id}"),
            face: format!("ui-{id}/attachments"),
        });
    }
    None
}

impl Row {
    /// The keys the timeline mounts for this prompt once it is delivered: its bubble, or the
    /// files it carries alone. None when it draws neither (`delivery::rows`,
    /// `prompt_images_in`).
    pub fn timeline_ends(&self) -> Option<TimelineEnds> {
        ends_for(&self.id, !self.text.trim().is_empty() || self.comments > 0, self.files > 0)
    }
}

/// The timeline keys `item` mounts once delivered, decided from its own words, comments, files
/// and secrets while the inbox still holds it.
pub fn delivered_ends(item: &model::InboxItem) -> Option<TimelineEnds> {
    ends_for(&item.id, !item.text.trim().is_empty(), !item.files.is_empty())
}
