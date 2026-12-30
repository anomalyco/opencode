//! Mentions as badges: one calm neutral whisper chip + kind glyph per `@` mention, in the
//! composer (Rune's `Mark::Pill` atoms) and in a sent prompt's bubble (static pills over its
//! text, with the leading `@` replaced by the kind glyph).

use std::borrow::Cow;
use std::ops::Range;

use opencode_kit::mention::{self, MentionKind, UserMention};
use opencode_kit::model::{SessionInfo, SharedStr};
use rune::Tx;

use crate::{MentionsHost, title_of};

pub use opencode_kit::mention::{
    mention_bubble as bubble, mention_kind_for as kind_for, mention_kind_of as kind_of,
};

/// The mentions of a prompt sent from the composer, over its trimmed text (what a pending
/// steer shows until the server's copy replaces it).
#[inline]
pub fn echo<S: AsRef<str>>(text: &str, pills: &[(Range<usize>, S)]) -> Vec<UserMention> {
    let (lead, _, inside) = super::wire::inside_trimmed(text, pills);
    echo_resolved(text, lead, &mut inside.map(|(r, s)| (r.clone(), s.as_ref())), &|_: &str| None)
}

pub(crate) fn attached_kind(mime: &str) -> Option<MentionKind> {
    if mime == opencode_kit::prompt::DIRECTORY_MIME {
        Some(MentionKind::Directory)
    } else if mime.starts_with("image/") {
        Some(MentionKind::Image)
    } else {
        None
    }
}

/// Like [`echo`], resolving `attachment:<key>` pills whose mime is `image/*` via `is_image`.
#[inline]
pub fn echo_with<S: AsRef<str>>(
    text: &str,
    pills: &[(Range<usize>, S)],
    is_image: impl Fn(&str) -> bool,
) -> Vec<UserMention> {
    let (lead, _, inside) = super::wire::inside_trimmed(text, pills);
    echo_resolved(
        text,
        lead,
        &mut inside.map(|(r, s)| (r.clone(), s.as_ref())),
        &|id: &str| is_image(id).then_some(MentionKind::Image),
    )
}

#[inline(never)]
fn echo_resolved(
    text: &str,
    lead: usize,
    pills: &mut super::wire::PillIter<'_>,
    resolve: &dyn Fn(&str) -> Option<MentionKind>,
) -> Vec<UserMention> {
    pills
        .filter_map(|(r, id)| {
            let mut kind = kind_for(id, &text[r.clone()])?;
            if let Some(att_id) = id.strip_prefix("attachment:")
                && let Some(resolved) = resolve(att_id)
            {
                kind = resolved;
            }
            Some(UserMention { range: r.start - lead..r.end - lead, kind })
        })
        .collect()
}

/// A session's title for a mention of it: a loaded session's, or one the `@` search found.
pub fn mention_title(host: &dyn MentionsHost, id: &str) -> Option<String> {
    let server = host.server_key();
    host.session_info(id).or_else(|| host.mentions().found_session(&server, id)).map(title_of)
}

/// Records the composer's mentions for the prompt about to leave as message `id`, over the
/// text as typed (`Wire::display`), as its pending steer shows it.
pub fn echo_mentions(host: &dyn MentionsHost, id: &str) {
    let composer = host.composer();
    let pills: Vec<_> = composer.pills().collect();
    let attached = if pills.iter().any(|(_, pid)| pid.starts_with("attachment:")) {
        host.mention_attachments()
    } else {
        Vec::new()
    };
    let (lead, _, inside) = super::wire::inside_trimmed(&composer.text, &pills);
    let marks = echo_resolved(&composer.text, lead, &mut inside.map(|(r, s)| (r.clone(), *s)), &|att_id: &str| {
        attached.iter().find(|a| a.id == att_id).and_then(|a| attached_kind(&a.mime))
    });
    mention::set_user_mentions(id, marks);
}

/// Records `Wire::marks` for message `id`, whose echo shows `Wire::text` (session pills as
/// `@session:` tokens, so the bubble draws them as the server's copy will).
pub fn echo_wire_mentions(id: &str, marks: Vec<UserMention>) {
    mention::set_user_mentions(id, marks);
}

/// Opens the session a prompt's badge mentions. One the session list hasn't loaded gets a
/// placeholder in the open session's project, then its real info.
pub fn open_mentioned(host: &mut dyn MentionsHost, id: &str, tx: &mut Tx) {
    if host.session_info(id).is_none() {
        let server = host.server_key();
        let found = host.mentions().found_session(&server, id).cloned();
        let from = host.active_session_id().and_then(|open| host.session_info(open)).cloned().unwrap_or_default();
        host.push_session_info(found.unwrap_or(SessionInfo {
            id: SharedStr::new(id),
            project: from.project,
            directory: from.directory,
            ..Default::default()
        }));
        host.fetch_session_info(id);
    }
    host.open_session(id, tx);
}

/// Message `id`'s rendered bubble text, borrowing `body` when it holds no mentions or session IDs.
pub fn bubble_text<'a>(host: &dyn MentionsHost, id: &str, body: &'a str) -> Cow<'a, str> {
    if !body.contains('@') && !body.contains("ses_") {
        return Cow::Borrowed(body);
    }
    Cow::Owned(bubble(body, &mention::user_mentions(id), |sid| mention_title(host, sid)).0)
}
