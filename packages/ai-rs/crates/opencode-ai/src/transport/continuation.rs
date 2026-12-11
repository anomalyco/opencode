//! Server-side conversation continuation state over HTTP (e.g. Anthropic message threads).
//!
//! Port of `packages/ai/src/route/transport/continuation.ts`.

use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Opaque protocol-owned checkpoint persisted across calls in a conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChannelCheckpoint {
    pub protocol: String,
    pub value: Value,
}

/// One in-flight request attempt against a [`Continuation`].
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
    fn start(&self) -> Arc<dyn ContinuationAttempt>;
}

#[derive(Default)]
struct MemoryState {
    checkpoint: Option<ChannelCheckpoint>,
    staged: Option<ChannelCheckpoint>,
    generation: u64,
    disabled: bool,
}

/// Thread-safe in-memory [`Continuation`] implementing the standard single-use commit semantics.
#[derive(Default)]
pub struct MemoryContinuation {
    state: Arc<Mutex<MemoryState>>,
}

impl MemoryContinuation {
    pub fn new() -> Self {
        Self::default()
    }

    /// Inspect the currently committed checkpoint, if any.
    pub fn checkpoint(&self) -> Option<ChannelCheckpoint> {
        self.state
            .lock()
            .expect("continuation lock")
            .checkpoint
            .clone()
    }

    /// Whether continuation has been disabled for this conversation.
    pub fn is_disabled(&self) -> bool {
        self.state.lock().expect("continuation lock").disabled
    }
}

struct MemoryAttempt {
    state: Arc<Mutex<MemoryState>>,
    generation: u64,
    checkpoint: Option<ChannelCheckpoint>,
    disabled: bool,
}

impl Continuation for MemoryContinuation {
    fn start(&self) -> Arc<dyn ContinuationAttempt> {
        let mut guard = self.state.lock().expect("continuation lock");
        guard.generation += 1;
        let generation = guard.generation;
        let checkpoint = guard.checkpoint.take();
        guard.staged = None;
        let disabled = guard.disabled;
        Arc::new(MemoryAttempt {
            state: self.state.clone(),
            generation,
            checkpoint,
            disabled,
        })
    }
}

impl ContinuationAttempt for MemoryAttempt {
    fn checkpoint(&self) -> Option<ChannelCheckpoint> {
        self.checkpoint.clone()
    }

    fn disabled(&self) -> bool {
        self.disabled
    }

    fn stage(&self, checkpoint: ChannelCheckpoint) {
        let mut guard = self.state.lock().expect("continuation lock");
        if guard.generation == self.generation {
            guard.staged = Some(checkpoint);
        }
    }

    fn disable(&self) {
        let mut guard = self.state.lock().expect("continuation lock");
        guard.disabled = true;
    }

    fn complete(&self) {
        let mut guard = self.state.lock().expect("continuation lock");
        if guard.generation != self.generation {
            return;
        }
        guard.checkpoint = guard.staged.take();
    }
}
