//! Queued generation lifecycle facade re-exporting canonical polling primitives from [`crate::media::job`].
//!
//! Mirrors `packages/ai/src/generation.ts`.

use std::pin::Pin;
use std::sync::Arc;

use futures_core::Stream;

use crate::error::Result;
use crate::media::job::{BoxCancelFn, StartedJob, poll_stream_with_clock, poll_wait_with_clock};
use crate::transport::BoxFuture;

pub use crate::media::job::{
    AwaitOptions, Clock, Job, JobOptions, JobProgress, JobStatus, PollOptions, ProgressEvent,
};

/// Alias for [`Job`] matching `packages/ai/src/generation.ts`.
pub type GenerationJob = Job;

/// Alias for [`JobStatus`] matching `packages/ai/src/generation.ts`.
pub type GenerationStatus = JobStatus;

/// Route-owned operations for one submitted generation, closed over its job ID and transport.
pub struct GenerationRoute<R> {
    status_fn: Arc<dyn Fn() -> BoxFuture<'static, Result<GenerationStatus>> + Send + Sync>,
    result_fn: Arc<dyn Fn() -> BoxFuture<'static, Result<R>> + Send + Sync>,
    cancel_fn: Option<Arc<dyn Fn() -> BoxFuture<'static, Result<()>> + Send + Sync>>,
}

impl<R> GenerationRoute<R> {
    pub fn new(
        status_fn: impl Fn() -> BoxFuture<'static, Result<GenerationStatus>> + Send + Sync + 'static,
        result_fn: impl Fn() -> BoxFuture<'static, Result<R>> + Send + Sync + 'static,
        cancel_fn: Option<Arc<dyn Fn() -> BoxFuture<'static, Result<()>> + Send + Sync>>,
    ) -> Self {
        Self {
            status_fn: Arc::new(status_fn),
            result_fn: Arc::new(result_fn),
            cancel_fn,
        }
    }

    pub fn status(&self) -> BoxFuture<'static, Result<GenerationStatus>> {
        (self.status_fn)()
    }

    pub fn result(&self) -> BoxFuture<'static, Result<R>> {
        (self.result_fn)()
    }

    pub fn cancel(&self) -> Option<BoxFuture<'static, Result<()>>> {
        self.cancel_fn.as_ref().map(|f| f())
    }
}

/// A generation `start` just submitted: its job ID, initial status, and route operations.
pub struct StartedGeneration<R> {
    pub id: String,
    pub status: GenerationStatus,
    pub route: GenerationRoute<R>,
}

/// Poll a started generation until it reaches a terminal status, then fetch its result.
pub async fn wait<R: Send + 'static>(
    started: StartedGeneration<R>,
    poll: PollOptions,
    clock: &Arc<dyn Clock>,
) -> Result<R> {
    let route = started.route;
    let cancel: Option<BoxCancelFn> = route
        .cancel_fn
        .clone()
        .map(|cancel_fn| Box::new(move || cancel_fn()) as BoxCancelFn);
    poll_wait_with_clock(
        StartedJob {
            id: started.id,
            status: started.status,
        },
        poll,
        clock,
        || route.status(),
        || route.result(),
        cancel,
    )
    .await
}

/// Stream progress observations of a started generation, then expand its finished result into events.
pub fn result_events<R, E, F, M>(
    started: StartedGeneration<R>,
    map_progress: M,
    expand: F,
    poll: PollOptions,
    clock: Arc<dyn Clock>,
) -> Pin<Box<dyn Stream<Item = Result<E>> + Send>>
where
    R: Send + 'static,
    E: Send + 'static,
    F: FnOnce(R) -> Vec<E> + Send + 'static,
    M: Fn(ProgressEvent) -> E + Send + Sync + 'static,
{
    let status_route = started.route.status_fn;
    let result_route = started.route.result_fn;
    let cancel: Option<BoxCancelFn> = started
        .route
        .cancel_fn
        .map(|cancel_fn| Box::new(move || cancel_fn()) as BoxCancelFn);
    poll_stream_with_clock(
        StartedJob {
            id: started.id,
            status: started.status,
        },
        poll,
        clock,
        map_progress,
        expand,
        move || status_route(),
        move || result_route(),
        cancel,
    )
}
