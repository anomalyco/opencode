//! Visual scenes for saved message favorites (`--scene favorite-before`, `favorite-after`,
//! `favorite-dialog`): the assistant footer's star before and after saving a reply, and the
//! Favorite messages dialog with a prompt and an answer saved.

use opencode_kit::model::{self, Message, Part};
use rune::Tx;

use crate::App;
use crate::favorites::{FavoriteInput, FavoriteRole};
use crate::stories::{scenes, sid};

struct FavoriteMessages {
    user: Option<(String, String, i64)>,
    assistant: Option<(String, Option<String>, String, i64)>,
}

fn fixture_messages(s: &App) -> FavoriteMessages {
    let session = sid(s);
    let mut out = FavoriteMessages { user: None, assistant: None };
    let Some(transcript) = s.transcripts.get(&session) else { return out };
    let mut prompt: Option<(String, String)> = None;
    for message in &transcript.messages {
        match message {
            Message::User { id, text } => {
                prompt = Some((id.clone(), text.as_cow().into_owned()));
                out.user = Some((id.clone(), text.as_cow().into_owned(), model::user_created(id).unwrap_or(0)));
            }
            Message::Assistant(a) => {
                let text = a
                    .parts
                    .iter()
                    .filter_map(|part| match part {
                        Part::Text { text } => Some(text.as_cow()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n");
                if !text.trim().is_empty() {
                    out.assistant = Some((a.id.clone(), prompt.as_ref().map(|(id, _)| id.clone()), text, a.created));
                }
            }
            _ => {}
        }
    }
    out
}

fn seed_assistant_favorite(s: &mut App) {
    let session = sid(s);
    let Some((message_id, anchor_id, text, created)) = fixture_messages(s).assistant else { return };
    s.toggle_message_favorite(
        &session,
        FavoriteInput { message_id, anchor_id, role: FavoriteRole::Assistant, text, created },
    );
}

fn seed_user_favorite(s: &mut App) {
    let session = sid(s);
    let Some((message_id, text, created)) = fixture_messages(s).user else { return };
    s.toggle_message_favorite(
        &session,
        FavoriteInput { message_id, anchor_id: None, role: FavoriteRole::User, text, created },
    );
}

fn favorite_before(s: &mut App) {
    scenes::open_settled(s);
}

fn favorite_after(s: &mut App) {
    scenes::open_settled(s);
    seed_assistant_favorite(s);
}

fn favorite_dialog(s: &mut App) {
    scenes::open_settled(s);
    seed_assistant_favorite(s);
    seed_user_favorite(s);
    let mut tx = Tx::default();
    s.open_favorites_dialog(&mut tx);
}

rune_register::register!(crate::stories::scenes::SCENE_LIST: crate::stories::scenes::Scene = [
    ("favorite-before", favorite_before),
    ("favorite-after", favorite_after),
    ("favorite-dialog", favorite_dialog),
]);
