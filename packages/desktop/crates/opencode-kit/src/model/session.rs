//! Packed [`SessionInfo`] metadata rows and boxed cold/rare sidecar structs.

use std::sync::Arc;

use serde_json::Value;

use super::{InternedDir, ModelRef, OptInternedStr, OptParentId, OptTimestamp, SharedStr};

/// How a session's latest run ended (`outcome`: `"succeeded"`, `"failed"`, `"interrupted"`).
/// Rare non-standard values spill losslessly to [`SessionRare::custom_outcome`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum SessionOutcome {
    #[default]
    None = 0,
    Succeeded = 1,
    Failed = 2,
    Interrupted = 3,
    Custom = 4,
}

impl SessionOutcome {
    pub fn parse(raw: Option<&str>) -> (Self, Option<Box<str>>) {
        match raw {
            None => (Self::None, None),
            Some("succeeded") => (Self::Succeeded, None),
            Some("failed") => (Self::Failed, None),
            Some("interrupted") => (Self::Interrupted, None),
            Some(other) => (Self::Custom, Some(Box::from(other))),
        }
    }

    pub const fn as_known_str(self) -> Option<&'static str> {
        match self {
            Self::Succeeded => Some("succeeded"),
            Self::Failed => Some("failed"),
            Self::Interrupted => Some("interrupted"),
            Self::None | Self::Custom => None,
        }
    }
}

/// Whether the server says a session is muted (`experimental.mute`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SessionMute {
    /// It doesn't say: a server from before mutes, or a row saved on this device.
    #[default]
    Unknown,
    Off,
    /// Until someone unmutes it, or until [`SessionInfo::muted_until`].
    On,
}

/// Staged revert, workspace, fork source, and non-standard outcome strings boxed out of [`SessionCold`] (`8 B` when `None`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct SessionRare {
    /// The message a staged revert rewinds to (`revert.messageID`): it and everything after it is hidden.
    pub revert: Option<Box<str>>,
    /// Fallback string when [`SessionInfo::outcome`] is [`SessionOutcome::Custom`].
    pub custom_outcome: Option<Box<str>>,
    /// Source session ID for a forked root session (`fork.sessionID`), kept distinct from subagent `parent`.
    pub fork_source: OptParentId,
    /// Remote placement, even when the server itself runs locally.
    pub workspace_id: Option<Box<str>>,
    /// When a mute ends by itself (`experimental.mute.until`).
    pub muted_until: OptTimestamp,
}

impl SessionRare {
    pub const fn is_empty(&self) -> bool {
        self.revert.is_none() && self.custom_outcome.is_none() && self.fork_source.is_none() && self.workspace_id.is_none() && self.muted_until.is_none()
    }

    pub fn pack(revert: Option<Box<str>>, custom_outcome: Option<Box<str>>, fork_source: OptParentId) -> Option<Box<Self>> {
        if revert.is_none() && custom_outcome.is_none() && fork_source.is_none() {
            None
        } else {
            Some(Box::new(Self { revert, custom_outcome, fork_source, workspace_id: None, muted_until: OptTimestamp::NONE }))
        }
    }
}

/// Rarely populated per-session fields boxed out of [`SessionInfo`] (`8 B` when `None`, `16 B` boxed).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct SessionCold {
    /// When the session was archived (`time.archived`).
    pub archived: OptTimestamp,
    /// Staged revert boundary, fork source, and non-standard outcome fallback (`8 B` when `None`).
    pub rare: Option<Box<SessionRare>>,
}

impl SessionCold {
    pub const fn is_empty(&self) -> bool {
        self.archived.is_none() && self.rare.is_none()
    }

    pub fn pack(
        revert: Option<Box<str>>,
        custom_outcome: Option<Box<str>>,
        archived: OptTimestamp,
        fork_source: OptParentId,
    ) -> Option<Box<Self>> {
        let rare = SessionRare::pack(revert, custom_outcome, fork_source);
        if archived.is_none() && rare.is_none() {
            None
        } else {
            Some(Box::new(Self { archived, rare }))
        }
    }
}

