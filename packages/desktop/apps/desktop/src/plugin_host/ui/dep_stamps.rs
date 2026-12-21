//! Opt-in measurement of plugin dependency stamps: how often each existing stamp path hashes
//! each `cx::Dep` kind, how long it spends there, and how often the cache lookup that stamp
//! decides hits. Off by default; launch with `--plugin-dep-stamps` or
//! `OPENCODE_PLUGIN_DEP_STAMPS=1`, then read the `pluginDepStamps` block of a perf export
//! (`Clear` in the perf panel resets it).
//!
//! This is measurement only. It changes no stamp, no lookup key and no `Tracked` read: every
//! probe wraps the unchanged hashing code, so first-frame, nested and re-entrant subscriptions
//! and the tracked/untracked composer reads stay exactly as they were.
//!
//! Invariants:
//! - **Default path:** one relaxed atomic load per dep (after a one-time flag read). No clock, no
//!   allocation, no thread-local access, no lock.
//! - **Bounded:** fixed static tables ([`SITES`] call sites, [`PAIRS`] `(site, kind)` cells).
//!   Anything past them counts in `dropped`; nothing grows.
//! - **Private:** keyed only by the compile-time caller `Location` (from `#[track_caller]`) and a
//!   static dep-kind name. No dep payload (session IDs, paths, store keys, text) is ever read.
//! - **No double counting:** each probe records its exclusive (self) time; time spent in a nested
//!   probe (a dep whose version itself stamps deps) counts only for that nested probe.

