//! Non-generic host snapshot and borrowed cache-key types for [`super`].

use std::hash::{Hash, Hasher};

use opencode_kit::model::{self, Inbox, NoticeKind, Transcript};

use super::super::span::{Inputs, MsgIx};

/// What every span reads besides its messages (owned, stored in the session cache).
pub(in crate::timeline) struct Global {
    extras: u64,
    pub(in crate::timeline) revert: Option<String>,
    /// The device scale the rows were spaced at (`rhythm::prose_insets`): a projection filled
    /// before a window's first view spaced them at 1, so the view that knows the scale respaces.
    scale: u32,
    /// Bit-packed `Detail` (21 bits: 7 × 3) + 6 boolean projection flags (`turn_diffs`,
    /// `full_codemode`, `flatten_code_mode`, `timeline_tiles`, `fold_user`, `sources`).
    detail_flags: u32,
}

/// Borrowed view of [`Global`] compared on the hot session-cache lookup without allocating.
#[derive(Clone, Copy)]
pub(super) struct GlobalRef<'a> {
    extras: u64,
    revert: Option<&'a str>,
    scale: u32,
    detail_flags: u32,
}

impl Global {
    #[inline]
    pub(super) fn matches(&self, other: &GlobalRef<'_>) -> bool {
        self.extras == other.extras
            && self.revert.as_deref() == other.revert
            && self.scale == other.scale
            && self.detail_flags == other.detail_flags
    }
}

impl GlobalRef<'_> {
    pub(super) fn into_owned(self) -> Global {
        Global {
            extras: self.extras,
            revert: self.revert.map(str::to_owned),
            scale: self.scale,
            detail_flags: self.detail_flags,
        }
    }
}

/// What only the newest span reads: whether the turn runs or was stopped, its tail, and what
/// waits to send (owned, stored in the session cache).
pub(in crate::timeline) struct Tail {
    pub(in crate::timeline) queued: Option<String>,
    inbox: u64,
    actions: Option<MsgIx>,
    /// Bit 0 = `older`, bit 1 = `busy`, bits 2..=9 = newest-span status flags.
    flags: u16,
}

/// Borrowed view of [`Tail`] compared on the hot session-cache lookup without allocating.
#[derive(Clone, Copy)]
pub(super) struct TailRef<'a> {
    queued: Option<&'a str>,
    inbox: u64,
    actions: Option<MsgIx>,
    flags: u16,
}

impl Tail {
    const OLDER: u16 = 1 << 0;
    const BUSY: u16 = 1 << 1;

    #[inline]
    pub(super) const fn is_older(&self) -> bool { (self.flags & Self::OLDER) != 0 }

    #[inline]
    pub(super) const fn is_busy(&self) -> bool { (self.flags & Self::BUSY) != 0 }

    #[inline]
    pub(super) fn matches(&self, other: &TailRef<'_>) -> bool {
        self.queued.as_deref() == other.queued
            && self.inbox == other.inbox
            && self.actions == other.actions
            && self.flags == other.flags
    }

    #[inline]
    pub(super) fn matches_shifted(&self, other: &TailRef<'_>, by: usize, ignore_older: bool) -> bool {
        let mask = if ignore_older { !Self::OLDER } else { u16::MAX };
        let actions_ok = match self.actions.map(|a| a.get().checked_add(by).and_then(MsgIx::new)) {
            None => other.actions.is_none(),
            Some(Some(shifted)) => other.actions == Some(shifted),
            Some(None) => false,
        };
        self.queued.as_deref() == other.queued
            && self.inbox == other.inbox
            && actions_ok
            && (self.flags & mask) == (other.flags & mask)
    }

    pub(super) fn sync_from(&mut self, other: TailRef<'_>) {
        super::super::lru::sync_opt_str(&mut self.queued, other.queued);
        self.inbox = other.inbox;
        self.actions = other.actions;
        self.flags = other.flags;
    }
}

impl TailRef<'_> {
    #[inline]
    pub(super) const fn is_older(self) -> bool { (self.flags & Tail::OLDER) != 0 }

    #[inline]
    pub(super) const fn is_busy(self) -> bool { (self.flags & Tail::BUSY) != 0 }

    pub(super) fn into_owned(self) -> Tail {
        Tail {
            queued: self.queued.map(str::to_owned),
            inbox: self.inbox,
            actions: self.actions,
            flags: self.flags,
        }
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<Global>() <= 40);
    assert!(std::mem::size_of::<Tail>() <= 40);
};

const _: () = {
    assert!(crate::detail::Category::ALL.len() <= 7);
    assert!(std::mem::size_of::<crate::detail::Detail>() == 14);
};

