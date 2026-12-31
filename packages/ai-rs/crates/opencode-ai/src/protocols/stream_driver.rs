//! Shared pull-based stream drivers for language-model wire protocols.
//!
//! Centralizes the `stream::unfold` loop, pending-event draining, explicit
//! [`StreamPhase`] transitions, `[DONE]` handling, background SSE draining, and
//! `include_raw` ordering while preserving zero-`Value` fast paths.

use std::collections::VecDeque;

use futures_core::Stream;
use futures_util::StreamExt;
use serde_json::Value;

use crate::error::{AiError, Result};
use crate::schema::events::{EventStream, RawEvent, StreamEvent};
use crate::transport::TimedBodyStream;
use crate::transport::sse::{SseEvent, SseOptions, SseStream};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StreamPhase {
    Reading,
    Done,
}

/// Frame-level protocol state machine driven by [`drive_frames`].
pub(crate) trait StreamMachine: Send + 'static {
    type Frame;

    /// Decode one frame into `out`. On `Err`, the driver clears `out` and ends the stream.
    fn step(
        &mut self,
        frame: Self::Frame,
        include_raw: bool,
        out: &mut VecDeque<StreamEvent>,
    ) -> Result<()>;

    /// Finalize at EOF (or a done sentinel) when not already terminal.
    fn finish(&mut self, out: &mut VecDeque<StreamEvent>) -> Result<()>;

    fn is_terminal(&self) -> bool {
        false
    }

    /// Return `true` for sentinels (e.g. SSE `[DONE]`) that drain and call [`Self::finish`].
    fn is_done_sentinel(&self, _frame: &Self::Frame) -> bool {
        false
    }

    fn on_complete(&mut self) {}
    fn on_error(&mut self) {}
}

/// Drive a [`StreamMachine`] over an arbitrary frame stream.
pub(crate) fn drive_frames<S, M>(
    frames: S,
    machine: M,
    include_raw: bool,
    on_terminal: fn(&mut S),
) -> EventStream
where
    S: Stream<Item = Result<M::Frame>> + Unpin + Send + 'static,
    M: StreamMachine,
{
    struct Driver<S, M> {
        frames: S,
        machine: M,
        pending: VecDeque<StreamEvent>,
        phase: StreamPhase,
        include_raw: bool,
        on_terminal: fn(&mut S),
    }

    impl<S, M: StreamMachine> Driver<S, M> {
        fn fail(&mut self, err: AiError) -> AiError {
            self.pending.clear();
            self.phase = StreamPhase::Done;
            self.machine.on_error();
            err
        }

        fn finalize(&mut self) -> Result<()> {
            self.phase = StreamPhase::Done;
            match self.machine.finish(&mut self.pending) {
                Ok(()) => {
                    self.machine.on_complete();
                    Ok(())
                }
                Err(err) => Err(self.fail(err)),
            }
        }
    }

    let initial = Driver {
        frames,
        machine,
        pending: VecDeque::new(),
        phase: StreamPhase::Reading,
        include_raw,
        on_terminal,
    };

    EventStream::new(futures_util::stream::unfold(initial, |mut st| async move {
        loop {
            if let Some(ev) = st.pending.pop_front() {
                return Some((Ok(ev), st));
            }
            if st.phase == StreamPhase::Done {
                return None;
            }
            let res = match st.frames.next().await {
                Some(Ok(frame)) if st.machine.is_done_sentinel(&frame) => {
                    (st.on_terminal)(&mut st.frames);
                    st.finalize()
                }
                Some(Ok(frame)) => match st.machine.step(frame, st.include_raw, &mut st.pending) {
                    Ok(()) => {
                        if st.machine.is_terminal() {
                            (st.on_terminal)(&mut st.frames);
                            st.phase = StreamPhase::Done;
                            st.machine.on_complete();
                        }
                        Ok(())
                    }
                    Err(err) => Err(st.fail(err)),
                },
                Some(Err(err)) => Err(st.fail(err)),
                None => st.finalize(),
            };
            if let Err(err) = res {
                return Some((Err(err), st));
            }
        }
    }))
}

