//! Reuses a ready service and waits for a starting one. Start contenders only if no live process owns the
//! registration.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use opencode_api::transport::Transport;
use opencode_local::registration::{self, Registration};

use crate::contender::{Delays, Pool};
use crate::discover;
use crate::handoff;
use crate::probe::{self, Decision, LocalService, Probe};
use crate::spawn::Contender;
use crate::stop::{self, Poll};
use crate::ts_command::TsCommand;

#[derive(Clone, Copy, Debug)]
pub struct Timing {
    pub poll: Duration,
    pub request: Duration,
    /// Timeout for the last probe before a live registered service counts as unresponsive.
    pub final_request: Duration,
    /// Probes in a row without an answer before a live registered service counts as unresponsive.
    pub unresponsive_attempts: u32,
    pub delays: Delays,
    /// Wall-clock bound of the whole wait (`promiseTimeout`).
    pub deadline: Duration,
    pub stop: Poll,
}

impl Default for Timing {
    /// `defaultEnsureTiming`.
    fn default() -> Self {
        Self {
            poll: Duration::from_millis(25),
            request: probe::REQUEST_TIMEOUT,
            final_request: Duration::from_secs(3),
            unresponsive_attempts: 9,
            delays: Delays { spawn: Duration::from_secs(5), max_spawn: Duration::from_secs(30) },
            deadline: Duration::from_secs(120),
            stop: Poll::default(),
        }
    }
}

/// How `ensure` finds and starts the service.
#[derive(Clone, Debug)]
pub struct Options {
    /// The client channel's registration file, probed with the full TS semantics.
    pub file: PathBuf,
    /// The state directory, scanned for the registration of a started TS binary of another channel.
    pub state: PathBuf,
    /// The service command, program first (`TsCommand::service`).
    pub command: Vec<OsString>,
    /// Added to the inherited environment (the service config's `env`).
    pub env: Vec<(String, String)>,
    /// The oldest service to use ([`discover::older`]); an older one is replaced, up to [`REPLACEMENTS`] times. Accept any
    /// version started by this call to avoid a replacement loop.
    pub version: Option<String>,
    pub timing: Timing,
}

impl Options {
    pub fn new(file: PathBuf, state: PathBuf, ts: &TsCommand) -> Self {
        Self { file, state, command: ts.service(), env: Vec::new(), version: None, timing: Timing::default() }
    }
}

/// Why `ensure` starts a service (`EnsureReason`), with the version of the service it replaces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    Missing,
    VersionMismatch { previous: Option<String> },
}

/// The service to use, and where it is registered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ensured {
    pub service: LocalService,
    pub file: PathBuf,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Error(pub String);

/// Older services `ensure` replaces before it takes one, so it never fights another client for long.
const REPLACEMENTS: u32 = 5;

/// Returns a ready service, starting one when needed. `on_start` runs once, with the first reason: before a service of
/// another version is stopped, or before the first contender starts.
pub async fn ensure(
    transport: Arc<dyn Transport>,
    options: &Options,
    on_start: &mut (dyn FnMut(Reason) + Send),
) -> Result<Ensured, Error> {
    let mut run = Run {
        transport,
        options,
        pool: Pool::new(options.timing.delays),
        timeouts: None,
        announced: false,
        spawned: false,
        replaced: 0,
        on_start,
    };
    let start = Instant::now();
    let result = loop {
        match run.round().await {
            Ok(Some(found)) => break Ok(found),
            Err(error) => break Err(error),
            Ok(None) => {}
        }
        if start.elapsed() >= options.timing.deadline {
            break Err(Error(
                run.pool
                    .failure()
                    .map_or_else(|| "Timed out waiting for the background service to start".to_owned(), str::to_owned),
            ));
        }
        tokio::time::sleep(options.timing.poll).await;
    };
    run.pool.release_all();
    result
}

struct Run<'a> {
    transport: Arc<dyn Transport>,
    options: &'a Options,
    pool: Pool<Contender>,
    timeouts: Option<(Registration, u32)>,
    announced: bool,
    spawned: bool,
    replaced: u32,
    on_start: &'a mut (dyn FnMut(Reason) + Send),
}

