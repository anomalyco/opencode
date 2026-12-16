//! Saved message favorites and their `opencode.global.dat` shape, matching Desktop's
//! `session.favorites` store (`packages/app/src/session/favorites.ts`):
//! `{ messages: [{ server, sessionID, messageID, anchorID?, role, text, created, favorited }] }`.
//! The store is local to this desktop and shared across windows like pinned sessions.

use serde_json::{Value, json};

/// Desktop's global state namespace (`opencode.global.dat`).
pub const NAMESPACE: &str = "opencode.global.dat";
/// Key under `opencode.global.dat` for saved messages.
pub const KEY: &str = "session.favorites";
/// A saved message keeps at most this many characters of its text.
pub const MAX_TEXT: usize = 4_000;

/// Whether a favorite is a prompt the user sent or an assistant reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FavoriteRole {
    User,
    Assistant,
}

impl FavoriteRole {
    fn as_str(self) -> &'static str {
        match self {
            FavoriteRole::User => "user",
            FavoriteRole::Assistant => "assistant",
        }
    }

    fn from_str(value: &str) -> Option<FavoriteRole> {
        match value {
            "user" => Some(FavoriteRole::User),
            "assistant" => Some(FavoriteRole::Assistant),
            _ => None,
        }
    }
}

/// A message the user saved, with a snapshot of its text for the favorites list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Favorite {
    pub server: String,
    pub session_id: String,
    pub message_id: String,
    /// The prompt row that owns the message, used to scroll an assistant favorite into view.
    pub anchor_id: Option<String>,
    pub role: FavoriteRole,
    pub text: String,
    /// When the message was created, Unix ms.
    pub created: i64,
    /// When it was saved, Unix ms; newer favorites list first.
    pub favorited: i64,
}

/// What the message actions hand to the store when the user toggles a favorite.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FavoriteInput {
    pub message_id: String,
    pub anchor_id: Option<String>,
    pub role: FavoriteRole,
    pub text: String,
    pub created: i64,
}

fn favorite_from_json(value: &Value) -> Option<Favorite> {
    Some(Favorite {
        server: value["server"].as_str()?.to_owned(),
        session_id: value["sessionID"].as_str()?.to_owned(),
        message_id: value["messageID"].as_str()?.to_owned(),
        anchor_id: value["anchorID"].as_str().map(str::to_owned),
        role: FavoriteRole::from_str(value["role"].as_str()?)?,
        text: value["text"].as_str().unwrap_or_default().to_owned(),
        created: value["created"].as_i64().unwrap_or(0),
        favorited: value["favorited"].as_i64().unwrap_or(0),
    })
}

fn favorite_to_json(favorite: &Favorite) -> Value {
    let mut value = json!({
        "server": favorite.server,
        "sessionID": favorite.session_id,
        "messageID": favorite.message_id,
        "role": favorite.role.as_str(),
        "text": favorite.text,
        "created": favorite.created,
        "favorited": favorite.favorited,
    });
    if let Some(anchor) = &favorite.anchor_id {
        value["anchorID"] = json!(anchor);
    }
    value
}

/// Parses the stored `{ messages: [...] }` shape, ignoring malformed entries.
pub fn store_from_json(value: &Value) -> Vec<Favorite> {
    value["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(favorite_from_json)
        .collect()
}

/// Serializes favorites in the stored `{ messages: [...] }` shape.
pub fn store_to_json(messages: &[Favorite]) -> Value {
    json!({
        "messages": messages.iter().map(favorite_to_json).collect::<Vec<_>>(),
    })
}

/// Cuts `text` to at most [`MAX_TEXT`] characters so long answers do not bloat global storage.
pub fn truncate_text(text: &str) -> String {
    if text.chars().count() <= MAX_TEXT {
        return text.to_owned();
    }
    text.chars().take(MAX_TEXT).collect()
}

pub fn has_favorite(
    messages: &[Favorite],
    server: &str,
    session_id: &str,
    message_id: &str,
) -> bool {
    messages
        .iter()
        .any(|m| m.server == server && m.session_id == session_id && m.message_id == message_id)
}

pub fn add_favorite(messages: &mut Vec<Favorite>, favorite: Favorite) {
    if !has_favorite(
        messages,
        &favorite.server,
        &favorite.session_id,
        &favorite.message_id,
    ) {
        messages.push(Favorite {
            text: truncate_text(&favorite.text),
            ..favorite
        });
    }
}

pub fn remove_favorite(
    messages: &mut Vec<Favorite>,
    server: &str,
    session_id: &str,
    message_id: &str,
) -> bool {
    let before = messages.len();
    messages.retain(|m| {
        !(m.server == server && m.session_id == session_id && m.message_id == message_id)
    });
    messages.len() != before
}

/// Drops every favorite of the deleted `sessions` on `server`, including assistant answers.
pub fn forget_session_favorites(
    messages: &mut Vec<Favorite>,
    server: &str,
    sessions: &[String],
) -> bool {
    let before = messages.len();
    messages
        .retain(|m| m.server != server || !sessions.iter().any(|session| session == &m.session_id));
    messages.len() != before
}
