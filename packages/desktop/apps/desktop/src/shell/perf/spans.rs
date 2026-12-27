//! Compile-time allowlisted host sub-span table and zero-allocation timing glue over
//! `rune-perf-monitor`.
//!
//! Every emitted span name and system/plugin label is a trusted compile-time `&'static str`:
//! non-bundled or overridden plugins collapse unconditionally to `"plugin:external"`.

use rune_perf_monitor::HostSpanTable;
pub use rune_perf_monitor::{HostSpanHandle, HostSpanId, HostSpanToken};

use crate::plugin_host::Tier;

const fn span_id(index: u8) -> HostSpanId {
    match HostSpanId::new(index) {
        Some(id) => id,
        None => panic!("HOST_SPAN_NAMES index exceeds MAX_HOST_SPANS"),
    }
}

macro_rules! define_host_spans {
    ($($ident:ident = $name:literal => $idx:expr),+ $(,)?) => {
        /// Allowlisted host sub-span names registered on every window's `WindowMonitor` (`<= 16`).
        pub const HOST_SPAN_NAMES: &[&str] = &[$($name,)+];
        $(pub const $ident: HostSpanId = span_id($idx);)+
    };
}

define_host_spans!(
    POLL_SERVERS_RUNTIME = "poll.servers_runtime" => 0,
    POLL_BG_SERVERS = "poll.bg_servers" => 1,
    POLL_STREAM = "poll.stream" => 2,
    POLL_INGEST_OTHER = "poll.ingest_other" => 3,
    POLL_DERIVE_TIMELINE = "poll.derive" => 4,
    POLL_PLUGINS_EVENTS = "poll.plugins.events" => 5,
    POLL_PLUGINS_VM = "poll.plugins.vm" => 6,
    POLL_PLUGINS_MEDIA_REQ = "poll.plugins.media_req" => 7,
    POLL_REACT_SHELL = "poll.react" => 8,
    POLL_PERSIST_TAIL = "poll.persist_tail" => 9,
    VIEW_PLUGIN_SURFACE = "view.plugin_surface" => 10,
    VIEW_SHELL = "view.shell" => 11,
    VIEW_SIDEBAR = "view.sidebar" => 12,
    VIEW_SESSION_STAMPS = "view.session_stamps" => 13,
    VIEW_TIMELINE = "view.timeline" => 14,
    INPUT_ACTION = "input.action" => 15,
);

/// Aliased into sibling buckets to stay within `rune_perf_monitor::MAX_HOST_SPANS` (16) while
/// exposing the 4 `view.*` sub-spans; `topSystem` still reports exact per-system/input names.
pub const POLL_PAGES_JOBS: HostSpanId = POLL_INGEST_OTHER;
pub const POLL_DERIVE_SEARCH: HostSpanId = POLL_DERIVE_TIMELINE;
pub const POLL_PANELS_NATIVE: HostSpanId = POLL_REACT_SHELL;
pub const INPUT_ON_KEY: HostSpanId = INPUT_ACTION;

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
        "servers.background" => POLL_BG_SERVERS,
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
    let sample = (!matches!(name, "plugin_host.poll" | "servers.runtime" | "servers.background")).then_some(name);
    record_with_sample(handle, id, sample, f)
}