/// Stack-allocated, type-erased host snapshot passed into non-generic projection helpers.
pub(in crate::timeline) struct ProjectHost<'a> {
    pub(in crate::timeline) source_id: u64,
    pub(in crate::timeline) version: Option<u64>,
    pub(in crate::timeline) stopped: bool,
    pub(in crate::timeline) sources_enabled: bool,
    pub(in crate::timeline) has_host_waiting: bool,
    pub(in crate::timeline) inbox: Option<&'a Inbox>,
    pub(in crate::timeline) changed_from: &'a dyn Fn(u64) -> Option<usize>,
}

#[inline]
pub(super) fn needs_host_waiting(inp: &Inputs<'_>) -> bool {
    inp.actions.is_some()
        && inp.pending.is_empty()
        && inp.queued.is_none()
        && !inp.executing()
}

impl<'a> ProjectHost<'a> {
    #[inline(never)]
    pub(in crate::timeline) fn for_span(
        s: &'a dyn super::ops::ProjectionOps,
        t: &Transcript,
        inp: &Inputs<'_>,
        last: bool,
        changed_from: &'a dyn Fn(u64) -> Option<usize>,
    ) -> Self {
        let sid = &t.session;
        let has_host_waiting = last
            && needs_host_waiting(inp)
            && (s.has_session_waiting(sid) || s.has_working_label(sid));
        let inbox = (last && inp.revert.is_none())
            .then(|| s.inbox_for(sid))
            .flatten();
        Self {
            source_id: s.transcript_source_id(),
            version: s.transcript_version(sid),
            stopped: s.is_session_stopped(sid),
            sources_enabled: s.sources_enabled(),
            has_host_waiting,
            inbox,
            changed_from,
        }
    }
}

pub(super) fn global_of<'a>(inp: &Inputs<'a>, fold_user: bool, sources: bool) -> GlobalRef<'a> {
    GlobalRef {
        extras: model::prompt_extras_generation(),
        revert: inp.revert,
        scale: crate::scroller::device_scale().to_bits(),
        detail_flags: pack_detail_flags(inp.detail, inp, fold_user, sources),
    }
}

fn pack_detail_flags(detail: crate::detail::Detail, inp: &Inputs<'_>, fold_user: bool, sources: bool) -> u32 {
    let mut bits = 0u32;
    for (i, act) in detail.0.iter().enumerate() {
        let p = match act.placement {
            crate::detail::Placement::Separate => 0u32,
            crate::detail::Placement::Grouped => 1u32,
            crate::detail::Placement::Hidden => 2u32,
        };
        bits |= (p | (u32::from(act.expanded) << 2)) << (i * 3);
    }
    bits | (u32::from(inp.turn_diffs()) << 21)
        | (u32::from(inp.full_codemode()) << 22)
        | (u32::from(inp.flatten_code_mode()) << 23)
        | (u32::from(inp.timeline_tiles()) << 24)
        | (u32::from(fold_user) << 25)
        | (u32::from(sources) << 26)
}

#[inline(never)]
pub(super) fn tail_of<'a>(
    t: &Transcript,
    inp: &Inputs<'a>,
    has_working_label: bool,
    has_session_waiting: bool,
    inbox: Option<&Inbox>,
) -> TailRef<'a> {
    let flags = u16::from(inp.older())
        | (u16::from(inp.busy()) << 1)
        | (u16::from(inp.stopped()) << 2)
        | (u16::from(inp.executing()) << 3)
        | (u16::from(inp.turn_busy()) << 4)
        | (u16::from(!inp.pending.is_empty()) << 5)
        | (u16::from(has_working_label) << 6)
        | (u16::from(has_session_waiting) << 7)
        | (u16::from(inp.hint_footer.is_some()) << 8);
    TailRef { queued: inp.queued, inbox: inbox_hash(inbox, t, inp.shown()), actions: inp.actions, flags }
}

#[inline(never)]
fn inbox_hash(inbox: Option<&Inbox>, t: &Transcript, shown: usize) -> u64 {
    let mut h = super::hasher();
    if let Some(i) = inbox {
        for item in &i.items {
            (&item.id, &item.text, std::mem::discriminant(&item.delivery), item.files.len()).hash(&mut h);
        }
        i.compaction.hash(&mut h);
        for n in i.waiting_notices().filter(|n| !super::super::echoes_user_shell_in(t, shown, n)) {
            (&n.id, matches!(n.kind, NoticeKind::Job { .. })).hash(&mut h);
        }
    }
    h.finish()
}
