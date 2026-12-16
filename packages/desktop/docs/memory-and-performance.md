# Memory & performance invariants

Per-subsystem reference companion to `AGENTS.md` (`## Memory & performance guardrails`). Keep live OS private memory `<= 200 MB` active (`~100 MB` idle) across Windows `Private WS`, Linux `RssAnon`, and macOS `phys_footprint` without faking wins (`EmptyWorkingSet`), throttling interactive spinners/scroll/drag, evicting open sidebar tabs into loading spinners, or detaching live `workspace_panes.browser` panes before tab close.

## OS allocators & Metal

- **Cross-platform manifest alignment:** Keep allocator configuration aligned across all 7 files so standalone, packaged DLL, and `code_layers` builds stay consistent:
  - `apps/desktop/src/main.rs`, `apps/desktop/Cargo.toml`
  - `apps/desktop-library/src/lib.rs`, `apps/desktop-library/Cargo.toml`
  - `apps/desktop/layers/base.rs`, `apps/desktop/layers/layers.txt`, `apps/desktop/scripts/layers.py`
- **Windows (`std::alloc::System` / `SegmentHeap`):**
  - Active and maintenance sweeps run `HeapOptimizeResources` off the UI thread (`optimize_windows_heaps_bg`, `AtomicBool`-guarded, ~85 s shared cooldown across active & maintenance sweeps, without `HeapCompact`).
  - All-windows-idle `App::on_rest` runs synchronous `HeapOptimizeResources` followed by `HeapCompact` (`apps/desktop/src/lib.rs`, `purge_free_pages`).
- **macOS (`std::alloc::System` / `libmalloc`):**
  - Cap auxiliary plugin windows to 2 Metal drawables (`apps/desktop/src/plugin_host/aux_windows/host.rs`); main windows keep 3.
  - Never add persistent `.backdrop_blur()`: any rendered `backdrop_blur` flips `CAMetalLayer` to `framebufferOnly = false` (disabling AFBC lossless compression across drawables) and opens `MTLBlitCommandEncoder` (pinning ~42–135 MiB Apple Silicon AGX blit slabs). Restrict to transient overlays (e.g. file-drag dropzone).
- **Linux (patched `mimalloc` v3.3):**
  - Keep patched `mimalloc` (`MADV_DONTNEED`, `250 ms` purge delay, `16 KiB` initial commit, `MADV_NOHUGEPAGE`). Do **not** switch Linux to glibc `System`: `malloc_trim` pauses break 180 Hz frames.
  - Measure `RssAnon` (`anonymous_resident`), never `VmRSS`, for overhead triggers.
  - `PeriodicPurgeGate` (`apps/desktop/src/shell/memory_reclaim/sweep.rs`) deduplicates periodic UI-thread `mimalloc` purges (`mi_collect`) across windows.
  - Off-UI-thread glibc `malloc_trim(0)` for C libraries (Mesa/Vulkan, GLib/GIO, fontconfig) runs via Rune's `.trim_c_heap_at_rest(true)` (`apps/desktop/src/lib.rs`).

## Hot struct packing & compile-time `size_of` locks

Preserve every 64-bit `const _: () = assert!(size_of::<T>() ...)` lock below (never loosen without measuring peak memory impact):

