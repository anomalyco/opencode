# Worktree-heavy session switching

## Reproduce the missing project workload

The original transcript-only profile missed the reported spike. Three 2,016-message
transcripts with 1,500 sidebar sessions but no projects took 3.58–4.43 ms and 5.14–5.43 MiB
per warm switch. Replaying large transcripts with plugins also stayed fast. Neither result
explained the live app.

A CPU sample from build `0.0.0-dev-535`, symbolicated with its UUID-matched build artifact,
showed this hot path:

```text
tick::poll
  plugin_host::runtime::lifecycle::poll
    watch::fire_watched
      session::session_version_for
        project_exactly_at
          has_worktree_at
            project_sandboxes -> Vec<String>::clone -> String::clone
```

The fixture had no projects, so it never entered that path. Adding a project with 300
worktrees and a usage update on each switch reproduces an 80 ms / 174 MB frame.

```sh
bun perf/tab-switch.mjs /tmp/tab-switch.json 2016 300
cargo run --profile perf --features frame-profile --bin opencode-desktop -- \
  --profile-tabs --profile-plugins --profile-events --snap unused.png \
  --fixture /tmp/tab-switch.json --tab-layout horizontal
```

The optional generator arguments are messages per tab and worktrees per project. Use
`1349` instead of `300` for the larger stress case. The fixture has 1,500 sessions, three
hydrated transcripts, Markdown/code blocks, large Code Mode outputs and edit tool inputs.
`--profile-plugins` boots the normal plugin host (17 plugins in these runs).
`--profile-events` delivers a `session.usage.updated` event through the app's event handler
during each measured switch. This invalidates the session catalog as usage updates do live.
The workload line reports parsed counts, so a malformed project fixture cannot silently
turn a worktree profile into a transcript-only profile again.

## Paired results

Same Mac, `perf` build, 1280 × 820 points at 2× scale, 24 warm switches after the initial
1→2→3 pass, with eight settling frames between switches. Before is `20191d3a1` plus the
profiler; after applies this change on that same base. The small baseline was measured
by temporarily removing only this change's production edits, then restoring them for
the after run. Each number below is a median except where labelled as a range.

| Measure | Before | After |
|---|---:|---:|
| 300 worktrees: CPU frame | 80.86 ms | 6.14 ms |
| CPU frame range | 79.10–82.51 ms | 5.79–7.05 ms |
| Allocation requests per frame | 166.21 MiB | 6.80 MiB |
| Poll | 68.50 ms | 1.66 ms |
| View | 8.24 ms | 1.71 ms |
| 1,349 worktrees: CPU frame | 344.52 ms | 7.19 ms |
| CPU frame range | 339.99–389.18 ms | 6.29–7.53 ms |
| Allocation requests per frame | 723.34 MiB | 6.80 MiB |

Raw synthetic measurements: [before](tab-switch-worktrees-before.jsonl),
[after](tab-switch-worktrees-after.jsonl),
[stress before](tab-switch-worktrees-stress-before.jsonl),
[stress after](tab-switch-worktrees-stress-after.jsonl).
No private transcript or live-process dump is included.

## Keep only measured changes

1. **Index worktree membership at inventory changes.** Every watched session previously
   cloned and scanned the project's sandbox list. Both the listed inventory and global
   sandbox store now keep an index. In the large case this alone reduced median watcher
   time from 240.75 ms to 3.50 ms, and total allocation from 723.34 MiB to 7.51 MiB.
   Total frame time was still 117.12 ms: the view remained expensive.
2. **Remove quadratic worktree-list deduplication.** The header builds the same inventory
   union as a picker. Indexing duplicate candidates reduced the large-case median frame
   to 10.22 ms. List order and first spelling are preserved.
3. **Share catalog versions across plugin watchers.** Four watchers were calculating the
   same full-session snapshot. One bounded snapshot, keyed by the existing tracked input
   identities/versions and server, reduced watcher time to 1.94 ms. Each plugin still keeps
   its own notification history, and transcript-only changes retain their dirty-session path.
4. **Look up exact header worktrees directly.** An exact directory is necessarily the longest
   containing worktree. Returning its server spelling avoids rebuilding a picker list;
   subdirectories retain the longest-containing fallback. This brought the large case
   below the 8 ms target for every measured warm switch.

The directory index folds ASCII case and separators only to select candidates. It then
uses the existing `path::same` comparison, preserving Unix case sensitivity and Windows/UNC
matching; hash collisions cannot become false matches. Replacement, removal and append
update the index alongside its owned directory list. The ordered union similarly verifies
candidate equality before removing a duplicate.

## Attribution and limits

### Integration with newer `dev`

The branch subsequently integrated `29d4326e2`. PR #2441 already supplied a per-window
shared session sweep with broader invalidation inputs, so the merge keeps that implementation
and removes this branch's duplicate snapshot. The paired results above remain the original
same-base experiment, not an isolated comparison against the newer `dev`.

The newer viewport-width seed key initially raised this replay to 24.74 ms / 24.84 MiB
median. A second control run reproduced the allocation increase (16.21 ms / 24.84 MiB).
Reading the host frame eagerly alongside the scroll viewport, rather than only in the
missing-scroll fallback, retains its layout dependency across mounts. The actual viewport
column width stays in the key, preserving resize invalidation. With that change and no
diagnostic printing, the final integrated replay is **7.19 ms / 6.62 MiB median**, with
**6.05–8.29 ms** warm frames. This meets the median target, but not the original every-frame
under-8-ms result. Raw final samples: [integrated replay](tab-switch-worktrees-merged.jsonl).
All three required checks passed again after integration. The 1,349-worktree case above
was measured before integration and has not been rerun on this newer base.

`Runtime::key` enqueues input; actual dispatch happens inside `frame`. The profiler scopes
`select_tab`, `poll` and plugin watchers at their real call sites. Scope triples are
milliseconds, allocation count and allocated bytes. Scopes and Rune phases overlap
inclusively: do not add them together. Phase allocation arrays follow Rune's phase order.

These are CPU-ready-to-paint measurements, not compositor presentation or retained heap.
The in-process page cache reported zero message reads on measured switches. Fixture mode
disables persistence; offline-copy encoding is reported separately. The replay injects
usage events, not a network SSE stream or token-by-token tool output. Image-heavy tabs,
reconnect behavior, GPU time and scrolled-up restoration were not measured here.

The transcript/projection/Markdown-cache hypotheses did not explain the captured live
sample. The integrated patch also preserves a layout dependency for the newer row-height
key; it does not change transcript, Markdown or page-cache retention policy.

## Verification

- `cargo check --bin opencode-desktop`: passed.
- `cargo check -p session-view --examples`: passed.
- `bash scripts/guardrails.sh`: all 11 passed.
- Both fixture sizes ran through the real app's diagnostic frame loop; no automated tests
  were added or run, following repository policy.