#[cfg(all(feature = "perf-monitor", not(target_arch = "wasm32")))]
mod imp {
    use std::cell::Cell;
    use std::panic::Location;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};

    use rune::time::Instant;

    use crate::plugin_host::cx::Dep;

    /// Distinct call sites tracked; later sites count in `dropped`.
    const SITES: usize = 64;
    /// Distinct `(site, dep kind)` cells tracked; later pairs count in `dropped`.
    const PAIRS: usize = 512;
    const ENV: &str = "OPENCODE_PLUGIN_DEP_STAMPS";
    const FLAG: &str = "--plugin-dep-stamps";

    /// The collector's gate: resolved once from the launch flag or environment, then fixed.
    #[derive(Clone, Copy, PartialEq, Eq)]
    #[repr(u8)]
    enum Gate {
        Unresolved = 0,
        Off = 1,
        On = 2,
    }

    static GATE: AtomicU8 = AtomicU8::new(Gate::Unresolved as u8);

    /// Whether the collector is on. Relaxed load only; the first call reads the flag.
    #[inline]
    fn enabled() -> bool {
        match GATE.load(Relaxed) {
            g if g == Gate::On as u8 => true,
            g if g == Gate::Off as u8 => false,
            _ => resolve(),
        }
    }

    #[cold]
    #[inline(never)]
    fn resolve() -> bool {
        let on = crate::flag(FLAG) || std::env::var_os(ENV).is_some_and(|v| v == "1");
        let gate = if on { Gate::On } else { Gate::Off };
        GATE.store(gate as u8, Relaxed);
        on
    }

    /// Declares [`KIND_NAMES`] and [`kind`] from one `cx::Dep` variant list, so the name table and
    /// the exhaustive index match stay in the same order (`Kind`'s discriminants are the indices).
    macro_rules! dep_kinds {
    ($($v:ident $(($rest:tt))?),+ $(,)?) => {
        #[repr(u8)]
        enum Kind {
            $($v,)+
        }

        /// Static names of every `cx::Dep` variant, indexed by [`kind`].
        const KIND_NAMES: &[&str] = &[$(stringify!($v)),+];

        /// The dep's variant index into [`KIND_NAMES`]. Exhaustive so a new `Dep` gets a name.
        fn kind(dep: &Dep) -> u8 {
            match dep {
                $(Dep::$v $(($rest))? => Kind::$v as u8,)+
            }
        }
    };
}

    dep_kinds! {
        Session(..), Routed, Sessions, Model(..), Models, Resource(..), Store(..), MemoryStore(..),
        Editor(..), Popover(..), Flyout(..), Dialog(..), AnyDialog, Panel(..), SideWidth,
        StoredPanels(..), LayoutScroll(..), SplitPane(..), Narrow, Locale, ReducedMotion,
        HostWindowCount, Tooltip(..), Route, Shaders, Registry(..), ComposerAgent, ComposerAutoAccept, ComposerSelection, ComposerEmpty, Server, Servers, Contract(..), Dev(..), Console, Perf, Diff(..),
        DiffMode, DiffTotals(..), DiffTree(..), DiffMeta(..), NarrowReview(..), Files(..),
        FilesMissing(..), FilesTree(..), FilesTreeView(..), FilesDoc(..), Terminals(..), TerminalScreen(..), Sidebar,
        Plugin(..), Office(..), Updater, Browser, EmbedEngine, Embed(..), AuxWindow(..), AuxWindows(..),
        Image(..), Video(..), VideoHandle(..), VideoControls(..), Composer, ComposerText, Tabs,
        PeerSessions(..), AllSessions, TimelineTurns(..), TimelineActive, ComposerFocus, Comments(..),
        CustomDiff(..), DiffView(..),
    }

    static SITE_LOCS: [OnceLock<&'static Location<'static>>; SITES] =
        [const { OnceLock::new() }; SITES];
    static SITE_HITS: [AtomicU64; SITES] = [const { AtomicU64::new(0) }; SITES];
    static SITE_MISSES: [AtomicU64; SITES] = [const { AtomicU64::new(0) }; SITES];
    static DROPPED: AtomicU64 = AtomicU64::new(0);
    static RESETS: AtomicU64 = AtomicU64::new(0);

    /// One `(site, kind)` aggregate. `key` is `0` while free, else `1 << 31 | site << 8 | kind`.
    struct Pair {
        key: AtomicU32,
        calls: AtomicU64,
        nested: AtomicU64,
        self_ns: AtomicU64,
        max_ns: AtomicU64,
    }

    impl Pair {
        const fn new() -> Self {
            Self {
                key: AtomicU32::new(0),
                calls: AtomicU64::new(0),
                nested: AtomicU64::new(0),
                self_ns: AtomicU64::new(0),
                max_ns: AtomicU64::new(0),
            }
        }
    }

    static TABLE: [Pair; PAIRS] = [const { Pair::new() }; PAIRS];

    fn same(a: &Location<'_>, b: &Location<'_>) -> bool {
        std::ptr::eq(a, b)
            || (a.line() == b.line() && a.column() == b.column() && a.file() == b.file())
    }

    /// The call site's slot, claiming the first free one. `None` once all [`SITES`] are taken.
    fn site(loc: &'static Location<'static>) -> Option<usize> {
        SITE_LOCS
            .iter()
            .position(|cell| same(cell.get_or_init(|| loc), loc))
    }

    /// The `(site, kind)` cell, claimed by open addressing. `None` once all [`PAIRS`] are taken.
    fn pair(site: usize, kind: u8) -> Option<&'static Pair> {
        let key = (1u32 << 31) | ((site as u32) << 8) | u32::from(kind);
        let start = (key.wrapping_mul(0x9E37_79B9) >> 7) as usize % PAIRS;
        (0..PAIRS)
            .map(|step| &TABLE[(start + step) % PAIRS])
            .find(|p| match p.key.compare_exchange(0, key, Relaxed, Relaxed) {
                Ok(_) => true,
                Err(k) => k == key,
            })
    }

    thread_local! {
        /// `(inclusive ns of finished child probes in the open probe, open probe depth)`.
        static NEST: Cell<(u64, u32)> = const { Cell::new((0, 0)) };
    }

    /// An open measurement of one dep stamp; records its exclusive time on drop (also on unwind).
    pub(super) struct ProbeState {
        pair: Option<&'static Pair>,
        nested: bool,
        outer_child_ns: u64,
        t0: Instant,
    }

    /// Opens a probe for hashing `dep` at the caller's location, or `None` (no clock) when off.
    /// Hold it across the unchanged hashing code: `let _probe = dep_stamps::probe(dep);`.
    #[track_caller]
    #[inline]
    pub(super) fn probe(dep: &Dep) -> Option<ProbeState> {
        if !enabled() {
            return None;
        }
        Some(start(Location::caller(), kind(dep)))
    }

    #[cold]
    #[inline(never)]
    fn start(loc: &'static Location<'static>, kind: u8) -> ProbeState {
        let pair = site(loc).and_then(|s| pair(s, kind));
        if pair.is_none() {
            DROPPED.fetch_add(1, Relaxed);
        }
        let (outer_child_ns, depth) = NEST.get();
        NEST.set((0, depth.saturating_add(1)));
        ProbeState {
            pair,
            nested: depth > 0,
            outer_child_ns,
            t0: Instant::now(),
        }
    }

    impl Drop for ProbeState {
        fn drop(&mut self) {
            let total = u64::try_from(self.t0.elapsed().as_nanos()).unwrap_or(u64::MAX);
            let (child_ns, depth) = NEST.get();
            NEST.set((
                self.outer_child_ns.saturating_add(total),
                depth.saturating_sub(1),
            ));
            let Some(p) = self.pair else { return };
            let own = total.saturating_sub(child_ns);
            p.calls.fetch_add(1, Relaxed);
            if self.nested {
                p.nested.fetch_add(1, Relaxed);
            }
            p.self_ns.fetch_add(own, Relaxed);
            p.max_ns.fetch_max(own, Relaxed);
        }
    }

    /// Records whether the cache lookup the caller just decided from a dep stamp was a hit.
    #[track_caller]
    #[inline]
    pub(super) fn lookup(hit: bool) {
        if enabled() {
            note_lookup(Location::caller(), hit);
        }
    }

    #[cold]
    #[inline(never)]
    fn note_lookup(loc: &'static Location<'static>, hit: bool) {
        match site(loc) {
            Some(i) => {
                let counter = if hit { &SITE_HITS[i] } else { &SITE_MISSES[i] };
                counter.fetch_add(1, Relaxed);
            }
            None => {
                DROPPED.fetch_add(1, Relaxed);
            }
        }
    }

    /// Zeroes every counter (perf panel `Clear`). Claimed sites and pairs stay claimed: they are
    /// static code locations, so the tables stay bounded.
    pub(crate) fn reset() {
        if !enabled() {
            return;
        }
        for p in &TABLE {
            for c in [&p.calls, &p.nested, &p.self_ns, &p.max_ns] {
                c.store(0, Relaxed);
            }
        }
        for c in SITE_HITS.iter().chain(&SITE_MISSES) {
            c.store(0, Relaxed);
        }
        DROPPED.store(0, Relaxed);
        RESETS.fetch_add(1, Relaxed);
    }

    struct Row {
        site: &'static Location<'static>,
        kind: &'static str,
        calls: u64,
        nested: u64,
        self_ns: u64,
        max_ns: u64,
    }

    struct SiteRow {
        site: &'static Location<'static>,
        hits: u64,
        misses: u64,
    }

    /// An owned copy of the collector, safe to write from the export thread.
    pub(crate) struct Report {
        rows: Vec<Row>,
        lookups: Vec<SiteRow>,
        dropped: u64,
        resets: u64,
        clock_read_ns: u64,
        plugin_renders: u64,
        plugin_memo_hits: u64,
    }

    /// Mean cost of one `Instant::now()`, so a reader can subtract the probes' own clock reads.
    fn clock_read_ns() -> u64 {
        const N: u32 = 64;
        let t0 = Instant::now();
        for _ in 0..N {
            std::hint::black_box(Instant::now());
        }
        u64::try_from(t0.elapsed().as_nanos() / u128::from(N)).unwrap_or(u64::MAX)
    }

    /// The collector's aggregates, or `None` when it is off. `plugin_renders` and
    /// `plugin_memo_hits` are the host's existing surface VM-render and memo-hit counters.
    pub(crate) fn report(plugin_renders: u64, plugin_memo_hits: u64) -> Option<Report> {
        if !enabled() {
            return None;
        }
        let loc = |key: u32| SITE_LOCS[((key >> 8) & 0xff) as usize].get().copied();
        let mut rows: Vec<Row> = TABLE
            .iter()
            .filter_map(|p| {
                let key = p.key.load(Relaxed);
                let calls = p.calls.load(Relaxed);
                if key == 0 || calls == 0 {
                    return None;
                }
                Some(Row {
                    site: loc(key)?,
                    kind: KIND_NAMES
                        .get((key & 0xff) as usize)
                        .copied()
                        .unwrap_or("?"),
                    calls,
                    nested: p.nested.load(Relaxed),
                    self_ns: p.self_ns.load(Relaxed),
                    max_ns: p.max_ns.load(Relaxed),
                })
            })
            .collect();
        rows.sort_unstable_by(|a, b| {
            b.self_ns.cmp(&a.self_ns).then_with(|| {
                (a.site.file(), a.site.line(), a.site.column(), a.kind).cmp(&(
                    b.site.file(),
                    b.site.line(),
                    b.site.column(),
                    b.kind,
                ))
            })
        });
        let lookups = SITE_LOCS
            .iter()
            .enumerate()
            .filter_map(|(i, cell)| {
                let (hits, misses) = (SITE_HITS[i].load(Relaxed), SITE_MISSES[i].load(Relaxed));
                (hits + misses > 0).then_some(SiteRow {
                    site: cell.get().copied()?,
                    hits,
                    misses,
                })
            })
            .collect();
        Some(Report {
            rows,
            lookups,
            dropped: DROPPED.load(Relaxed),
            resets: RESETS.load(Relaxed),
            clock_read_ns: clock_read_ns(),
            plugin_renders,
            plugin_memo_hits,
        })
    }

    /// `path:line:col` of a compile-time call site, with `/` separators on every OS.
    fn site_label(loc: &Location<'_>) -> String {
        use std::fmt::Write as _;
        let mut s = String::with_capacity(loc.file().len() + 12);
        for c in loc.file().chars() {
            s.push(if c == '\\' { '/' } else { c });
        }
        write!(s, ":{}:{}", loc.line(), loc.column()).ok();
        s
    }

    impl Report {
        /// Writes the `pluginDepStamps` JSON object. `selfNs` is exclusive time (it already excludes
        /// nested probes) and includes about two clock reads per call (`clockReadNs`).
        #[inline(never)]
        pub(crate) fn write_json(&self, out: &mut dyn std::io::Write) -> std::io::Result<()> {
            use serde_json::json;
            let calls: u64 = self.rows.iter().map(|r| r.calls).sum();
            let self_ns: u64 = self.rows.iter().map(|r| r.self_ns).sum();
            let rows: Vec<_> = self
                .rows
                .iter()
                .map(|r| {
                    json!({
                        "site": site_label(r.site),
                        "dep": r.kind,
                        "calls": r.calls,
                        "nested": r.nested,
                        "selfNs": r.self_ns,
                        "maxNs": r.max_ns,
                    })
                })
                .collect();
            let lookups: Vec<_> = self
                .lookups
                .iter()
                .map(|l| json!({ "site": site_label(l.site), "hits": l.hits, "misses": l.misses }))
                .collect();
            let value = json!({
                "calls": calls,
                "selfNs": self_ns,
                "clockReadNs": self.clock_read_ns,
                "estProbeOverheadNs": calls.saturating_mul(self.clock_read_ns.saturating_mul(2)),
                "dropped": self.dropped,
                "resets": self.resets,
                "pluginRenders": self.plugin_renders,
                "pluginMemoHits": self.plugin_memo_hits,
                "stamps": rows,
                "lookups": lookups,
            });
            serde_json::to_writer(out, &value).map_err(std::io::Error::other)
        }
    }
}