/// Protocol state machine driven by JSON-encoded SSE `data` payloads.
pub(crate) trait JsonStreamMachine: Send + 'static {
    /// Step one parsed JSON frame; [`StreamEvent::Raw`] is emitted ahead of the returned events on `Ok`.
    fn step_json(&mut self, raw: &Value, raw_str: &str) -> Result<Vec<StreamEvent>>;

    fn invalid_json(&self, raw_str: String, err: serde_json::Error) -> AiError;

    /// Optional zero-`Value` fast path when `include_raw` is `false`.
    /// Return `None` to fall back to parsing `Value` and calling [`Self::step_json`].
    fn try_step_str(
        &mut self,
        _raw_str: &str,
        _out: &mut VecDeque<StreamEvent>,
    ) -> Option<Result<()>> {
        None
    }

    fn finish(&mut self) -> Result<Vec<StreamEvent>> {
        Ok(Vec::new())
    }

    fn is_terminal(&self) -> bool {
        false
    }
}

/// Decode one JSON SSE `data` payload through `machine`, using [`JsonStreamMachine::try_step_str`]
/// when `include_raw` is `false` and pushing [`StreamEvent::Raw`] before decoded events only on `Ok`.
pub(crate) fn step_json_frame<M: JsonStreamMachine>(
    machine: &mut M,
    data: String,
    include_raw: bool,
    out: &mut VecDeque<StreamEvent>,
) -> Result<()> {
    if !include_raw && let Some(res) = machine.try_step_str(&data, out) {
        return res;
    }
    let raw_json: Value = match serde_json::from_str(&data) {
        Ok(value) => value,
        Err(err) => return Err(machine.invalid_json(data, err)),
    };
    let events = machine.step_json(&raw_json, &data)?;
    if include_raw {
        out.push_back(StreamEvent::Raw(RawEvent { data: raw_json }));
    }
    out.extend(events);
    Ok(())
}

/// Drive a [`JsonStreamMachine`] over an SSE response body.
///
/// Only treats `[DONE]` as a sentinel when `options.include_done` is `true`, so named
/// events carrying `[DONE]` (when `allowed_events` is set) still reach the machine.
pub(crate) fn drive_json_sse<M: JsonStreamMachine>(
    body: TimedBodyStream,
    options: SseOptions,
    machine: M,
    include_raw: bool,
) -> EventStream {
    struct Adapter<M> {
        inner: M,
        stop_on_done: bool,
    }

    impl<M: JsonStreamMachine> StreamMachine for Adapter<M> {
        type Frame = SseEvent;

        fn step(
            &mut self,
            frame: SseEvent,
            include_raw: bool,
            out: &mut VecDeque<StreamEvent>,
        ) -> Result<()> {
            step_json_frame(&mut self.inner, frame.data, include_raw, out)
        }

        fn finish(&mut self, out: &mut VecDeque<StreamEvent>) -> Result<()> {
            out.extend(self.inner.finish()?);
            Ok(())
        }

        fn is_terminal(&self) -> bool {
            self.inner.is_terminal()
        }

        fn is_done_sentinel(&self, frame: &SseEvent) -> bool {
            self.stop_on_done && frame.data == "[DONE]"
        }
    }

    let stop_on_done = options.include_done;
    drive_frames(
        SseStream::new(body, options),
        Adapter {
            inner: machine,
            stop_on_done,
        },
        include_raw,
        SseStream::drain_in_background,
    )
}

/// Shared multi-hop continuation and network-drop resume driver for Google streaming protocols.
#[cfg(feature = "google")]
pub(crate) mod resumable {
    use std::collections::VecDeque;
    use std::sync::Arc;

    use futures_util::StreamExt;
    use serde_json::{Map, Value};

