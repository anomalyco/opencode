# Numbered-tab CPU profile

For the later 80 ms / 174 MB project-inventory spike and its paired measurements, see
[Worktree-heavy session switching](tab-switch-worktrees.md).

Generate the deterministic workload, then run the real desktop keyboard handler and frame loop:

```sh
bun perf/tab-switch.mjs /tmp/tab-switch.json
cargo run --profile perf --features frame-profile --bin opencode-desktop -- \
  --profile-tabs --snap unused.png --fixture /tmp/tab-switch.json --tab-layout horizontal
```

Use the same machine, build profile and fixture for both revisions. The profile opens no window and contacts no server. It starts with three hydrated, cached transcripts of 480 messages each: 40 user turns, completed Code Mode calls with large outputs, edits and Markdown.

JSON lines report the first frame, an initial 1→2→3 pass, and eight warm 1→2→3 passes (the historical measurements below used two). `update_ms` measures shortcut dispatch through the completed CPU frame; `layout_ms` and `text_ms` are Rune's wall-clock phase counters. `allocs` and `alloc_mb` are thread-local allocator deltas. `time_to_visible_ms` means CPU-ready-to-paint, not compositor presentation; the benchmark verifies the selected session is visible after that frame. The in-process page lane counts requested message reads without network latency.

Offline-copy lines separately measure the serialization normally done by the persistence poll on the first visit to a settled session. Fixture mode disables persistence, so these costs are **not** included in frame timings.

## Path traced

- Numbered shortcut → navigation order → `select_tab` → `open` → `begin_open`/`open_now`.
- A cold open commits the destination immediately, holds the previous page up to 150 ms, then paints the result or loading state. An already-received transcript previously cleared that hold immediately unless its thumbnails weren't ready.
- `open_now` restores the composer, settles scroll, wakes required plugins and queues metadata requests. The memory-reclaim switch hook only trims decoded images; it does not discard open-tab transcripts.
- The page pool holds 12 entries / 64 MiB. Previously every foreground tab selection requested a page even if the same page was cached.
- The view rebuilds its session region for the selected route. Timeline projections and group hashes now keep 16 sessions, enough for this three-tab workload. Rune's mounted row memos are commit-scoped, so unmounted rows are not a retained tab page.
- The persistence poll saves up to 200 messages / 2 MiB for offline reading. Its previous encoder first serialized all 200, then repeatedly serialized shorter suffixes until they fitted.

## Measured result

Same Mac, `perf` profile, 1280 × 820 points at 2× scale; original pre-fix baseline `338bfbea5` against the reviewed change rebased onto `379526b52` (including the streaming performance changes and Rune bump). This is a historical before/current-after comparison, not an isolated measurement of the review fixes. All three tabs contain 480 messages. Raw per-switch measurements, in execution order: [before](tab-switch-before.jsonl) and [after](tab-switch-after.jsonl).

All six warm switches finish below the 8 ms target: 3.61–4.28 ms, versus 41.53–43.32 ms before. The mean is 3.86 ms versus 42.46 ms. Warm layout falls from 10.00–10.66 ms to 0.74–0.99 ms; warm text shaping is zero in both runs. Allocation counts fall from roughly 192,000 to 18,500 per switch, and allocated bytes from roughly 50 MiB to 4.9 MiB. Requested message reads fall from one to zero.

The first visit to each hydrated transcript takes 18.63–23.50 ms, versus 46.57–51.46 ms. These are cold **view** mounts, not network loads or process-start-to-window measurements. The initial `first` sample is Home and is not a transcript-load measurement.

Offline-copy encoding allocates 8.51 MiB instead of 111.97 MiB. The suffix encoder retains slightly more history inside the same 2 MiB budget: 2,092,437 encoded bytes instead of 1,969,304. It takes 0.20–0.26 ms here versus 1.93–2.95 ms before, measured separately from frames.

The largest change is preserving measured row heights when reopening a bottom-pinned tab, and using a half-viewport overscan instead of the generic minimum of 32 mounted rows. A large reply can span several screens: rebuilding 32 such rows on each switch was expensive. The bounded recall cache now seeds the remounted list. Only resting prose rows supply seeds, keyed by source identity, their own text, layout/font/scale/detail/knobs, row-local disclosure and code-wrap overrides. Folding tools, prompts, footers and Working rows use Rune's ordinary estimates. Streaming, paced and settling text supplies no seed. A seed is usable only when the drawn width/height matches its layout target, so an interrupted growth spring cannot become a resting measurement. Last-drawn rectangles are never cleared or replaced when content changes: reading anchors remain available between commit and paint. Fingerprints are evaluated only for the bounded set of measured rows.

Resident transcripts bypass the thumbnail-dependent opening hold. Only already server-synced resident transcripts on a healthy connection can skip a matching explicit-open page read. Speculative and SQLite previews paint immediately but always reconcile through an explicit read; a matching cached page merges into an unmerged copy. Both disconnect and reconnect clear cached pages. Explicit reads cannot be swallowed by an in-flight speculative read, nor can late speculative responses rewind a server-synced transcript. Incoming explicit pages also update resident inactive transcripts; replacing their history never settles another tab's scroll.

This CPU profile does not measure GPU presentation, image-heavy tabs, live-server reconnect races or scrolled-up tab restoration. Those remain manual app checks.