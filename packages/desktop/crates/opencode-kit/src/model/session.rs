//! Packed [`SessionInfo`] metadata rows and boxed cold/rare sidecar structs.

use std::sync::Arc;

use serde_json::Value;

use super::{
    InternedDir, ModelRef, OptInternedStr, OptParentId, OptTimestamp, SessionMetadata, SharedStr,
};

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

/// Staged revert and non-standard outcome strings boxed out of [`SessionCold`] (`8 B` when `None`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct SessionRare {
    /// The message a staged revert rewinds to (`revert.messageID`): it and everything after it is hidden.
    pub revert: Option<Box<str>>,
    /// Fallback string when [`SessionInfo::outcome`] is [`SessionOutcome::Custom`].
    pub custom_outcome: Option<Box<str>>,
}

impl SessionRare {
    pub const fn is_empty(&self) -> bool {
        self.revert.is_none() && self.custom_outcome.is_none()
    }

    pub fn pack(revert: Option<Box<str>>, custom_outcome: Option<Box<str>>) -> Option<Box<Self>> {
        if revert.is_none() && custom_outcome.is_none() {
            None
        } else {
            Some(Box::new(Self {
                revert,
                custom_outcome,
            }))
        }
    }
}

/// Rarely populated per-session fields boxed out of [`SessionInfo`] (`8 B` when `None`, `24 B` boxed).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct SessionCold {
    /// When the session was archived (`time.archived`).
    pub archived: OptTimestamp,
    /// The session's `metadata`, which the server copies onto every child it starts.
    pub metadata: SessionMetadata,
    /// Staged revert boundary and non-standard outcome fallback (`8 B` when `None`).
    pub rare: Option<Box<SessionRare>>,
}

impl SessionCold {
    pub const fn is_empty(&self) -> bool {
        self.archived.is_none() && self.metadata.is_empty() && self.rare.is_none()
    }

    pub fn pack(
        revert: Option<Box<str>>,
        custom_outcome: Option<Box<str>>,
        archived: OptTimestamp,
        metadata: SessionMetadata,
    ) -> Option<Box<Self>> {
        let rare = SessionRare::pack(revert, custom_outcome);
        if archived.is_none() && metadata.is_empty() && rare.is_none() {
            None
        } else {
            Some(Box::new(Self {
                archived,
                metadata,
                rare,
            }))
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
    /// When the session last went idle and when someone last viewed it (`time.idle`,
    /// `time.viewed`): unread while it went idle after the last view.
    pub idle: OptTimestamp,
    pub viewed: OptTimestamp,
    /// When its latest run started (`time.busy`).
    pub busy: OptTimestamp,
    /// The session's agent, when it was created (`time.created`), and how its last run ended
    /// (`outcome`: "succeeded", "failed", "interrupted").
    pub agent: OptInternedStr,
    pub created: i64,
    /// Rarely populated fields (`archived`, `metadata`, plus boxed `rare` revert/custom outcome),
    /// boxed out of inline layout.
    pub cold: Option<Box<SessionCold>>,
    pub outcome: SessionOutcome,
    /// Whether a desktop holds the session's browser.
    pub browser: BrowserGrant,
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
        }
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<SessionMetadata>() == 8);
    assert!(size_of::<SessionRare>() == 32);
    assert!(size_of::<SessionCold>() == 24);
    assert!(size_of::<SessionInfo>() == 136);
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
    /// When it was last active: `time.updated`, else `time.created` (`updated ?? created`).
    pub fn active_ms(&self) -> i64 {
        if self.updated > 0 {
            self.updated
        } else {
            self.created
        }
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
    pub fn metadata(&self) -> &SessionMetadata {
        self.cold
            .as_deref()
            .map_or(&SessionMetadata::EMPTY, |c| &c.metadata)
    }

    #[inline]
    pub fn cold(&self) -> Option<&SessionCold> {
        self.cold.as_deref()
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

    pub fn set_metadata(&mut self, metadata: SessionMetadata) {
        if !metadata.is_empty() {
            self.cold.get_or_insert_with(Default::default).metadata = metadata;
        } else if let Some(cold) = self.cold.as_deref_mut() {
            cold.metadata = SessionMetadata::EMPTY;
            if cold.is_empty() {
                self.cold = None;
            }
        }
    }
}
