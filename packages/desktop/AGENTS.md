# OpenCode (Rune) (`packages/desktop`)

`packages/desktop` in `anomalyco/opencode` houses **OpenCode (Rune)** (`apps/desktop`, `apps/web`, `apps/installer`) and the shared Rust crates (`crates/*`) that any Rune app can embed by git dependency (`git = "https://github.com/anomalyco/opencode"`). All paths below are relative to `packages/desktop/`, and all Cargo and `scripts/*` commands run with `packages/desktop` as the working directory.

## Layout (Progressive Disclosure)

Start at the top and go deeper only when a feature needs lower-level control. See [`ARCHITECTURE.md`](ARCHITECTURE.md) for the complete crate inventory, dependency graph, and "Which file do I touch?" wiring guide.

- **`plugins/`** (Tier 1 — default): Psychoscript JS plugins (`plugins/*.js`, CommonJS, typed via `plugins/opencode.d.ts`) targeting `opencode-plugin-spec`, hot-reloaded in place with zero Rust edits.
- **`features/`** (Tier 2): decoupled Rust feature crates (`opencode-feature-*`) with zero cross-feature dependencies and non-generic `&mut dyn *Host` boundaries. Scaffold new plugins or features with `scripts/new-feature.sh` (or `pwsh scripts/new-feature.ps1`).
- **`crates/`** (Tier 3): shell kernel (`opencode-kernel`), bottom-layer UI design-system foundation (`opencode-ui`, zero `session-view` dependency), headless runtime (`opencode-runtime`), platform/storage/search/i18n/plugin-runtime libraries, and embeddable crates (`session-view` built on `opencode-ui`, `opencode-code-view`, `opencode-pickers`, `opencode-kit`, `rune-parts`, `terminal`, `browser-pane`, `office-preview`, `project-icon`, `hex-client`, `otlp-lite`). Keep `session-view` free of `opencode-desktop`-only window/tab/sidebar assumptions and `opencode-kit` free of app-specific concepts so other Rune apps can embed them directly.
- **`apps/`** (Tier 4):
  - `apps/desktop` (`opencode-desktop`): shared desktop library (`opencode_desktop`) plus thin native binary (`main.rs`), organized into root entry/wiring files and domain folders (`shell/`, `session/`, `workspace/`, `surfaces/`, `dialogs/`, `plugin_host/`, `stories/`). Legacy `App` fields are clustered in `shell/app_state.rs`; new feature state goes in `opencode_kernel::StateSlots` and modal dialogs, Escape layers, commands, and per-frame polls register in `Feature::register`.
  - `apps/web` (`opencode-web`): thin `wasm32`/WebGPU browser entrypoint depending directly on `opencode-desktop` with zero duplicated `features/*` dependencies.
  - `apps/installer` (`opencode-rune-setup`): Windows per-user setup bootstrapper.
  - `apps/desktop-thin` + `apps/desktop-library`: a packaged Windows build is a thin `opencode-desktop.exe` that loads the app from `opencode-desktop.dll` beside it (`apps/installer/scripts/package.ps1`); `cargo run` and the other platforms build the one-file exe of `apps/desktop`.
  - `apps/browser-engine` (`opencode-browser-engine`): standalone out-of-process CEF sidecar bundle, excluded from the Cargo workspace in workspace root `Cargo.toml` (`packages/desktop/Cargo.toml`).
  - `apps/office-engine` (`opencode-office-engine`): standalone lazy-downloaded BetterOffice + Vello sidecar binary (using `crates/office-preview` and `crates/office-protocol`), excluded from the Cargo workspace in workspace root `Cargo.toml` (`packages/desktop/Cargo.toml`).

Rune comes from `anomalyco/rune` as a git dependency pinned in the workspace root `Cargo.toml` (`packages/desktop/Cargo.toml`). Keep every `anomalyco/rune` dependency and patch on the same rev (enforced by `scripts/arch-check.sh`); pin only revs on Rune's `dev` branch and land upstream fixes in `anomalyco/rune` first (convention).

## No tests

Application code only. This workspace (`packages/desktop`) has no automated tests of any kind, and none get added back (Hona and Kit, Nov 10: "Application code is truth, tests are a poor replica"):

- No unit tests, `#[test]` or `#[cfg(test)]` code, `tests.rs` / `*_tests.rs` files, mocks, fuzzers, golden or snapshot files, motion audits, test benchmarks or CI test steps.
- Don't spend time writing, fixing or running tests. Verify a change by building and running the app (`--fixture`, a story, or live).
- Stories and `--fixture` are app features for looking at the app, not tests: don't turn them into assertions.