- `crates/opencode-kit/src/model/session.rs`: `SessionInfo == 136`, `SessionCold == 24`, `SessionRare == 32`, `SessionMetadata == 8`.
- `crates/opencode-kit/src/model/mod.rs`: `ProjectIcon == 48`, `Part <= 40` (`Part::Tool(Box<ToolPart>)`), `ToolPart == 56`.
- `crates/opencode-kit/src/model/parts.rs`: `Parts == 40`, `PartGens == 16`.
- `crates/opencode-kit/src/model/intern/table.rs`: `Bucket<Box<str>> == 16`.
- `crates/opencode-kit/src/model/assistant.rs`: `Assistant <= 160`, `Message <= 168`, `Notice <= 136`.
- `crates/opencode-kit/src/model/tool/`: `ToolPayloadInner <= 192` (`mod.rs`), `ToolSummary <= 112` (`summary.rs`), `InputScanResult <= 56` (`input.rs`).
- `crates/opencode-kit/src/model/catalog.rs`: `Model <= 128`.
- `crates/opencode-kit/src/model/transcript/append_proof.rs`: `TextAppendTracker == 8`.
- `crates/session-view/src/timeline/mod.rs`: `RowSpec <= 64`, `RowContent <= 32`, `TurnRow <= 64`.
- `crates/session-view/src/tools/execute.rs` & `crates/session-view/src/turn_diff.rs`: `FlatCall <= 48`, `TurnDiffFile <= 56`.
- `crates/terminal/src/`: `RenderedCell == 16` (`types.rs`), `Grapheme == 4` (`grapheme.rs`).
- `crates/browser-pane/src/tools/diagnostics.rs`: `NetworkHop == 136`.
- `crates/opencode-code-view/src/highlight/mod.rs`: `PackedSpan == 12`.

Packing, sharing & collection rules:

- Box cold fields (`Option<Box<*Cold>>`), intern repeated strings (`InternedStr`, `InternedDir`, `InternedToolName`), and pack cold off-viewport messages into zstd chunks.
- Share `Arc` metadata, catalogs, and `Arc<PackedPaths>`; hold `Weak<PackedPaths>` in `features/files/src/link_tip.rs` (`Scope`) so closed catalogs release cleanly.
- Bound every cache and monotonic collection (`ServerData::sessions`, `inboxes`, review `full_texts`, `TurnDiffs`, `TabDiagnostics`, `ParsedCache`, `MediaStore`, `PromptHistory`, `session-view` TLS caches, plugin JS caches) with explicit entry/byte ceilings, active + rest eviction, and `shrink_to` hysteresis; remove empty map keys when draining (e.g. `inboxes`).
- Share `Server::agent` behind `Arc<OnceLock<...>>` (`crates/opencode-kit/src/client.rs`, never clone an unshared `OnceLock`) and keep `ureq` buffer sizes small.
- Update `retained_bytes()` and `apps/desktop/src/shell/perf/breakdown/` whenever you box or add heap fields.

## Plugin VMs, dormancy & native triggers

- **Native triggers & wake avoidance:**
  - Render persistent chrome in native Rust (`context`/`details` `session.header` triggers interleaved via `slot_with_orders`, native `PerfPanel`), waking JS VMs on click; keep narrow/mobile drawer triggers waking on narrow entry / `MoreEvent::Open`.
  - Keep Command Palette and `/` zero-wake for bundled plugins via `apps/desktop/src/plugin_host/bridge/command_flags.rs` (`NativeFlag`).
  - Lazy-load cold plugin sub-modules via cached `require()`; never call full-panel `handle.Refresh()` on mouse hover (use native hover props or memoized subtrees).
- **Dormancy sweeps, bytecode & image lifecycle:**
  - Sleep at most 1 VM per sweep (`20 s` active cadence, `45 s` cold threshold in `apps/desktop/src/plugin_host/runtime/dormant_sweep/warmth.rs`).
  - `Precompiler` (`apps/desktop/src/plugin_host/runtime/precompile.rs`): maintenance evicts unused `State::Ready` bytecode while retaining queued `Wait::Next` entries; full rest evicts **all** ready bytecode.
  - Pin drawn plugin images during maintenance dehydration, and call `Script::close_completions()` on teardown.