impl Run<'_> {
    async fn round(&mut self) -> Result<Option<Ensured>, Error> {
        let file = &self.options.file;
        let info = registration::read(file);
        let probe = match &info {
            Some(info) => {
                let final_probe = matches!(
                    &self.timeouts,
                    Some((previous, count))
                        if previous.same(info) && count + 1 >= self.options.timing.unresponsive_attempts
                );
                let timeout = if final_probe { self.options.timing.final_request } else { self.options.timing.request };
                probe::probe(self.transport.as_ref(), info, timeout).await
            }
            None => Probe { service: None, timed_out: false },
        };
        let live = info.as_ref().is_some_and(|info| stop::running(info.pid));
        match (&info, probe.timed_out) {
            (Some(info), true) => self.unresponsive(info, live).await?,
            _ => self.timeouts = None,
        }
        // Only a service registered in `file` that this call did not start is held to the version (TS checks its own file
        // alone); one registered elsewhere is the TS binary's of another channel. It stays held to it after this call starts
        // one: an open window of an older client starts its own when the old one stops, and is often first.
        let ours = info.as_ref().is_some_and(|info| self.pool.owns(info.pid));
        let required = self.options.version.as_deref().filter(|_| !ours && self.replaced < REPLACEMENTS);
        let matches = |version: &str| required.is_none_or(|required| !discover::older(version, required));
        let answered = match probe.service {
            Some(service) => Some((service, file.clone(), required.is_some())),
            None if self.spawned => started_elsewhere(self.transport.as_ref(), self.options, &self.pool)
                .await
                .map(|(service, file)| (service, file, false)),
            None => None,
        };
        if let Some((service, file, held)) = answered {
            self.pool.service_answered();
            let requirement: probe::Requirement<'_> = if held { Some(&matches) } else { None };
            return match probe::decide(&service, requirement) {
                Decision::Fail(reason) => Err(Error(reason)),
                Decision::Reuse => {
                    handoff::complete(&file, &service.registration);
                    Ok(Some(Ensured { service, file }))
                }
                Decision::Replace { handoff } => {
                    self.replace(&service, handoff).await;
                    Ok(None)
                }
                Decision::Wait => Ok(None),
            };
        }
        if let Some(failure) = self.pool.reap() {
            return Err(Error(failure));
        }
        if self.timeouts.is_none() && self.pool.should_recruit(live, Instant::now()) {
            self.announce();
            let contender = Contender::spawn(&self.options.command, &self.environment())
                .map_err(|error| Error(spawn_error(&self.options.command, &error)))?;
            self.pool.add(contender, Instant::now());
            self.spawned = true;
        }
        Ok(None)
    }

    // A registered service that keeps timing out. TS stops it and starts another; the Rust client
    // does that only for a process it started itself or one that no longer runs (a stale
    // registration: on Windows a killed service's closed port times out rather than refuses), and
    // otherwise gives up (docs/architecture.md).
    async fn unresponsive(&mut self, info: &Registration, live: bool) -> Result<(), Error> {
        if live {
            let count = match &self.timeouts {
                Some((previous, count)) if previous.same(info) => count + 1,
                _ => 1,
            };
            self.timeouts = Some((info.clone(), count));
            if count < self.options.timing.unresponsive_attempts {
                return Ok(());
            }
            if !self.pool.owns(info.pid) {
                return Err(Error(format!(
                    "Background service at {} (pid {}) is not responding. Stop it with `opencode service stop`, or pass --server.",
                    info.url, info.pid
                )));
            }
        }
        self.announce();
        handoff::clear(&self.options.file);
        stop::terminate(info, &self.options.file, self.options.timing.stop)
            .await
            .map_err(|error| Error(error.to_string()))?;
        self.pool.evict(info.pid);
        self.pool.recruit_now(Instant::now());
        self.timeouts = None;
        Ok(())
    }

    // A ready service hands off terminals before replacement. If stopping fails, the next round discovers it again.
    async fn replace(&mut self, service: &LocalService, handoff: bool) {
        self.replaced += 1;
        self.announce_reason(Reason::VersionMismatch { previous: service.version.clone() });
        if !handoff {
            log::warn!("Background service is not ready; replacement cannot preserve persistent terminals");
        }
        let pty = if handoff { stop::Pty::Handoff } else { stop::Pty::Clear };
        let (file, stop) = (&self.options.file, self.options.timing.stop);
        if let Err(error) = stop::replace(self.transport.clone(), file, &service.registration, pty, stop).await {
            log::warn!("failed to stop the background service of another version: {error}");
        }
        self.pool.evict(service.registration.pid);
    }

    fn announce(&mut self) {
        self.announce_reason(Reason::Missing);
    }

    fn announce_reason(&mut self, reason: Reason) {
        if !self.announced {
            self.announced = true;
            (self.on_start)(reason);
        }
    }

    fn environment(&self) -> Vec<(String, Option<String>)> {
        self.options
            .env
            .iter()
            .map(|(name, value)| (name.clone(), Some(value.clone())))
            .chain([handoff::environment(&self.options.file)])
            .collect()
    }
}