## Working here

- **Before opening a PR (cheap guardrails, not while iterating):** run `scripts/guardrails.sh` (macOS/Linux/Git Bash) or `pwsh scripts/guardrails.ps1` (Windows PowerShell). Requires Bun or Node.js 18+ (no Python), runs the 14 checks in `scripts/guardrails/run.mjs`, and exits non-zero on any failure. Full rule list and conventions live in [`ARCHITECTURE.md`](ARCHITECTURE.md):
  - `scripts/arch-check.sh`: enforces resolved transitive downward crate layers and zero cycles (`cargo metadata`), zero cross-feature deps, core-crate isolation (temporary exceptions in `scripts/arch-check-exceptions.txt`), core/feature `#![forbid(unsafe_code)]` (including `opencode-platform` and `opencode-plugin-spec`), `<= 10` root `.rs` files in `apps/desktop/src/`, `struct App` `<= 94` effective fields (counting through `shell/app_state.rs` and any `Tracked` wrappers), `apps/web` depending directly on `opencode-desktop` with zero duplicated `features/*` deps, zero automated tests (`#[test]`, `#[cfg(...test...)]`, `tests.rs`, `*_tests.rs`, `*_test.rs`, `tests/`), hard `<= 800`-line cap in `apps/desktop/`, `features/`, and hand-written workspace `crates/`, zero `use crate::*;` wildcards in `apps/desktop/src/`, `opencode-feature-*` naming, workspace manifest completeness, a single `anomalyco/rune` rev pin, and CommonJS built-in Psychoscript JS plugins (no ESM `import`/`export`).
  - `scripts/file-size.sh`: repo-wide line-count monitor and 1,500-line ratchet across every tracked `.rs` file under `apps/`, `crates/`, and `features/` (including `apps/web/`, `apps/installer/`, `apps/browser-engine/`, `crates/browser-pane/`, and generated files outside `arch-check.sh` Rule 8); warns `> 800`, errors `> 1500` unless ratcheted in `scripts/file-size-exceptions.txt`.
  - `scripts/folder-shape.sh`: enforces prefix-family subfolders and folder breadth (`> 40` warn, `> 60` error).
  - `scripts/dialog-size.sh`: every dialog takes an `opencode_ui::dialog::DialogSize` preset (re-exported as `session_view::dialog::DialogSize`; `Normal` 480 × 368, `Large` 680 × 600, `XLarge` 880 × 680; `opencode_ui::widgets::{sized, sized_modal}`, re-exported as `crate::widgets` in `apps/desktop`), never its own width or height.
  - `scripts/tables-check.sh`: checks `apps/desktop/src/stories/order.rs` against `STORY_LIST`, `apps/desktop/src/shell/commands/order.rs` against registered built-in commands, `crates/opencode-i18n/locales/rune/*.json` coverage and unknown keys against `en.json`, and `cargo run -q -p opencode-plugin-spec -- --check` against `contract.json`.
  - `scripts/guardrails/{plugin-props,external-open,engine-revision,office-engine-revision,text-clip,private-strings,motion-check}.mjs`: built-in plugin `ui.<node>` props exist in `contract.json`; external opens go through `harness_log`; browser and office engine inputs change only with an `ENGINE_REVISION` / `OFFICE_ENGINE_REVISION` bump; no descender-clipping text layouts; no private hostnames, CGNAT IPs or personal paths in scripts and config files; structural disclosure/motion invariants in `crates/session-view/src/`.
  - `scripts/guardrails/net-trust.mjs`: checks that every native HTTPS request and `wss://` socket trusts the OS root store via `crates/net-trust`, and that every `net_trust::agent_config*()` pairs with `net_trust::build_agent(...)` or `connector_for(...)` so default native TLS clients share one `Arc<rustls::ClientConfig>` (browser requests use browser trust; `features/updater/src/engine.rs` keeps a compiled-in roots retry fallback).
  - `scripts/guardrails/cursor-allow.mjs`: the pointer's cursor follows the official app element by element (the arrow on controls; another cursor only where official's source gives one). Every `.cursor(...)` call, text link (`.link`) and selectable text (`.selectable`) under `apps/`, `crates/` and `features/` is listed in `scripts/cursor-allow.txt` (`path | kind | count | the official line that justifies it`); a call that is not listed, a count that differs and a stale line all fail.
- **Slow / compile checks (run separately):**
  - `scripts/clippy.sh`: zero clippy diagnostics (`-D warnings`) across the workspace and each feature set that compiles different code.
  - `cargo check -p session-view --examples`: keep `session-view`'s standalone examples building.
  - `pwsh scripts/web.ps1 -Check`: checks the `wasm32` browser build (`opencode-web`) and runs `scripts/web-clock.ts` to keep `std::time::Instant` and `SystemTime::now` out of the browser build.
