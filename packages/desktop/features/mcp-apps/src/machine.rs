//! Explicit state machines for MCP App document loading, embedded Chromium tab attachment, and
//! inline vs. side-panel placement.

use rune::time::Instant;

use super::protocol::{MCP_APP_INITIAL_HEIGHT, McpAppDocument};

/// Where an MCP App view is currently displayed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    Inline,
    SidePanel,
}

/// Progress of the page inside an attached tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PagePhase {
    /// The view has not finished its `ui/initialize` handshake.
    Loading,
    /// The view has its tool result; `quiet_since` is when it last changed height.
    Running { quiet_since: Instant },
}

/// Lifecycle of the embedded `browser-pane` tab backing a ready MCP App document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TabPhase {
    Spawning,
    Attached {
        tab_id: u64,
        last_loading: bool,
        last_load_error: Option<String>,
        page: PagePhase,
    },
}

impl TabPhase {
    pub fn tab_id(&self) -> Option<u64> {
        match self {
            Self::Attached { tab_id, .. } => Some(*tab_id),
            Self::Spawning => None,
        }
    }
}

pub enum TabEvent {
    Attach(u64),
    Detach(u64),
    SnapshotSynced { loading: bool, load_error: Option<String> },
    Initialized(Instant),
    Resized(Instant),
}

/// Advances [`TabPhase`], returning a replaced or detached `tab_id` when one changed.
pub fn step_tab(phase: &mut TabPhase, event: TabEvent) -> Option<u64> {
    match event {
        TabEvent::Attach(tab_id) => {
            let old = phase.tab_id();
            *phase = TabPhase::Attached {
                tab_id,
                last_loading: true,
                last_load_error: None,
                page: PagePhase::Loading,
            };
            old
        }
        TabEvent::Detach(closed) => {
            if phase.tab_id() == Some(closed) {
                *phase = TabPhase::Spawning;
                Some(closed)
            } else {
                None
            }
        }
        TabEvent::SnapshotSynced { loading, load_error } => {
            if let TabPhase::Attached {
                last_loading,
                last_load_error,
                ..
            } = phase
            {
                *last_loading = loading;
                *last_load_error = load_error;
            }
            None
        }
        TabEvent::Initialized(at) => {
            if let TabPhase::Attached { page, .. } = phase {
                *page = PagePhase::Running { quiet_since: at };
            }
            None
        }
        TabEvent::Resized(at) => {
            if let TabPhase::Attached {
                page: PagePhase::Running { quiet_since },
                ..
            } = phase
            {
                *quiet_since = at;
            }
            None
        }
    }
}

/// Host context last pushed to a ready view so redundant notifications are skipped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SentContext {
    pub dark: bool,
    pub bg_hex: String,
    pub locale: &'static str,
}

/// Runtime data carried strictly while a view's document has loaded.
pub struct ReadyView {
    pub document: McpAppDocument,
    pub token: String,
    pub url: String,
    pub tab: TabPhase,
    pub height: f32,
    pub sent_context: SentContext,
}

/// Loading lifecycle matching `packages/session-ui/src/tools/mcp-app-machine.ts`.
pub enum ViewPhase {
    Loading { attempt: u64 },
    Ready(Box<ReadyView>),
    Failed { attempt: u64, message: String },
}

pub enum ViewEvent {
    Loaded { attempt: u64, ready: Box<ReadyView> },
    Failed { attempt: u64, message: String },
    Retried,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewEffect {
    None,
    Load { attempt: u64 },
}

pub fn initial_phase() -> (ViewPhase, ViewEffect) {
    (ViewPhase::Loading { attempt: 1 }, ViewEffect::Load { attempt: 1 })
}

pub fn new_ready(
    document: McpAppDocument,
    token: String,
    url: String,
    sent_context: SentContext,
) -> Box<ReadyView> {
    Box::new(ReadyView {
        document,
        token,
        url,
        tab: TabPhase::Spawning,
        height: MCP_APP_INITIAL_HEIGHT,
        sent_context,
    })
}

pub fn step_view(phase: &mut ViewPhase, event: ViewEvent) -> ViewEffect {
    match event {
        ViewEvent::Retried => {
            let ViewPhase::Failed { attempt, .. } = *phase else {
                return ViewEffect::None;
            };
            let next = attempt.saturating_add(1);
            *phase = ViewPhase::Loading { attempt: next };
            ViewEffect::Load { attempt: next }
        }
        ViewEvent::Loaded { attempt, ready } => {
            if matches!(*phase, ViewPhase::Loading { attempt: cur } if cur == attempt) {
                *phase = ViewPhase::Ready(ready);
            }
            ViewEffect::None
        }
        ViewEvent::Failed { attempt, message } => {
            if matches!(*phase, ViewPhase::Loading { attempt: cur } if cur == attempt) {
                *phase = ViewPhase::Failed { attempt, message };
            }
            ViewEffect::None
        }
    }
}