    use crate::api::CompiledRequest;
    use crate::client::apply_request_auth;
    use crate::error::{AiError, AiErrorReason, HttpContext, Result};
    use crate::schema::events::{EventStream, StreamEvent};
    use crate::schema::options::TimeoutOptions;
    use crate::schema::request::TextRequest;
    use crate::transport::sse::{SseOptions, SseStream};
    use crate::transport::{BoxFuture, HttpMiddleware, RequestExecutor, TimedBodyStream};

    use super::{JsonStreamMachine, step_json_frame};

    // Matches Google's GenAI SDKs (Python, JS, and Go).
    pub(crate) const MAX_STREAM_RECONNECTS_WITHOUT_PROGRESS: usize = 3;

    pub(crate) enum HopDecision {
        Continue(Map<String, Value>),
        Finish,
    }

    /// A [`JsonStreamMachine`] supporting multi-hop continuation and network-drop resume.
    pub(crate) trait ResumableJsonMachine: JsonStreamMachine {
        const SERIALIZE_ERROR_LABEL: &'static str;

        /// Whether the last non-terminal frame ended the current hop early.
        fn take_hop_complete(&mut self) -> bool {
            false
        }

        /// Decide whether to open another hop. Boundary events pushed to `out`
        /// are drained before any subsequent error is yielded.
        fn end_hop(
            &mut self,
            dropped: Option<AiError>,
            base_body: &Map<String, Value>,
            out: &mut VecDeque<StreamEvent>,
        ) -> Result<HopDecision>;

        fn set_http(&mut self, http: HttpContext);
    }

    pub(crate) struct ResumeContext {
        request: TextRequest,
        compiled: CompiledRequest,
        executor: RequestExecutor,
        timeouts: TimeoutOptions,
        call_middlewares: Vec<Arc<dyn HttpMiddleware>>,
    }

    impl ResumeContext {
        async fn send_next(
            &self,
            body: &Map<String, Value>,
            label: &str,
        ) -> Result<(HttpContext, TimedBodyStream)> {
            let bytes = serde_json::to_vec(body).map_err(|err| {
                AiError::invalid_request(format!("Failed to serialize {label}: {err}"))
            })?;
            let mut next_http = self.compiled.http_request.clone();
            let merged_http = self.request.model.http().merge(&self.request.http);
            next_http.replace_json_body(bytes, merged_http.encoding)?;
            apply_request_auth(&self.request, &merged_http, &mut next_http).await?;
            self.request
                .model
                .auth()
                .apply_custom(&mut next_http, self.request.api_key.as_ref())?;
            let url = next_http.url.clone();
            let resp = self
                .executor
                .execute(next_http, self.timeouts, &self.call_middlewares)
                .await?;
            let http = HttpContext {
                url,
                status: resp.status,
                headers: resp.headers.clone(),
            };
            Ok((http, resp.body))
        }
    }

    enum ResumablePhase {
        Reading,
        Failing(AiError),
        Done,
    }

    /// Execute the initial request and drive a [`ResumableJsonMachine`] across resume hops.
    pub(crate) fn execute_resumable_sse<M, F>(
        request: TextRequest,
        compiled: CompiledRequest,
        executor: RequestExecutor,
        timeouts: TimeoutOptions,
        call_middlewares: Vec<Arc<dyn HttpMiddleware>>,
        make_machine: F,
    ) -> BoxFuture<'static, Result<EventStream>>
    where
        M: ResumableJsonMachine,
        F: FnOnce(String, String, HttpContext) -> M + Send + 'static,
    {
        Box::pin(async move {
            let route = format!(
                "{}/{}",
                request.model.provider(),
                request.model.api().name()
            );
            let url = compiled.http_request.url.clone();
            let resp = executor
                .execute(compiled.http_request.clone(), timeouts, &call_middlewares)
                .await?;
            let http = HttpContext {
                url,
                status: resp.status,
                headers: resp.headers.clone(),
            };
            let machine = make_machine(route, request.model.metadata_key().to_owned(), http);
            let include_raw = request.include_raw;
            let ctx = ResumeContext {
                request,
                compiled,
                executor,
                timeouts,
                call_middlewares,
            };
            Ok(drive_resumable_sse(
                resp.body,
                machine,
                include_raw,
                Some(ctx),
            ))
        })
    }