#[cfg(all(feature = "perf-monitor", not(target_arch = "wasm32")))]
pub(crate) struct Probe(#[allow(dead_code)] imp::ProbeState);

#[cfg(all(feature = "perf-monitor", not(target_arch = "wasm32")))]
#[track_caller]
#[inline]
pub(crate) fn probe(dep: &crate::plugin_host::cx::Dep) -> Option<Probe> {
    imp::probe(dep).map(Probe)
}

#[cfg(all(feature = "perf-monitor", not(target_arch = "wasm32")))]
#[track_caller]
#[inline]
pub(crate) fn lookup(hit: bool) {
    imp::lookup(hit);
}

#[cfg(all(feature = "perf-monitor", not(target_arch = "wasm32")))]
pub(crate) use imp::{Report, report, reset};

#[cfg(any(target_arch = "wasm32", not(feature = "perf-monitor")))]
pub(crate) struct Probe;

#[cfg(any(target_arch = "wasm32", not(feature = "perf-monitor")))]
#[inline]
pub(crate) fn probe(_dep: &crate::plugin_host::cx::Dep) -> Option<Probe> {
    None
}

#[cfg(any(target_arch = "wasm32", not(feature = "perf-monitor")))]
#[inline]
pub(crate) fn lookup(_hit: bool) {}

#[cfg(all(feature = "perf-monitor", target_arch = "wasm32"))]
pub(crate) struct Report;

#[cfg(all(feature = "perf-monitor", target_arch = "wasm32"))]
impl Report {
    #[inline]
    pub(crate) fn write_json(&self, _out: &mut dyn std::io::Write) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(all(feature = "perf-monitor", target_arch = "wasm32"))]
#[inline]
pub(crate) fn reset() {}

#[cfg(all(feature = "perf-monitor", target_arch = "wasm32"))]
#[inline]
pub(crate) fn report(_plugin_renders: u64, _plugin_memo_hits: u64) -> Option<Report> {
    None
}
