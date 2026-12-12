//! Server-side conversation continuation state over HTTP (e.g. Anthropic message threads).
//!
//! Port of `packages/ai/src/route/transport/continuation.ts`.

#[cfg(any(test, proto_anthropic_messages))]
use std::sync::Arc;
#[cfg(test)]
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Opaque protocol-owned checkpoint persisted across calls in a conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChannelCheckpoint {
    pub protocol: String,
    pub value: Value,
}

/// One in-flight request attempt against a [`Continuation`].
#[cfg(any(test, proto_anthropic_messages))]
pub trait ContinuationAttempt: Send + Sync {
    /// The checkpoint left by the previous accepted response, if any.
    fn checkpoint(&self) -> Option<ChannelCheckpoint>;

    /// Whether the route previously proved this conversation cannot be continued.
    fn disabled(&self) -> bool;

    /// Stage the checkpoint this response leaves; replaces the committed checkpoint only on `complete`.
    fn stage(&self, checkpoint: ChannelCheckpoint);

    /// Stop attempting continuations for this conversation.
    fn disable(&self);

    /// Commit the staged checkpoint once the response has been read to completion.
    /// A newer attempt makes this a no-op.
    fn complete(&self);
}

/// Caller-owned per-conversation continuation state.
///
/// Protocols that support server-side continuation (such as Anthropic message threads) read and
/// update it; protocols that do not ignore it.
pub trait Continuation: Send + Sync {
    /// Start a single request attempt, taking ownership of the committed checkpoint so each
    /// checkpoint is continued at most once.
    #[cfg(any(test, proto_anthropic_messages))]
    fn start(&self) -> Arc<dyn ContinuationAttempt>;
}

#[cfg(test)]
pub use memory::MemoryContinuation;

#[cfg(test)]
mod memory {
    use super::*;

    enum ContinuationState {
        Active {
            generation: u64,
            checkpoint: Option<ChannelCheckpoint>,
            staged: Option<ChannelCheckpoint>,
        },
        Disabled,
    }

    impl Default for ContinuationState {
        fn default() -> Self {
            Self::Active {
                generation: 0,
                checkpoint: None,
                staged: None,
            }
        }
    }

    fn lock_state(state: &Mutex<ContinuationState>) -> MutexGuard<'_, ContinuationState> {
        state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Thread-safe in-memory [`Continuation`] implementing the standard single-use commit semantics.
    #[derive(Default)]
    pub struct MemoryContinuation {
        state: Arc<Mutex<ContinuationState>>,
    }

    impl MemoryContinuation {
        pub fn new() -> Self {
            Self::default()
        }

        /// Inspect the currently committed checkpoint, if any.
        pub fn checkpoint(&self) -> Option<ChannelCheckpoint> {
            match &*lock_state(&self.state) {
                ContinuationState::Active { checkpoint, .. } => checkpoint.clone(),
                ContinuationState::Disabled => None,
            }
        }

        /// Whether continuation has been disabled for this conversation.
        pub fn is_disabled(&self) -> bool {
            matches!(*lock_state(&self.state), ContinuationState::Disabled)
        }
    }

    enum AttemptOutcome {
        Active {
            generation: u64,
            checkpoint: Option<ChannelCheckpoint>,
        },
        Disabled,
    }

    struct MemoryAttempt {
        state: Arc<Mutex<ContinuationState>>,
        outcome: AttemptOutcome,
    }

    impl Continuation for MemoryContinuation {
        fn start(&self) -> Arc<dyn ContinuationAttempt> {
            let mut guard = lock_state(&self.state);
            let outcome = match &mut *guard {
                ContinuationState::Active {
                    generation,
                    checkpoint,
                    staged,
                } => {
                    *generation += 1;
                    *staged = None;
                    AttemptOutcome::Active {
                        generation: *generation,
                        checkpoint: checkpoint.take(),
                    }
                }
                ContinuationState::Disabled => AttemptOutcome::Disabled,
            };
            Arc::new(MemoryAttempt {
                state: self.state.clone(),
                outcome,
            })
        }
    }

    impl ContinuationAttempt for MemoryAttempt {
        fn checkpoint(&self) -> Option<ChannelCheckpoint> {
            match &self.outcome {
                AttemptOutcome::Active { checkpoint, .. } => checkpoint.clone(),
                AttemptOutcome::Disabled => None,
            }
        }

        fn disabled(&self) -> bool {
            matches!(self.outcome, AttemptOutcome::Disabled)
        }

        fn stage(&self, next: ChannelCheckpoint) {
            let AttemptOutcome::Active { generation, .. } = self.outcome else {
                return;
            };
            let mut guard = lock_state(&self.state);
            if let ContinuationState::Active {
                generation: current,
                staged,
                ..
            } = &mut *guard
                && *current == generation
            {
                *staged = Some(next);
            }
        }

        fn disable(&self) {
            *lock_state(&self.state) = ContinuationState::Disabled;
        }

        fn complete(&self) {
            let AttemptOutcome::Active { generation, .. } = self.outcome else {
                return;
            };
            let mut guard = lock_state(&self.state);
            if let ContinuationState::Active {
                generation: current,
                checkpoint,
                staged,
            } = &mut *guard
                && *current == generation
            {
                *checkpoint = staged.take();
            }
        }
    }
}
