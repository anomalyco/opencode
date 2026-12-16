//! Message-menu items and metadata for toggling saved favorites from `crate::rewind`.

use opencode_kit::mention;
use opencode_kit::model::Message;
use opencode_ui::popup::Item;

use crate::rewind::RewindHost;

/// The Add to favorites / Remove from favorites item for message `mid`.
pub(crate) fn favorite_item(host: &dyn RewindHost, session: &str, mid: &str) -> Item {
    let saved = host.favorite_has(session, mid);
    let (label, icon) = if saved {
        (
            opencode_i18n::t!("rune.message.unfavorite"),
            &session_view::timeline::STAR_FILLED,
        )
    } else {
        (
            opencode_i18n::t!("rune.message.favorite"),
            &session_view::timeline::STAR,
        )
    };
    Item::new("favorite", label).icon(icon)
}

/// The prompt row that owns assistant message `mid`: the newest user message before it.
pub(crate) fn reply_anchor(host: &dyn RewindHost, session: &str, mid: &str) -> Option<String> {
    let t = host.transcript(session)?;
    let mut anchor = None;
    for m in &t.messages {
        match m {
            Message::User { id, .. } => anchor = Some(id.clone()),
            Message::Assistant(a) if a.id == mid => return anchor,
            _ => {}
        }
    }
    None
}

/// When assistant message `mid` started, Unix ms (0 when unknown).
pub(crate) fn reply_created(host: &dyn RewindHost, session: &str, mid: &str) -> i64 {
    host.transcript(session)
        .and_then(|t| {
            t.messages.iter().find_map(|m| match m {
                Message::Assistant(a) if a.id == mid => Some(a.created),
                _ => None,
            })
        })
        .unwrap_or(0)
}

/// When user message `id` was sent, Unix ms, from its recorded timestamp or id.
pub(crate) fn created_ms(id: &str) -> Option<i64> {
    mention::user_created(id).or_else(|| {
        let hex = id.strip_prefix("msg_")?.get(..12)?;
        u64::from_str_radix(hex, 16)
            .ok()
            .map(|v| (v >> 12) as i64)
            .filter(|&v| v > 1_500_000_000_000)
    })
}
