use super::{R, W, read_files, write_files, INLINE_MAX};
use crate::mention::{MentionKind, UserMention};
use crate::prompt::PathAttachment;
use crate::quote::PromptComment;

/// What a user message keeps beside its text, from the stores the timeline reads.
pub(super) fn user_extras(w: &mut W, id: &str) {
    write_files(w, &super::super::user_files(id), Some(INLINE_MAX));
    let paths = crate::mention::user_path_attachments(id);
    w.n(paths.len());
    for p in paths.iter() {
        w.s(&p.name);
        w.s(&p.mime);
        w.s(&p.path);
    }
    let comments = crate::quote::user_comments(id);
    w.s(&if comments.is_empty() { String::new() } else { serde_json::to_string(&*comments).unwrap_or_default() });
    let mentions = crate::mention::user_mentions(id);
    w.n(mentions.len());
    for m in mentions.iter() {
        w.n(m.range.start);
        w.n(m.range.end);
        let tag = match &m.kind {
            MentionKind::Agent => 0,
            MentionKind::Skill => 1,
            MentionKind::File => 2,
            MentionKind::Directory => 3,
            MentionKind::Session => 4,
            MentionKind::Image => 5,
            MentionKind::Catalog(target) => {
                w.push(6);
                w.s(&target.key());
                continue;
            }
        };
        w.push(tag);
    }
    w.oi(super::super::user_created(id));
    w.s(super::super::user_agent(id).as_deref().unwrap_or(""));
}

pub(super) fn skip_extras(r: &mut R<'_>, version: u8) -> Option<()> {
    for _ in 0..r.n()? { r.raw()?; r.raw()?; r.raw()?; if r.b()? { r.raw()?; } }
    for _ in 0..r.n()? { r.raw()?; r.raw()?; r.raw()?; }
    r.raw()?;
    for _ in 0..r.n()? { r.n()?; r.n()?; if r.u8()? == 6 { r.raw()?; } }
    r.oi()?;
    if version >= 9 {
        r.raw()?;
    }
    Some(())
}

pub(super) fn read_user_extras(r: &mut R<'_>, id: &str, version: u8) -> Option<()> {
    let files = read_files(r)?;
    if !files.is_empty() {
        super::super::attachment::restore_user_files(id, files);
    }
    let paths = (0..r.n()?).map(|_| Some(PathAttachment { name: r.s()?, mime: r.s()?, path: r.s()?, mentions: Vec::new() })).collect::<Option<Vec<_>>>()?;
    if !paths.is_empty() {
        crate::mention::restore_user_path_attachments(id, paths);
    }
    // Comments are few and rare: their own small JSON.
    let comments = r.s()?;
    if !comments.is_empty() {
        crate::quote::restore_user_comments(id, serde_json::from_str::<Vec<PromptComment>>(&comments).unwrap_or_default());
    }
    let mentions = (0..r.n()?)
        .map(|_| {
            let range = r.n()?..r.n()?;
            let kind = match r.u8()? {
                0 => MentionKind::Agent,
                1 => MentionKind::Skill,
                2 => MentionKind::File,
                3 => MentionKind::Directory,
                4 => MentionKind::Session,
                5 => MentionKind::Image,
                6 => crate::mention::mention_kind_of(&r.s()?)?,
                _ => MentionKind::File,
            };
            Some(UserMention { range, kind })
        })
        .collect::<Option<Vec<_>>>()?;
    if !mentions.is_empty() {
        crate::mention::restore_user_mentions(id, mentions);
    }
    if let Some(at) = r.oi()? {
        super::super::restore_user_created(id, at);
    }
    if version >= 9 {
        let agent = r.s()?;
        if !agent.is_empty() {
            super::super::set_user_agent(id, &agent);
        }
    }
    Some(())
}
