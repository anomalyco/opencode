//! Which terminals keep an attachment, as Desktop's `gui-plugins/src/terminal/surface-machine.ts`
//! (`Surface`): a terminal mounts once it shows and stays mounted, so switching tabs keeps its
//! screen. One whose socket ended stays to say why while it shows and leaves once it doesn't, so
//! showing it again mounts a new attachment; one that ended under an older server connection
//! (before a restart) mounts again once the newer connection lists it. On web the socket alone
//! can drop while the event stream stays healthy. Give the visible pane three attempts to recover.
//!
//! The grid the pane last asked for, and a press selecting text, are explicit too.

use std::time::Duration;

use rune::machine::Effects;
use terminal::MouseBtn;

/// A terminal's attachment. `connection` counts the server's connections when it mounted
/// (`sessionConnection`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mount {
    Live { connection: u32 },
    Backoff { connection: u32, attempt: u8, due: Duration },
    Retrying { connection: u32, attempt: u8 },
    /// Opening a socket is not enough to reset the budget: it may immediately drop again.
    Settling { connection: u32, attempt: u8, due: Duration },
    /// The socket ended while the terminal showed; its last screen stays under the reason.
    Failed { connection: u32 },
    /// Not attached: showing it mounts a new attachment.
    Unmounted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MountEvent {
    /// Where the terminal is now: whether its pane shows it, and the server's connection.
    Sync { shown: bool, connection: u32 },
    /// The attachment's socket ended (`surface.failed`).
    Failed { shown: bool, connection: u32, retryable: bool, now: Duration },
    RetryDue,
    Connected { now: Duration },
    Stable,
    /// Cold background server-backed PTY exceeded LRU and idle thresholds; release local session.
    IdleDetach,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MountEffect {
    /// Attach again: a new snapshot and socket.
    Mount,
    /// Release the local attachment and worker thread while keeping tab metadata.
    Detach,
}

impl Mount {
    pub fn deadline(self) -> Option<f64> {
        match self {
            Self::Backoff { due, .. } | Self::Settling { due, .. } => Some(due.as_secs_f64()),
            _ => None,
        }
    }

    pub fn step(&mut self, event: MountEvent) -> Effects<MountEffect> {
        use Mount::*;
        let (next, effects) = match (*self, event) {
            (Live { connection: was } | Retrying { connection: was, .. } | Settling { connection: was, .. },
                MountEvent::Failed { shown: true, connection, .. }) if connection > was => {
                (Live { connection }, Effects::one(MountEffect::Mount))
            }
            (Live { connection } | Retrying { connection, .. } | Settling { connection, .. },
                MountEvent::Failed { shown: true, retryable, now, .. }) => {
                let attempts = match *self {
                    Retrying { attempt, .. } | Settling { attempt, .. } => attempt,
                    _ => 0,
                };
                if retryable && attempts < 3 {
                    let due = now + Duration::from_secs(1 << attempts);
                    (Backoff { connection, attempt: attempts + 1, due }, Effects::none())
                } else {
                    (Failed { connection }, Effects::none())
                }
            }
            (Backoff { connection, attempt, .. }, MountEvent::RetryDue) => {
                (Retrying { connection, attempt }, Effects::one(MountEffect::Mount))
            }
            (Retrying { connection, attempt }, MountEvent::Connected { now }) => {
                (Settling { connection, attempt, due: now + Duration::from_secs(10) }, Effects::none())
            }
            (Settling { connection, .. }, MountEvent::Stable) => (Live { connection }, Effects::none()),
            (Live { .. } | Retrying { .. } | Settling { .. }, MountEvent::Failed { shown: false, .. })
            | (Live { .. }, MountEvent::IdleDetach)
            | (Failed { .. } | Backoff { .. } | Retrying { .. }, MountEvent::Sync { shown: false, .. }) => {
                (Unmounted, Effects::one(MountEffect::Detach))
            }
            (Failed { connection: was } | Backoff { connection: was, .. }, MountEvent::Sync { shown: true, connection }) if connection > was => {
                (Live { connection }, Effects::one(MountEffect::Mount))
            }
            (Mount::Unmounted, MountEvent::Sync { shown: true, connection }) => (Mount::Live { connection }, Effects::one(MountEffect::Mount)),
            (same, _) => (same, Effects::none()),
        };
        *self = next;
        effects
    }
}

/// The grid the pane last asked its session for: none until the pane first measures
/// (`pane-machine.ts` `PaneSizing.size`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Fit {
    #[default]
    Unmeasured,
    Fitted { cols: u16, rows: u16, cell_px: (u32, u32) },
}

/// A press on the screen: idle, selecting text, or reporting a mouse drag to the terminal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextDrag {
    #[default]
    Idle,
    /// `anchor` is (column, row from the top of the scrollback), so it stays on its text while
    /// the view scrolls under the drag.
    Selecting { anchor: (u16, u32) },
    /// A Shift+press moving the selection's end.
    Extending,
    /// A terminal-reported mouse button drag (`Phase::Down`..`Phase::Up`); `x_bits`/`y_bits`
    /// store the last local pixel position (`f32::to_bits`) so focus loss can emit a matching
    /// `MouseKind::Release` while preserving `Eq`/`Hash`.
    Reporting { button: MouseBtn, x_bits: u32, y_bits: u32 },
}

impl TextDrag {
    #[inline]
    pub(crate) const fn is_selecting(self) -> bool {
        matches!(self, Self::Selecting { .. } | Self::Extending)
    }

    #[inline]
    pub(crate) const fn reporting_button(self) -> Option<MouseBtn> {
        match self {
            Self::Reporting { button, .. } => Some(button),
            _ => None,
        }
    }
}

/// A held drag at or past the text's top or bottom edge scrolling the terminal: `dir` -1 up, 1
/// down; the next step is due at `due` on the window's clock; `block` keeps an Alt drag a block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EdgeScroll {
    pub dir: i8,
    pub due: f64,
    pub block: bool,
}