#[derive(Debug, Default)]
pub struct SessionInfo {
    pub id: SharedStr,
    pub parent: OptParentId,
    pub project: OptInternedStr,
    pub title: Box<str>,
    pub directory: InternedDir,
    pub updated: i64,
    pub model: Option<Arc<ModelRef>>,
    pub cost: f64,
    /// The session's agent and when it was created (`time.created`).
    pub agent: OptInternedStr,
    pub created: i64,
    /// Rarely populated fields (`archived` plus boxed `rare` revert/custom outcome),
    /// boxed out of inline layout.
    pub cold: Option<Box<SessionCold>>,
    /// 1-byte-aligned trailing pack (`3 * 6 B + 1 B + 1 B = 20 B`): when the session last went
    /// idle (`time.idle`), when someone last viewed it (`time.viewed`), when its latest run
    /// started (`time.busy`), how its last run ended (`outcome`), and browser ownership.
    pub idle: OptTimestamp,
    pub viewed: OptTimestamp,
    pub busy: OptTimestamp,
    pub outcome: SessionOutcome,
    /// Whether a desktop holds the session's browser.
    pub browser: BrowserGrant,
    /// The server's mute and "Mark as unread" (`experimental`) as of this read. They land in the
    /// app's own marks (`session::meta::marks`), which later events keep current: ask those.
    pub mute: SessionMute,
    pub marked_unread: bool,
}

impl Clone for SessionInfo {
    fn clone(&self) -> Self {
        Self {
            id: self.id.clone(),
            parent: self.parent.clone(),
            project: self.project.clone(),
            title: self.title.clone(),
            directory: self.directory.share(),
            updated: self.updated,
            model: self.model.clone(),
            cost: self.cost,
            idle: self.idle,
            viewed: self.viewed,
            busy: self.busy,
            agent: self.agent.clone(),
            created: self.created,
            outcome: self.outcome,
            cold: self.cold.clone(),
            browser: self.browser,
            mute: self.mute,
            marked_unread: self.marked_unread,
        }
    }
}

// 64-bit inline layout: 120 B align-8 fields (32 B inline-SSO `id` + 16 B `title` + 9 * 8 B)
// + 22 B align-1 pack (`3 * 6 B` OptTimestamp + `outcome` + `browser` + `mute` + `marked_unread`) = 142 B -> 144 B inline
// with 0 B heap for `<= 30 B` session IDs (vs 136 B inline + 48–64 B heap `Arc<str>` previously;
// 6 B `OptTimestamp` avoids growing inline size to 152 B).
// `SessionRare` is heap-allocated only on sessions with `revert`, `custom_outcome`, `workspace_id`, or `fork_source`
// (+8 B per forked session via interned `OptParentId`; 0 B on ordinary and archived sessions).
#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<SessionRare>() == 64);
    assert!(size_of::<SessionCold>() == 16);
    assert!(size_of::<SessionInfo>() == 144);
};

#[cfg(target_pointer_width = "32")]
const _: () = {
    assert!(size_of::<SessionRare>() == 36);
    assert!(size_of::<SessionCold>() == 12);
    assert!(size_of::<SessionInfo>() <= 112);
};

/// Whether a desktop holds a session's browser: the server writes a grant into the session's
/// `permissions` (`browser` `*` `allow`) while a desktop is attached to it and revokes it when
/// that attachment ends (`packages/plugin-browser/src/connection.ts`; event `session.permissions`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BrowserGrant {
    /// Details this window has not read from the server (a saved row, a placeholder): they say
    /// nothing about a grant (`packages/gui-plugins/src/browser/prompt-gate.ts` `unheld`).
    #[default]
    Unread,
    /// A desktop is attached: this window or another.
    Held,
    /// No desktop is attached.
    Free,
}

impl BrowserGrant {
    /// What a session's `permissions`, as the server sends them, say: it leaves them out of a
    /// session that has none.
    pub fn of(permissions: &Value) -> Self {
        let grant = |rule: &Value| {
            rule["action"] == "browser" && rule["resource"] == "*" && rule["effect"] == "allow"
        };
        if permissions
            .as_array()
            .is_some_and(|rules| rules.iter().any(grant))
        {
            Self::Held
        } else {
            Self::Free
        }
    }
}