- **Per-plugin dormancy contracts:**
  - **`ssh` / `wsl` (`ServerSource`) & `pairing` (`keepScreenActive`):** boot `app_half`-only when a cached dormant record exists and frame 0 needs no UI; run legacy setting migrations **before** `app_half::ensure`; do not let long-lived `Process.Spawn` tunnels pin window VMs (`app_half_busy` stays intact); gate `server_cover` wakes strictly on sources declaring `"cover"`.
  - **`updater` (`plugins/updater/app.js`):** stay alive on macOS zero-window (`ensure_menubar_halves`, `MENUBAR_EPOCH` + dormant `menubar_sig`, `InstalledNoticeState` dedup).
  - **`usage`:** preserve `model_badges` and `go_usage` across `Sleep` with `(server_id, composer_directory)` scoping, authoritative clear on wake, and cleanup on `dormant::forget` / `StartFailed` / reload.
  - **`goal` (`GoalDormancy`):** guard with `composer_pill_fresh`, `reconnect::down` gate, `10 min` (`600 s`) TTL, and pre-reconnect `goal.changed` discard.
  - **`browser`:** keep `has_native_browser_tabs` pinning `browser` while live browser tabs exist.

## Tab switching (`Alt+Down`), `Pages`, hover & reconnect

- **Zero-debounce visible switches:**
  - Never debounce visible tab switching (`0 ms` on single tap and held repeats).
  - On `OpenMode::RapidRepeat`, coalesce only invisible background HTTP/RPC side effects (`PendingRouteSideEffects`, `100 ms` keyed wake in `apps/desktop/src/session/meta/open.rs`) while keeping `window_opened(id)` synchronous before `open_page`, restoring on Escape (`cancel_open`), and gating `session_status.poll` while armed.
- **`Pages::set_active` lane hygiene:**
  - Cancel unstarted abandoned `Lane::Foreground` jobs (preserving `had_resident` as `Lane::Resident`) and drop abandoned transient retries on both native and `wasm32`.
  - Clear stale `LaneHealth::Stalled`, clear `Pages::set_active(None)` on server switch, and re-check `active_session` before `prepare_images` on worker threads.
- **Hover & reconnect pacing:**
  - Route hover prefetches through `HoverPrefetch` (`120 ms` untracked debounce) + `tx.live_only()` scroll-hover suppression.
  - Reconnect the active tab first and stagger background tabs via `BgPacer`.

## `MediaStore`, `MdStore` & animated media

- **Maintenance vs active/rest budgets:**
  - Quiet maintenance runs `trim_maintenance`, dehydrating cold pixels down to `REST_PIXEL_BUDGET` (`4 MiB`) and evicting off-tab `ref_bytes` down to `REST_REF_BYTES_BUDGET` (`4 MiB`) with `protect_frame = true` while pinning hot transcript refs, cold-packed user message IDs (`ColdChunk::user_ids`), sibling windows' visible tabs, `opening`, `viewing_pin`, active `inboxes`, composer `AttachQueue`, and offline fixtures (`can_refetch == false`) so Copy/Save/drag/lightbox stay instant (`md_bytes` stays `full_rest`-only; cold-packed off-viewport tool attachments refetch on unpack when `can_refetch == true`).
  - `trim_active` enforces active byte budgets (keeping `REF_BYTES_BUDGET` / `GLOBAL_REF_BYTES_BUDGET` at `24 MiB` on arrival and `PARKED_REF_BYTES_BUDGET` at `1 MiB`), 30 s `SweepMode::Active` follows with refs-only `trim_active_ref_bytes` when refetchable `ref_bytes` exceed `4 MiB` (active) / `1 MiB` (parked) with explicit visible-tab pins and `protect_frame = true`, `on_tab_switch` dehydrates departing-tab pixels down to `TAB_SWITCH_PIXEL_BUDGET` (`4 MiB` local / `8 MiB` global), and evicted pixel/blob batches drop off the UI thread via the shared `bg-drop` worker (`opencode_ui::drop_off_ui`).
