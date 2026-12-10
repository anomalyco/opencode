//! Compile-time allowlisted host sub-span table and zero-allocation timing glue over
//! `rune-perf-monitor`.
//!
//! Every emitted span name and system/plugin label is a trusted compile-time `&'static str`:
//! non-bundled or overridden plugins collapse unconditionally to `"plugin:external"`.

use rune_perf_monitor::{HostSpanHandle, HostSpanId, HostSpanTable, HostSpanToken};

use crate::plugin_host::Tier;

/// Allowlisted host sub-span names registered on every window's `WindowMonitor` (`<= 16`).
pub const HOST_SPAN_NAMES: &[&str] = &[
    "poll.servers_runtime",
    "poll.bg_servers",
    "poll.stream",
    "poll.pages_jobs",
    "poll.ingest_other",
    "poll.derive_timeline",
    "poll.derive_search",
    "poll.plugins.events",
    "poll.plugins.vm",
    "poll.plugins.media_req",
    "poll.panels_native",
    "poll.react_shell",
    "poll.persist_tail",
    "view.plugin_surface",
    "input.on_key",
];

const fn span_id(index: u8) -> HostSpanId {
    match HostSpanId::new(index) {
        Some(id) => id,
        None => panic!("HOST_SPAN_NAMES index exceeds MAX_HOST_SPANS"),
    }
}

pub const POLL_SERVERS_RUNTIME: HostSpanId = span_id(0);
pub const POLL_BG_SERVERS: HostSpanId = span_id(1);
pub const POLL_STREAM: HostSpanId = span_id(2);
pub const POLL_PAGES_JOBS: HostSpanId = span_id(3);
pub const POLL_INGEST_OTHER: HostSpanId = span_id(4);
pub const POLL_DERIVE_TIMELINE: HostSpanId = span_id(5);
pub const POLL_DERIVE_SEARCH: HostSpanId = span_id(6);
pub const POLL_PLUGINS_EVENTS: HostSpanId = span_id(7);
pub const POLL_PLUGINS_VM: HostSpanId = span_id(8);
pub const POLL_PLUGINS_MEDIA_REQ: HostSpanId = span_id(9);
pub const POLL_PANELS_NATIVE: HostSpanId = span_id(10);
pub const POLL_REACT_SHELL: HostSpanId = span_id(11);
pub const POLL_PERSIST_TAIL: HostSpanId = span_id(12);
pub const VIEW_PLUGIN_SURFACE: HostSpanId = span_id(13);
pub const INPUT_ON_KEY: HostSpanId = span_id(14);

/// Returns the validated static [`HostSpanTable`] for `WindowMonitor::with_host_span_table`.
pub fn table() -> HostSpanTable {
    match HostSpanTable::new(HOST_SPAN_NAMES) {
        Ok(t) => t,
        Err(err) => {
            #[allow(clippy::unreachable)]
            {
                unreachable!("HOST_SPAN_NAMES must always be valid: {err}");
            }
        }
    }
}

/// Maps a scheduled system's compile-time `(stage, name)` to its allowlisted [`HostSpanId`].
#[inline]
pub fn span_for_system(stage: &'static str, name: &'static str) -> HostSpanId {
    match name {
        "servers.runtime" => POLL_SERVERS_RUNTIME,
        "plugin_host.poll" => POLL_PLUGINS_MEDIA_REQ,
        _ => match stage {
            "ingest.stream" => POLL_STREAM,
            "ingest.pages" => POLL_PAGES_JOBS,
            "ingest.hydrate" | "ingest.servers" | "ingest.local" | "ingest.dispatch"
            | "ingest.session_pre" => POLL_INGEST_OTHER,
            "derive.timeline" => POLL_DERIVE_TIMELINE,
            "derive.search" | "derive.composer" => POLL_DERIVE_SEARCH,
            "react.panels" => POLL_PANELS_NATIVE,
            "react.status" | "react.shell" => POLL_REACT_SHELL,
            "persist.flush" => POLL_PERSIST_TAIL,
            _ => POLL_INGEST_OTHER,
        },
    }
}

/// Maps a plugin's provenance and ID to a strictly compile-time static label.
///
/// Only genuinely bundled, non-overridden built-ins (`Tier::Bundled`) receive an explicit label;
/// every `Dev`, `Override`, `User`, or unknown ID maps to `"plugin:external"`.
#[inline]
pub fn bundled_plugin_label(tier: Tier, id: &str) -> &'static str {
    if tier != Tier::Bundled {
        return "plugin:external";
    }
    match id {
        "browser" => "plugin:browser",
        "btw" => "plugin:btw",
        "context" => "plugin:context",
        "debug" => "plugin:debug",
        "details" => "plugin:details",
        "file" => "plugin:file",
        "goal" => "plugin:goal",
        "microsoft-office" => "plugin:microsoft-office",
        "pairing" => "plugin:pairing",
        "review" => "plugin:review",
        "rune-ui" => "plugin:rune-ui",
        "sources" => "plugin:sources",
        "ssh" => "plugin:ssh",
        "terminal" => "plugin:terminal",
        "updater" => "plugin:updater",
        "usage" => "plugin:usage",
        "wsl" => "plugin:wsl",
        _ => "plugin:external",
    }
}

struct SpanSampleGuard<'a> {
    handle: &'a HostSpanHandle,
    token: Option<HostSpanToken>,
    start: rune::time::Instant,
    sample_name: Option<&'static str>,
}

impl Drop for SpanSampleGuard<'_> {
    fn drop(&mut self) {
        let Some(token) = self.token.take() else { return };
        if !self.handle.is_enabled() {
            return;
        }
        let end = rune::time::now();
        self.handle.exit_span_at(token, end);
        if let Some(name) = self.sample_name {
            self.handle.record_system_sample(name, end.saturating_duration_since(self.start));
        }
    }
}

/// Brackets `f()` in host sub-span `id` and (when `sample_name` is `Some`) records its elapsed
/// duration as a `topSystem` candidate using a single pair of `rune::time::now()` reads.
///
/// Performs zero clock reads when the gate is disabled and pops cleanly on unwind.
#[inline]
pub fn record_with_sample<R>(
    handle: &HostSpanHandle,
    id: HostSpanId,
    sample_name: Option<&'static str>,
    f: impl FnOnce() -> R,
) -> R {
    if !handle.is_enabled() {
        return f();
    }
    let start = rune::time::now();
    let token = handle.enter_span_at(id, start);
    let _guard = token.map(|tok| SpanSampleGuard {
        handle,
        token: Some(tok),
        start,
        sample_name,
    });
    f()
}

/// Convenience wrapper accepting `Option<&HostSpanHandle>`. Zero work when `None`.
#[inline]
pub fn record_opt<R>(
    handle: Option<&HostSpanHandle>,
    id: HostSpanId,
    sample_name: Option<&'static str>,
    f: impl FnOnce() -> R,
) -> R {
    match handle {
        Some(h) => record_with_sample(h, id, sample_name, f),
        None => f(),
    }
}

/// Times a single scheduled system under its allowlisted span bucket and records `name` as a
/// `topSystem` candidate (omitting `plugin_host.poll` and `servers.runtime` so inner per-plugin
/// and per-server samples report the specific culprit instead of the outer umbrella).
#[inline]
pub fn run_scheduled<R>(
    handle: &HostSpanHandle,
    stage: &'static str,
    name: &'static str,
    f: impl FnOnce() -> R,
) -> R {
    let id = span_for_system(stage, name);
    let sample = (!matches!(name, "plugin_host.poll" | "servers.runtime")).then_some(name);
    record_with_sample(handle, id, sample, f)
}
