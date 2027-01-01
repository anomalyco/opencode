//! The sessions that need the person. Group by Status lists them in its first section. Group by
//! Project lists their projects first, each with them at its top, unless
//! `NavigationSettings::needs_first` is off.

use std::cmp::Ordering;

use rustc_hash::FxHashMap;

use super::{FamilyRequest, FlattenCtx, NavSession, SectionHeading, SectionKind, SessionEntry, Spec, Status, StatusBucket};

/// Group by Status's section of them.
const ID: &str = "status:needs-you";

/// Whether a session in `status` needs the person: it waits on an approval or an answer or,
/// unless `attention_only`, it failed or finished and wasn't looked at yet.
pub(super) fn needed(status: Status, attention_only: bool) -> bool {
    match status {
        Status::Approval | Status::Question => true,
        Status::Failed | Status::Unread => !attention_only,
        Status::Working | Status::Idle => false,
    }
}

/// Takes the sessions that need the person out of `body`. Questions come first, then approvals,
/// then failed and unread, each newest first.
pub(super) fn take(
    body: &mut Vec<usize>,
    flatten: &FlattenCtx<'_>,
    requests: &FxHashMap<usize, FamilyRequest>,
    status_of: &dyn Fn(usize, &NavSession) -> Status,
    attention_only: bool,
) -> Vec<usize> {
    let sessions = &flatten.input.sessions;
    let mut needs = Vec::new();
    body.retain(|&idx| {
        let needed = needed(status_of(idx, &sessions[idx]), attention_only);
        if needed {
            needs.push(idx);
        }
        !needed
    });
    let tier = |k: Status| if k == Status::Question { 0 } else { 1 };
    needs.sort_unstable_by(|&a, &b| match (requests.get(&a), requests.get(&b)) {
        (Some(ra), Some(rb)) => tier(ra.kind)
            .cmp(&tier(rb.kind))
            .then(rb.since.cmp(&ra.since))
            .then_with(|| sessions[a].key.cmp(&sessions[b].key)),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => (flatten.cmp_recent)(&a, &b),
    });
    needs
}

pub(super) fn spec(entries: Vec<SessionEntry>, attention_only: bool) -> Spec {
    let bucket = if attention_only { StatusBucket::NeedsAttention } else { StatusBucket::NeedsYou };
    Spec::sessions(ID, SectionKind::Group, Some(SectionHeading::Status(bucket)), entries)
}