    /// Drive a [`ResumableJsonMachine`] over an SSE body.
    ///
    /// Shared by `decode_stream` (`resume: None`) and `execute_stream` (`resume: Some(...)`)
    /// so single-response callers and fuzz targets run the production frame-stepping loop.
    pub(crate) fn drive_resumable_sse<M: ResumableJsonMachine>(
        body: TimedBodyStream,
        machine: M,
        include_raw: bool,
        resume: Option<ResumeContext>,
    ) -> EventStream {
        struct Driver<M> {
            sse: SseStream<TimedBodyStream>,
            machine: M,
            pending: VecDeque<StreamEvent>,
            phase: ResumablePhase,
            include_raw: bool,
            resume: Option<ResumeContext>,
        }

        impl<M: ResumableJsonMachine> Driver<M> {
            fn finish(&mut self) {
                match self.machine.finish() {
                    Ok(events) => {
                        self.pending.extend(events);
                        self.phase = ResumablePhase::Done;
                    }
                    Err(err) => self.phase = ResumablePhase::Failing(err),
                }
            }

            async fn advance_hop(&mut self, dropped: Option<AiError>) {
                let Some(ref ctx) = self.resume else {
                    match dropped {
                        Some(err) => self.phase = ResumablePhase::Failing(err),
                        None => self.finish(),
                    }
                    return;
                };
                match self
                    .machine
                    .end_hop(dropped, &ctx.compiled.body, &mut self.pending)
                {
                    Ok(HopDecision::Continue(next_body)) => {
                        match ctx.send_next(&next_body, M::SERIALIZE_ERROR_LABEL).await {
                            Ok((http, next_stream)) => {
                                self.machine.set_http(http);
                                self.sse = SseStream::new(next_stream, SseOptions::default());
                            }
                            Err(err) => self.phase = ResumablePhase::Failing(err),
                        }
                    }
                    Ok(HopDecision::Finish) => self.finish(),
                    Err(err) => self.phase = ResumablePhase::Failing(err),
                }
            }
        }

        let initial = Driver {
            sse: SseStream::new(body, SseOptions::default()),
            machine,
            pending: VecDeque::new(),
            phase: ResumablePhase::Reading,
            include_raw,
            resume,
        };

        EventStream::new(futures_util::stream::unfold(
            initial,
            |mut drv| async move {
                loop {
                    if let Some(ev) = drv.pending.pop_front() {
                        return Some((Ok(ev), drv));
                    }
                    match std::mem::replace(&mut drv.phase, ResumablePhase::Done) {
                        ResumablePhase::Reading => drv.phase = ResumablePhase::Reading,
                        ResumablePhase::Failing(err) => return Some((Err(err), drv)),
                        ResumablePhase::Done => return None,
                    }
                    match drv.sse.next().await {
                        Some(Ok(frame)) => {
                            if let Err(err) = step_json_frame(
                                &mut drv.machine,
                                frame.data,
                                drv.include_raw,
                                &mut drv.pending,
                            ) {
                                drv.pending.clear();
                                drv.phase = ResumablePhase::Done;
                                return Some((Err(err), drv));
                            }
                            if drv.machine.is_terminal() {
                                drv.sse.drain_in_background();
                                drv.phase = ResumablePhase::Done;
                            } else if drv.machine.take_hop_complete() {
                                drv.sse.drain_in_background();
                                drv.advance_hop(None).await;
                            }
                        }
                        Some(Err(err)) if matches!(err.reason(), AiErrorReason::Network { .. }) => {
                            drv.advance_hop(Some(err)).await;
                        }
                        Some(Err(err)) => {
                            drv.phase = ResumablePhase::Done;
                            return Some((Err(err), drv));
                        }
                        None => drv.advance_hop(None).await,
                    }
                }
            },
        ))
    }
}