// The TS binary registers under its own build channel, which may not be the client's. Any other
// registration that answers ready is taken, newest first. One that is starting or failed counts
// only when this call started its process: it is the service this call waits for.
async fn started_elsewhere(
    transport: &dyn Transport,
    options: &Options,
    pool: &Pool<Contender>,
) -> Option<(LocalService, PathBuf)> {
    let files = discover::scan(&options.state, std::slice::from_ref(&options.file));
    let probes = files.into_iter().map(|file| async move {
        let info = registration::read(&file)?;
        let service = probe::probe(transport, &info, options.timing.request).await.service?;
        Some((service, file))
    });
    let mut answered: Vec<_> = join_all(probes).await.into_iter().flatten().collect();
    let ready = answered.iter().position(|(service, _)| probe::decide(service, None) == Decision::Reuse);
    let owned = answered.iter().position(|(service, _)| pool.owns(service.registration.pid));
    ready.or(owned).map(|index| answered.swap_remove(index))
}

fn spawn_error(command: &[OsString], error: &std::io::Error) -> String {
    let program = command.first().map(|program| program.to_string_lossy().into_owned()).unwrap_or_default();
    format!(
        "Failed to start server: {program}: {error}. Install opencode or set {} to the TypeScript opencode binary.",
        TsCommand::VAR
    )
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use bytes::Bytes;
    use opencode_api::transport::{BoxFuture, Request, Response};

    use super::*;

    struct Recovering {
        pid: u32,
        hang: u32,
        delay: Duration,
        calls: AtomicU32,
    }

    impl Transport for Recovering {
        fn send(&self, _request: Request) -> BoxFuture<'_, Result<Response, String>> {
            let attempt = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            let hang = self.hang;
            let delay = self.delay;
            let body = format!(r#"{{"version":"1.0.0","pid":{}}}"#, self.pid);
            Box::pin(async move {
                if attempt <= hang {
                    return std::future::pending().await;
                }
                tokio::time::sleep(delay).await;
                Ok(Response {
                    status: 200,
                    headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                    body: Box::pin(futures_util::stream::iter([Ok(Bytes::from(body))])),
                })
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn reuses_a_stalled_service_that_answers_the_longer_final_probe() {
        let defaults = Timing::default();
        assert_eq!(defaults.unresponsive_attempts, 9);
        assert_eq!(defaults.request, Duration::from_secs(2));
        assert_eq!(defaults.final_request, Duration::from_secs(3));

        let dir = opencode_util::temp::tempdir().unwrap();
        let file = dir.path().join("service.json");
        let pid = std::process::id();
        std::fs::write(&file, format!(r#"{{"url":"http://127.0.0.1:4097","pid":{pid},"version":"1.0.0"}}"#)).unwrap();

        let transport = Arc::new(Recovering {
            pid,
            hang: defaults.unresponsive_attempts - 1,
            delay: Duration::from_millis(2_500),
            calls: AtomicU32::new(0),
        });
        // Zero spawn delay ensures any unsuppressed recruitment immediately fails on the missing binary.
        let options = Options {
            file: file.clone(),
            state: dir.path().to_path_buf(),
            command: vec![OsString::from("/nonexistent/opencode-ts")],
            env: Vec::new(),
            version: None,
            timing: Timing { delays: Delays { spawn: Duration::ZERO, max_spawn: Duration::ZERO }, ..defaults },
        };
        let mut started = false;
        let ensured = ensure(transport.clone(), &options, &mut |_| started = true).await.unwrap();
        assert_eq!(ensured.service.endpoint.url, "http://127.0.0.1:4097");
        assert_eq!(transport.calls.load(Ordering::SeqCst), defaults.unresponsive_attempts);
        assert!(!started);
        assert!(file.exists());
    }
}