- Fast local loop & profiles: `scripts/dev-fast.sh` / `pwsh scripts/dev-fast.ps1` with Psychoscript JS `--plugin-hot` (see [`docs/fast-builds.md`](docs/fast-builds.md)); macOS `.app` install via `apps/desktop/scripts/dev.sh` (`apps/desktop/scripts/bundle.sh` / `scripts/mac-app`).
- Convention: keep personal paths (`/Users/<real-name>`), tailnet hostnames (`*.ts.net`, except `*.example.ts.net`), real session IDs, and credentials out of code, scripts, and commits.

## Official app

`packages/desktop` is now the OpenCode desktop and WebGPU browser client in `anomalyco/opencode`, replacing the former SolidJS/Electron `packages/app`, `packages/gui-plugins`, `packages/session-ui`, and legacy `packages/desktop` (while shared web tokens, icons, and UI primitives remain in `packages/ui`).

- **Match shared conventions:** when behaviour or styling intersects with shared web tokens/icons or established OpenCode UX, check `packages/ui` and existing Rune behaviour first.
- **Historical parity citations:** existing source comments and `scripts/cursor-allow.txt` entries cite `packages/ui/...` and pre-`#70567` `packages/app/...` / `packages/gui-plugins/...` paths for behaviour and cursor justification; keep those citations intact when maintaining `scripts/cursor-allow.txt`.
- **Don't copy bugs:** keep a difference from historical web/Electron behaviour where the old behaviour was plainly a bug, and document why at the site.

## Explicit state machines

No implicit state machines. Any behaviour with modes or phases is an explicit state machine. Examples: lifecycle, connection and reconnect, streaming, send/queue/steer, drag, popovers and menus, focus, dialogs, quit, update, animation, and request/retry.

- **No encoded state:** don't encode state in combinations of `bool`s, `Option`s, timestamps, counters, `dismissed`/`pending`/`loading` flags or high-water marks.
- **Shape:**
  - One `enum State` whose variants carry only the data valid in that state, so illegal states can't be represented.
  - One transition function, `step(&mut State, Event) -> Effects`. Effects (I/O, timers, redraws, focus moves) are returned for the caller to run, not performed inside the transition.
  - Timers and async completions arrive as events.
- **Official machines:** when the official app has a `*-machine.ts` for the same behaviour, match its states and transitions following the rule above.
- **Touched code:** if you touch code that contains an implicit state machine, convert it in the same change.

## Motion & disclosure invariants

Keep timeline disclosures smooth, clip-clean, and zero-drift across Open, Shutting, and Shut (enforced statically by `scripts/guardrails/motion-check.mjs` and dynamically on PR builds by `apps/desktop/scripts/smoke-app.sh`):

