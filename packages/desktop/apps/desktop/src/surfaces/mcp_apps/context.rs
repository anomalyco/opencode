//! Composer context chips, prompt-submit attachment, and `ui/message` dispatch for MCP Apps.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use opencode_feature_mcp_apps::state::{self, ActiveModelContext};
use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use opencode_ui::palette::Pal;
use opencode_ui::virtual_key::with_stack_key_parts;
use rune::{El, Tracked, Tx, el, icon};
use rune_theme_opencode::icons as ic;

use crate::attachments::remove_button;
use crate::{App, Route};

fn active_session_scope(app: &App) -> Option<(&ServerKey, &str)> {
    let server = app.checkout.active_untracked();
    let Route::Session { id, .. } = Tracked::untracked(&app.route) else {
        return None;
    };
    Some((server, id.as_str()))
}

/// Removable composer chips for every active MCP App `ui/update-model-context` entry in the
/// active session.
pub fn context_chips(app: &App, palette: &Pal) -> Vec<El> {
    let Some((server, session)) = active_session_scope(app) else {
        return Vec::new();
    };
    state::active_model_contexts(app, server, session)
        .into_iter()
        .map(|entry| render_context_chip(palette, entry))
        .collect()
}

fn render_context_chip(palette: &Pal, entry: ActiveModelContext) -> El {
    let title = t!("rune.mcpApp.title", server = entry.server_name);
    let preview = entry.update.preview_summary();
    let mut card = session_view::composer::attachments::context_card(
        palette,
        &title,
        icon(&ic::LAYOUT_RIGHT, 12.0).color(palette.text),
        "MCP".to_owned(),
    );
    if !preview.is_empty() {
        card = card.help(preview);
    }
    let dismiss_key = entry.view_key.clone();
    let remove = remove_button(palette, &title, 160.0, move |app: &mut App| {
        let _ = state::clear_model_context(app, &dismiss_key);
    });
    with_stack_key_parts(&["mcp-context-", entry.view_key.tab_id.as_str()], |key| {
        el().key(key)
    })
    .hover_group()
    .child(card)
    .child(remove)
}

/// O(1)-when-empty untracked stamp for active MCP App model context chips in the composer.
pub fn context_stamp(app: &App) -> u64 {
    let Some((server, session)) = active_session_scope(app) else {
        return 0;
    };
    if !state::has_active_model_contexts(app, server, session) {
        return 0;
    }
    let mut hasher = DefaultHasher::new();
    (state::model_context_version(app), server.as_str(), session).hash(&mut hasher);
    hasher.finish().max(1)
}

/// Appends active MCP App model context blocks for `session` to outgoing prompt `base_text`.
pub fn append_context_to_prompt(
    app: &App,
    session: Option<&str>,
    base_text: String,
) -> String {
    let Some(session_id) = session else {
        return base_text;
    };
    let server = app.checkout.active_untracked();
    let Some(context_block) =
        state::format_active_model_contexts_for_prompt(app, server, session_id)
    else {
        return base_text;
    };
    if base_text.trim().is_empty() {
        return context_block;
    }
    format!("{base_text}\n\n{context_block}")
}

/// Submits a visible user turn from an MCP App view (`ui/message`) without disturbing the user's
/// in-progress composer draft, quotes, or file attachments.
pub(super) fn submit_message(
    app: &mut App,
    server: &ServerKey,
    session: &str,
    message_text: &str,
    tx: &mut Tx,
) -> Result<(), String> {
    if crate::servers::runtime::active(app) != server {
        return Err("MCP App view is not on the active server".to_owned());
    }
    let is_active_session = matches!(&*app.route, Route::Session { id, .. } if id == session);
    if !is_active_session {
        return Err("MCP App view is not in the active session".to_owned());
    }

    let saved_draft = crate::session::inbox::draft_snapshot::DraftSnapshot::save(
        app,
        Some(session.to_owned()),
        message_text,
    );
    app.send_prompt_from_mcp_app(tx);
    let submitted = app.composer.text.is_empty();
    saved_draft.restore(app);

    if submitted {
        Ok(())
    } else {
        Err("Could not submit message to the active session".to_owned())
    }
}
