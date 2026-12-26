//! Restores `@mention` and session-token pills from a user message's raw body.

use std::ops::Range;

use opencode_kit::mention::{self, MentionKind};
use opencode_kit::model;

pub(super) fn restore_pills(
    id: &str,
    body: &str,
    mention_title: impl Fn(&str) -> Option<String>,
    resolve_skill_id: impl Fn(&str) -> Option<String>,
) -> (String, Vec<(Range<usize>, String)>) {
    enum SpanKind<'b> {
        Recorded(MentionKind),
        Session(&'b str),
    }
    let mentions = mention::user_mentions(id);
    let attachments = model::user_file_mentions(id);
    let mut marks: Vec<(Range<usize>, SpanKind<'_>)> = session_view::user_parts::recorded_mentions(body, &mentions)
        .map(|m| (m.range.clone(), SpanKind::Recorded(m.kind.clone())))
        .collect();
    marks.extend(mention::session_tokens(body).into_iter().map(|(r, sid)| (r, SpanKind::Session(sid))));
    marks.sort_by_key(|(r, _)| r.start);
    let mut out = String::with_capacity(body.len());
    let mut pills = Vec::new();
    let mut at = 0;
    for (r, kind) in marks {
        if r.start < at {
            continue;
        }
        out.push_str(&body[at..r.start]);
        let start = out.len();
        let raw = &body[r.clone()];
        let pill_id = match kind {
            SpanKind::Session(sid) => {
                match mention_title(sid) {
                    Some(title) => out.push_str(&format!("@{title}")),
                    None => out.push_str(raw),
                }
                format!("session:{sid}")
            }
            SpanKind::Recorded(mk) => {
                match &mk {
                    MentionKind::Catalog(target) => out.push_str(&format!("@{}", target.name())),
                    _ => out.push_str(raw),
                }
                let val = raw.strip_prefix('@').unwrap_or(raw);
                match mk {
                    MentionKind::Agent => format!("agent:{val}"),
                    MentionKind::Skill => {
                        format!("skill:{}", resolve_skill_id(val).as_deref().unwrap_or(val))
                    }
                    MentionKind::File | MentionKind::Image | MentionKind::Directory => attachments
                        .get(&body[..r.start].encode_utf16().count())
                        .map_or_else(|| format!("file:{val}"), |key| format!("attachment:{key}")),
                    MentionKind::Session => format!("session:{val}"),
                    MentionKind::Catalog(target) => target.key(),
                }
            }
        };
        pills.push((start..out.len(), pill_id));
        at = r.end;
    }
    out.push_str(&body[at..]);
    (out, pills)
}
