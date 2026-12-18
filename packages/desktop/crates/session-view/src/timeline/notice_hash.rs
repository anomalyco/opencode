use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use opencode_kit::model::{self, Message, Transcript};

use super::TimelineHost;
use super::group_hash::BaseStamp;
use super::stamp_cache::{self, TimelineRowCtx};

const TAG_NOTICE: u8 = 16;

pub(super) fn notice_at(t: &Transcript, j: u32) -> Option<&model::Notice> {
    match t.messages.get(j as usize) {
        Some(Message::Notice(x)) => Some(x),
        _ => None,
    }
}

pub(super) fn notice_memo_ver<S: TimelineHost>(s: &S, t: &Transcript, ctx: &TimelineRowCtx, base: BaseStamp<'_>, n: &model::Notice, meta: (Option<u32>, Option<u32>, crate::compaction::Run, f32)) -> Option<u64> {
    use model::NoticeKind;
    if s.expanded().get_prefixed("ev-", &n.id).is_some() { return None; }
    let (alongside, from, run, pt) = meta;
    let mut h = DefaultHasher::new();
    (ctx.turn(base), ctx.fold_bounce_bits, n.id.as_str()).hash(&mut h);
    match &n.kind {
        NoticeKind::Idle(_) => 0u8.hash(&mut h),
        NoticeKind::Moved { directory, .. } => (1u8, directory.as_str(), run).hash(&mut h),
        NoticeKind::Agent { .. } | NoticeKind::Model { .. } => {
            let pair = [Some(n), alongside.and_then(|j| notice_at(t, j))];
            let agent = pair.iter().flatten().find_map(|x| match &x.kind { NoticeKind::Agent { agent, .. } => Some(agent.as_str()), _ => None });
            let model = pair.iter().flatten().find_map(|x| match &x.kind { NoticeKind::Model { model, previous } => Some((model.as_ref(), previous.as_deref())), _ => None });
            let model_key = model.map(|(m, own_prev)| {
                let prev = from.and_then(|j| notice_at(t, j)).and_then(|f| match &f.kind { NoticeKind::Model { previous, .. } => previous.as_deref(), _ => None }).or(own_prev);
                let speed = if agent.is_none() && !prev.is_some_and(|x| x.provider == m.provider && x.id == m.id) { prev.and_then(|pr| s.model_speed_switch(m, pr)) } else { None };
                (m, prev, s.model_name(m), speed)
            });
            (2u8, agent, model_key, run).hash(&mut h);
        }
        NoticeKind::Instructions { sources } => (3u8, sources.as_slice(), pt.to_bits()).hash(&mut h),
        NoticeKind::Restart => (4u8, pt.to_bits()).hash(&mut h),
        NoticeKind::Job { id, description, script: None, required, .. } => (5u8, id.as_str(), description.as_str(), *required, pt.to_bits()).hash(&mut h),
        NoticeKind::Text(body) => (6u8, body.as_str(), pt.to_bits()).hash(&mut h),
        NoticeKind::Finished(_) | NoticeKind::Job { script: Some(_), .. } => return None,
    }
    Some(stamp_cache::hash_content_ver(TAG_NOTICE, h.finish()))
}