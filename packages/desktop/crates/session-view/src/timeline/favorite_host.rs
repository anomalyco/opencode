//! Host callbacks for the assistant footer's star button (saved message favorites).

/// Saved message favorites capability embedded by [`super::super::TimelineHost`].
pub trait FavoriteHost {
    /// Whether assistant footers offer the Add to favorites / Remove from favorites star.
    fn favorites_enabled(&self) -> bool {
        false
    }

    /// Whether assistant message `message_id` of `session` is a saved favorite.
    fn message_favorite_has(&self, _session: &str, _message_id: &str) -> bool {
        false
    }

    /// Saves or removes assistant message `message_id` of `session`, anchored to its prompt row.
    fn message_favorite_toggle(
        &mut self,
        _session: &str,
        _message_id: &str,
        _anchor_id: Option<&str>,
        _text: String,
        _created: i64,
    ) {
    }

    /// Monotonic version of saved favorites; changing it rebuilds turn footers.
    fn favorite_version(&self) -> u64 {
        0
    }
}