impl SessionInfo {
    /// An optimistic session has only its draft directory until the server confirms the ID.
    pub fn is_projectless(&self) -> bool {
        self.project.starts_with("scratch-") || (self.project.is_empty() && crate::path::is_scratch(&self.directory))
    }

    /// When it was last active: `time.idle`, else `time.created` if it never ran. Recency and
    /// sidebar activity use this so metadata updates to `time.updated` do not reorder or age rows.
    pub fn active_ms(&self) -> i64 {
        self.idle.get().unwrap_or(self.created)
    }

    pub fn unread(&self) -> bool {
        self.idle.is_some_and(|i| self.viewed.is_none_or(|v| i > v))
    }

    #[inline]
    pub fn model_ref(&self) -> Option<&ModelRef> {
        self.model.as_deref()
    }

    #[inline]
    pub fn revert(&self) -> Option<&str> {
        self.cold
            .as_deref()
            .and_then(|c| c.rare.as_deref())
            .and_then(|r| r.revert.as_deref())
    }

    #[inline]
    pub fn has_revert(&self) -> bool {
        self.revert().is_some()
    }

    #[inline]
    pub fn archived(&self) -> OptTimestamp {
        self.cold
            .as_deref()
            .map_or(OptTimestamp::NONE, |c| c.archived)
    }

    #[inline]
    pub fn is_archived(&self) -> bool {
        self.archived().is_some()
    }

    #[inline]
    pub fn cold(&self) -> Option<&SessionCold> {
        self.cold.as_deref()
    }

    #[inline]
    pub fn fork_source(&self) -> Option<&str> {
        self.cold.as_deref().and_then(|c| c.rare.as_deref()).and_then(|r| r.fork_source.as_deref())
    }

    #[inline]
    pub fn outcome_str(&self) -> Option<&str> {
        match self.outcome {
            SessionOutcome::Custom => self
                .cold
                .as_deref()
                .and_then(|c| c.rare.as_deref())
                .and_then(|r| r.custom_outcome.as_deref()),
            other => other.as_known_str(),
        }
    }

    fn update_rare(
        &mut self,
        value: Option<Box<str>>,
        slot: impl FnOnce(&mut SessionRare) -> &mut Option<Box<str>>,
    ) {
        if let Some(v) = value {
            let cold = self.cold.get_or_insert_with(Default::default);
            *slot(cold.rare.get_or_insert_with(Default::default)) = Some(v);
        } else if let Some(cold) = self.cold.as_deref_mut() {
            if let Some(rare) = cold.rare.as_deref_mut() {
                *slot(rare) = None;
                if rare.is_empty() {
                    cold.rare = None;
                }
            }
            if cold.is_empty() {
                self.cold = None;
            }
        }
    }

    pub fn set_outcome(&mut self, value: Option<&str>) {
        let (outcome, custom) = SessionOutcome::parse(value);
        self.outcome = outcome;
        self.update_rare(custom, |r| &mut r.custom_outcome);
    }

    pub fn workspace_id(&self) -> Option<&str> {
        self.cold()?.rare.as_ref()?.workspace_id.as_deref()
    }

    pub fn set_workspace_id(&mut self, id: Option<Box<str>>) {
        self.update_rare(id, |r| &mut r.workspace_id);
    }

    /// When the server's mute ends by itself, if it does.
    pub fn muted_until(&self) -> Option<i64> {
        self.cold()?.rare.as_ref()?.muted_until.get()
    }

    /// Fills in a freshly read session's mute.
    pub(super) fn set_mute(&mut self, mute: SessionMute, until: OptTimestamp) {
        self.mute = mute;
        if until.is_some() {
            self.cold.get_or_insert_with(Default::default).rare.get_or_insert_with(Default::default).muted_until = until;
        }
    }

    pub fn set_revert(&mut self, value: Option<String>) {
        self.update_rare(value.map(Box::<str>::from), |r| &mut r.revert);
    }

    pub fn set_archived(&mut self, archived: OptTimestamp) {
        if archived.is_some() {
            self.cold.get_or_insert_with(Default::default).archived = archived;
        } else if let Some(cold) = self.cold.as_deref_mut() {
            cold.archived = OptTimestamp::NONE;
            if cold.is_empty() {
                self.cold = None;
            }
        }
    }
}