- **Main-axis collapse wrappers & external top padding:** Always build `.h(0.0)` collapse wrappers (`disclosure::body_slot`, `steps-box`, `summary-box`) with `col()`, never `el()` (which cross-stretches children on Frame 0), keep `.clip_soft(0.0)` on the enclosing growth row, and place standalone row `.pt(pt)` outside the folding inner box.
- **Constant external bottom overhangs:** Carry open-state overhang trims (such as a thought's `TRIGGER_INSET - prose_insets().1`) inside `body_slot` so sibling `row_gaps` and external `.pb(...)` stay constant across Open, Shutting, and Shut with zero Frame-0 sibling snap.
- **Stuck-only pinned-end `keep_on_screen`:** When closing a disclosure while pinned at the timeline's end, emit `tx.keep_on_screen(header)` only when `recall::Marks::is_header_stuck(header)` confirms that sticky header (outer or nested) is actually clamped at its `sticky_top` inset; on-screen folds must emit zero `keep_on_screen` requests so `stick_bottom` stays pinned.
- **Flush `Drum` fade pads inside 28 pt triggers:** Set `.pad_y(TRIGGER_INSET)` (`6.0 pt`) on `Drum` inside 28 pt disclosure triggers so its `16 + 2 * 6 = 28 pt` window sits flush inside the opaque `p.bg_base` header with zero top clipping or bottom bleed (keep default `WORD_PAD = 8.0` in 36 pt status lanes).
- **Whole-point virtualized growth & opaque sticky headers:** Pair every animated `.growth(...).virtual_rows(...)` stack with `.whole_rows()` to match outer timeline integer-point stacking, and give every `.sticky_top(...)` header an opaque `.fill(p.bg_base)` (unless explicitly annotated `// motion-check: spacer`).

## Memory & performance guardrails

Keep real OS private memory `<= 200 MB` active (`~100 MB` idle) across Windows `Private WS`, Linux `RssAnon`, and macOS `phys_footprint`. Never fake wins with `EmptyWorkingSet`, throttle interactive spinners/scroll/drag, evict open sidebar tabs into loading spinners (`0 ms` switch — pack and deduplicate instead), or detach live `workspace_panes.browser` panes before tab close. See [`docs/memory-and-performance.md`](docs/memory-and-performance.md) for per-subsystem invariants, `size_of` lock locations, and plugin dormancy contracts.

- **OS allocators & Metal:**
  - Windows uses `std::alloc::System` (`SegmentHeap`, `~1.25×` `Private WS`/heap vs `mimalloc` `~2.07×`); Linux keeps patched `mimalloc` v3.3 (never switch Linux to glibc `System` — `malloc_trim` pauses break 180 Hz frames; measure `RssAnon`, never `VmRSS`, and keep `.trim_c_heap_at_rest(true)` for off-UI C-library arenas); macOS uses `std::alloc::System` (`libmalloc`).
  - Keep allocator choices aligned across all 7 manifests (`apps/desktop/src/main.rs`, `apps/desktop/Cargo.toml`, `apps/desktop-library/src/lib.rs`, `apps/desktop-library/Cargo.toml`, `apps/desktop/layers/base.rs`, `apps/desktop/layers/layers.txt`, `apps/desktop/scripts/layers.py`).
  - Never add persistent `.backdrop_blur()` — on macOS Metal it flips `CAMetalLayer` to `framebufferOnly = false`, disables AFBC, and pins ~42–135 MiB AGX blit slabs (transient overlays only).
- **Hot structs, caches & active sweeps:**
  - Never loosen a 64-bit `const _: () = assert!(size_of::<T>() ...)` lock without measuring peak impact; box cold fields (`Option<Box<*Cold>>`), intern repeated strings, share `Arc` catalogs, and update `retained_bytes()` plus `apps/desktop/src/shell/perf/breakdown/`.
  - Bound every cache and monotonic collection with `shrink_to` hysteresis, remove empty map keys when draining (e.g. `inboxes`), share `Server::agent` behind `Arc<OnceLock<...>>` (`crates/opencode-kit/src/client.rs`) with small `ureq` buffers, and run bounded periodic active sweeps (streaming/animating sessions rarely reach `App::on_rest`).
- **Dormant plugin VMs & instant navigation:**
  - Render persistent chrome natively and keep Command Palette/`/` zero-wake for bundled plugins so idle JS VMs stay asleep; never call full-panel `handle.Refresh()` on hover.
  - Never debounce visible tab switching (`0 ms` on single tap and held repeats) — coalesce only invisible background HTTP/RPC side effects on rapid repeats and cancel abandoned foreground fetches on tab or server switches.
- **Narrow stamps, `Tracked` isolation & `RetainedRegion`:**
  - Gate per-frame systems (`working.sync`, `panels.poll`, `browser.poll`, `browse_bridge.poll`) on narrow structural stamps — never hash coarse `self.transcripts` or `self.sessions` per streaming token, and never poll synchronous `placement()` at 2 Hz on stationary windows (use `App::on_window_placement`).
  - Read cross-session state via `Tracked::untracked`, key row stamps and resolvers on the displayed session (never `active_session_id()`), cap ambient decorative loops at `30 fps` (`AnimRate::DEFAULT_ICON_FPS` / `AMBIENT_FPS`), and restrict `RetainedRegion` to isolated high-frequency leaf islands (never wrap scroll/sticky/input containers).
- **Pre-merge verification checklist** (for changes touching models, transcripts, caches, polls, GPU/surfaces, or plugins):
  1. Run `scripts/guardrails.sh` (or `pwsh scripts/guardrails.ps1`), keeping `struct App <= 94` effective fields (`StateSlots`) and respecting the file-size caps in `## Working here`.
  2. Confirm all 64-bit `size_of` locks hold, no hot struct gained unboxed cold fields, and every new or edited cache has a byte cap, active + rest eviction, and an export-time `shell/perf/breakdown/` entry (strictly separated from off-allocator rows and `memory.residency`).
  3. Confirm zero unwanted `Tracked` invalidations or dormant VM wakes on hot paths, no persistent `.backdrop_blur()`, and no `RetainedRegion` wrapping scroll/sticky/input containers.
  4. Compare OS-native private memory (`Private WS` on Windows, `RssAnon` on Linux, `phys_footprint` on macOS), `heapLive`, and `memory.breakdown` in `opencode-perf-*.json` (never `ReadProcessMemory` untouched non-heap/GPU spans on Windows), and verify rapid `Alt+Down` tab switching stays instant (`0 ms`) with zero stuck lanes or spinners.
- **Pre-release performance regression check (hard rule before production releases):** Before cutting a production desktop release (or when concerned about a `dev` release), run `bun run packages/desktop/perf/pre-release.ts --base-tag <prev-tag> --head-tag <candidate-tag> --thorough` across dedicated local bare-metal macOS and Windows machines (pass `--machines <win>,<mac> --remote-cmd "<cmd>"` to run both in parallel; pass `--quick` for a fast `dev` check; **never** run Strobe on shared CI runners). Block the release on exit code `1` (regression, including `update.full_dll_hashes > 0` on NTFS/APFS or any `worse` series across binary size, update-restart, launch, busy scroll, typing, pane resize, modals, model switch, tab switch, streaming, or idle wakes); re-run on exit code `2` (inconclusive, refused, or skipped required suite).

## Rust best practices

Write low-bloat, allocation-disciplined, strict-provenance Rust across desktop, `wasm32` (`opencode-web`), and sidecars. See [`docs/rust-best-practices.md`](docs/rust-best-practices.md) for full patterns and before/after examples:

- **Compile & codegen:** split `>= 15`-line generic `impl Into/AsRef` entrypoints into thin `#[inline]` shells + non-generic inner functions, erase chunked `<R: Read, W: Write>` engines to `&mut dyn Read` / `&mut dyn Write`, outline slow paths with `#[cold] #[inline(never)]`, `Box::pin` large cold sub-futures, and put `#[track_caller]` on `Index`/invariant helpers.
- **Layout & allocations:** keep `Result<T, E> <= 16 B` and hot enums `<= 128 B` by boxing cold payloads (locking with `#[cfg(target_pointer_width = "64")]` and updating `retained_bytes()` + `shell/perf/breakdown/`), freeze immutable tails to `Box<str>` / `Box<[T]>` / `Arc<str>` / `Arc<[T]>`, reuse buffers via `clone_from` + `shrink_to`, pack optional indices as `Option<NonZeroU32>`, compact via `Vec::retain`, and use lazy `_else` thunks.
- **Strings & Serde:** skip `format!` on lookup keys and hot builders (use tuples, `Display` adapters, and single-pass `Cow<'_, str>` fast scans), use ASCII byte `eq_ignore_ascii_case` fast paths while preserving Unicode parity, stream `serde_json::to_writer`, call `T::deserialize(&val)` without cloning `Value`, and mark borrowed wire `Cow<'de, str>` fields `#[serde(borrow)]`.
- **Loops, maps & math:** narrow slices once before loops (`chunks_exact`), drain `try_recv()` channels in bounded batches before mutating `Tracked<T>`, use `FxHashMap`/`FxHashSet` + `.entry()` on trusted internal keys (`SipHash` `HashMap` on untrusted inputs), use `select_nth_unstable*` / `sort_unstable*` only with deterministic tie-breakers, prefer `x * x` over `powi(2)`/`powf(2.0)` and `[u8; 256]` LUTs over byte ladders, cache launch `env::var_os` flags in `OnceLock`, and use `rune::time::Instant` (never `std::time::Instant` in `wasm32`).
- **Locks & filesystem I/O:** lift `.lock()` / `.read()` / `.write()` into standalone `let` bindings outside `if let` / `while let` / `match` headers, swap and `drop` heavy collections outside locks, prefer OS `Mutex` + RAII unwind guards + Reserve-First over spinlocks, check `#[must_use]` `flush()` results (`let_underscore_must_use`), use `DirEntry::file_type()` + caller scratch buffers, preserve `O_NOFOLLOW | O_NONBLOCK` / `FILE_FLAG_OPEN_REPARSE_POINT` (+ component-wise parent walks) symlink safety, and respect `ENGINE_REVISION` / `OFFICE_ENGINE_REVISION` sidecar input hashes.
- **Unsafe & FFI:** keep `#![forbid(unsafe_code)]` in core/feature crates; in platform/FFI code use `.addr()` / `.wrapping_byte_add()` / `without_provenance*` / `ptr::from_ref` (never `usize` round-trips), `&raw const` / `&raw mut` place projections, `read_unaligned`, full-slice `.as_mut_ptr()`, `u8` FFI bool out-params, and immediate `OwnedFd` / Win32 RAII handle wrappers.