- **Tab-switch & pin invariants:**
  - Never squeeze the incoming tab in `on_tab_switch()` (run after `show_draft()` on same-server switches so the incoming tab's composer queue, transcript, and inbox are pinned with `protect_frame = false` and `PeerScope::ParkedOnly`, skipping the pin walk when under budget with no `Fetched::Ready` entries, and skipping on `OpenCommit::KeepMotion` draft sends); on tab close, clear cold chunks + shared tool-part `Arc` clones and offload transcripts before `trim_media_after_tab_close`, and offload review/files sessions, evicted pages/bridges, and detached `USER_FILES` blobs via `bg-drop`.
  - Guarantee `>= 1` prepared image on 2×/3× DPI, preserve `last_frame` on `RefSlot::Held`, use `enum ViewingPin`, and pin composer `AttachQueue` hashes in `prune_orphaned_ready`.
- **`MdStore` & animated streaming:**
  - Bump `MdStore::version` on `rest()` demotions/drops, `trim_rest()` drops, cancelled in-flight decodes, and `Slot::Failed` clears so `.link_favicon_key` never pins stale globes.
  - On native, stream animated images whose **estimated decoded animation footprint** exceeds `4 MiB` (`STREAM_ANIMATIONS_OVER_BYTES`) via `StreamMotion`.

## Timeline, `Tracked` isolation, Markdown & `RetainedRegion`

- **`Tracked` isolation & displayed-session keying:**
  - Read cross-session state via `Tracked::untracked` (`TimelineHost::more_above`) and skip no-op `Tracked` mutations.
  - Key both row stamps (`stamp_cache`, `KEPT = 8`) and all media/video/gallery/audio/code-link resolvers on the displayed session (`&t.session`), never `active_session_id()`.
- **Scoped stamps & Markdown:**
  - Never probe `code_block_lang("ui")` in shared stamps (wakes dormant `rune-ui`); scope `shell_output_version` to `Calls`/open `Group` and `now_minute_ms` to `TurnFooter`.
  - Thread `TextAppendProof` into `text_scan` and `StreamSourceKey`, enforce `validated_through` + `TRIM_EPOCH` in `table_fmt::stream_cache`, and wire all four `rune-kit` Markdown link `*_key` callbacks (`on_link_key`, `link_help_key`, `on_link_secondary_key`, `link_favicon_key`).
- **`RetainedRegion` leaf islands:**
  - Use `RetainedRegion` only for isolated high-frequency leaf islands: native `PerfPanel`, live terminal grid (`features/terminal-surface/src/retained.rs`, with `Weak<TerminalSnapshot>` ABA guard and a11y fallback), and plugin `window.bottom` / `window.right` edge slots (`apps/desktop/src/plugin_host/ui/window_slots.rs`).
  - Never wrap `session`, `timeline-area`, `timeline-fade`, or `composer-dock` (`scroll`/`virtual_rows`/`sticky`/`input` disable `keeps_windows`).
- **Animation cadence:**
  - Cap ambient decorative loops at `30 fps` (`rune::AnimRate::DEFAULT_ICON_FPS` / `AMBIENT_FPS` in `apps/desktop/src/plugin_host/ui/titlebar_pill_attention.rs`); never throttle interactive spinners, scroll, or drag.

## Subsystems & quiet polls

- **`browser-rpc` & `net-trust`:**
  - Keep `browser-rpc-attach` stacks at `1 MiB` in release (`2 MiB` in debug, `apps/desktop/src/surfaces/browser/rpc/workers.rs`) and initialize the OS trust store on `net-trust-init`.
  - Idle-prune only text-only offscreen attachments with `GrantOnDispose::PreserveServerHeld` (never clearing another desktop's `Held` grant) and preserve `CdpEventBarrier` ordering.
  - Pair every `net_trust::agent_config*()` with `net_trust::build_agent()` / `connector_for()` so default native TLS clients share one `Arc<rustls::ClientConfig>` (enforced by `scripts/guardrails/net-trust.mjs`; explicit exceptions are browser requests using browser trust and the updater's compiled-in roots retry fallback in `features/updater/src/engine.rs`).
- **`terminal-surface` (`features/terminal-surface`):**
  - Keep the active workspace plus 4 MRU background workspaces (`MAX_MOUNTED_BG_WORKSPACES`) mounted, idle-detach older hidden server-backed PTYs after `90 s` (`IDLE_DETACH_SECS`), and keep `persist::CACHE` hash-only (`BatchRow::Keep`).
- **`ReviewPane` (`features/review`):**
  - On maintenance/rest (and closed-panel `!review_visible` 30 s active sweeps with `MAINTENANCE_SESSIONS_CLOSED_CAP = 0`), drop inactive heavy diffs off the UI thread (`bg-drop`) while pinning active `full_texts`, 1 `CachedReview` snapshot, and pending fetches, sharing `Arc<[ReviewFileMeta]>` / `Arc<[String]>` (`SharedSlice`), and preserving open-tab navigation state (`active_path`, tree expansion, narrow open files).
- **Office (`crates/office-preview` / `features/office`):**
  - `crates/office-preview`: lazy `16 MiB` decoded-RGBA media LRU (`DECODED_IMAGE_CACHE_BYTES`) and process-wide `WeakBlob` shared fonts.
  - `features/office`: `32 MiB` global host bitmap cap (`MAX_TOTAL_BITMAP_BYTES`) and `Doc::bytes` retained for sidecar crash recovery.
  - Only quiet maintenance gates on `!office::is_open()` (`apps/desktop/src/shell/memory_reclaim/maintenance.rs`); the registered `office.rest` callback (`apps/desktop/src/surfaces/office.rs`) runs unconditionally on full rest so open documents release off-page bitmaps.
- **`opencode-storage` (`crates/opencode-storage`):**
  - Set SQLite `CACHE_SIZE_KIB = -512` + idle `PRAGMA shrink_memory`; clear FTS5 writer `IndexCache` hash maps only on writer `IdleHeapStep::Collect` and `Cmd::ShrinkMemory` (never per-batch `Outcome::Empty`).
  - In `crates/opencode-storage/src/cache.rs`, `trim_cold` evicts **only clean, unguarded documents**, skipping dirty or `DocGuard`-pinned documents and preserving the `JustLoaded` one-pass grace window (runs on full rest, 5-minute maintenance, and once on `SweepMode::Active` after `60 s` uptime).
- **Quiet polls & timers (`apps/desktop/src/shell/tick_cadence.rs`):**
  - Gate per-frame systems (`working.sync`, `panels.poll`, `browser.poll`, `browser_rpc.poll`) on narrow structural stamps — never hash coarse `self.transcripts`/`self.sessions` per streaming token.
  - Gate background polls via `PollCadence`, `SettingsGate`, and `BgServerCadence` without starving `App::on_rest` or delaying interactive pickers, `browser_rpc`, `rune_mcp`, `egg`, or `message_nav`.
  - Gate `NOW_SECOND` via `SecondClockState` and window placement via `App::on_window_placement` (wired with `.on_placement(App::on_window_placement)` in `apps/desktop/src/lib.rs`, never polling synchronous `placement()` at 2 Hz on stationary windows).

## Telemetry & live-scan hygiene

- **`apps/desktop/src/shell/perf/breakdown/`:** Keep strictly export-time, `Tracked::untracked`, `&'static str` keys, deduplicated across shared `Arc`/`Rc` and `Script::allocated_bytes_dedup()`, and using lock-free per-`TabSurface` atomics for CPU browser frames.
- **Off-allocator & residency separation (`shell/perf/breakdown/` / `shell/perf/residency.rs`):** Keep off-allocator rows (`native.storage.sqlite`, `app.office.shared_surfaces`) and `memory.residency` (`TrackingState` off by default) strictly separate from `heapLive` and OS RSS.
- **Plugin dep-stamp measurement (`apps/desktop/src/plugin_host/ui/dep_stamps.rs`):** Off by default (`--plugin-dep-stamps` or `OPENCODE_PLUGIN_DEP_STAMPS=1`). The off path is one relaxed atomic load per dep: no clock, allocation or thread-local access. Tables are fixed statics keyed by `#[track_caller]` location and dep kind; never key them by dep payload (session IDs, paths, text). A perf export writes them as `pluginDepStamps`; perf panel `Clear` resets them.
- **Windows live scans:** Never call `ReadProcessMemory` on untouched non-heap/GPU spans during live scans (it faults demand-zero WDDM shadow pages into `Private WS`).
