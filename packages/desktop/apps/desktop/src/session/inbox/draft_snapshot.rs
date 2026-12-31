//! Saved composer state for prompts sent independently of the user's draft.

use opencode_feature_annotations::line_comments::LineComment;
use opencode_feature_annotations::quote::{Pending, machine};
use opencode_kit::client::PathAttachment;
use opencode_kit::model::Attachment;
use opencode_kit::servers::ServerKey;
use rune::TextEdit;

use crate::App;
use crate::attachments::ContextFile;

struct SavedLineComments {
    server: ServerKey,
    session: String,
    comments: Vec<LineComment>,
}

impl SavedLineComments {
    fn save(app: &App, session: String) -> Option<Self> {
        let server = app.comment_server_for_session(&session);
        let comments = app
            .kernel
            .slots
            .get(&crate::line_comments::LINE_COMMENTS)
            .session_matching(&server, &session, crate::servers::runtime::same_peer_key)?
            .list()
            .to_vec();
        Some(Self { server, session, comments })
    }
}

/// The composer draft, quotes, line comments, and attachments set aside during a separate send.
pub(crate) struct DraftSnapshot {
    composer: TextEdit,
    line_comments: Option<SavedLineComments>,
    pub(super) quotes: Vec<Pending>,
    quote_comment: machine::Comment,
    files: Vec<Attachment>,
    paths: Vec<PathAttachment>,
    context: Vec<ContextFile>,
}

impl DraftSnapshot {
    pub(crate) fn save(app: &mut App, session: Option<String>, replacement_text: &str) -> Self {
        let composer = std::mem::replace(&mut *app.composer, TextEdit::new(replacement_text));
        let line_comments = session.and_then(|session| SavedLineComments::save(app, session));
        let quote_slot = app.kernel.slots.get_mut(&crate::quote::QUOTE);
        Self {
            composer,
            line_comments,
            quotes: std::mem::take(&mut quote_slot.items),
            quote_comment: std::mem::take(&mut quote_slot.comment),
            files: std::mem::take(&mut app.composer_ext.attach.files),
            paths: std::mem::take(&mut app.composer_ext.attach.paths),
            context: std::mem::take(&mut app.composer_ext.attach.context),
        }
    }

    pub(crate) fn restore_line_comments(&mut self, app: &mut App) {
        let Some(saved) = self.line_comments.take() else {
            return;
        };
        let Some(session) = app
            .kernel
            .slots
            .get_mut(&crate::line_comments::LINE_COMMENTS)
            .session_mut_matching(&saved.server, &saved.session, crate::servers::runtime::same_peer_key)
        else {
            return;
        };
        session.replace_list(saved.comments);
    }

    pub(crate) fn restore(mut self, app: &mut App) {
        self.restore_line_comments(app);
        let quote_slot = app.kernel.slots.get_mut(&crate::quote::QUOTE);
        quote_slot.comment = self.quote_comment;
        quote_slot.items = self.quotes;
        *app.composer = self.composer;
        app.composer_ext.attach.files = self.files;
        app.composer_ext.attach.paths = self.paths;
        app.composer_ext.attach.context = self.context;
    }
}
