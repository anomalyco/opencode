# Diagnostic Capture (`.runecap` v1), Inspect Socket v2 & Fixture Replay

OpenCode (Rune) adopts Rune's observed diagnostic capture format (`.runecap` v1), `--inspect-socket` v2 transport (including same-user Windows named pipes), off-UI encoding with fast interval-preserving trimming (`anomalyco/rune#4747`, `anomalyco/rune#5009`), and controlled fixture replay contract.

## Built-in command: `diag.save_capture`

Open the command palette (`Cmd+K` / `Ctrl+K` or `Cmd+Shift+P` / `Ctrl+Shift+P`) and run **Save diagnostic capture** (native desktop builds only; omitted on `wasm32`).

- **Strict privacy by default (`PrivacyPolicy::Strict`):** Snapshots observations on the UI thread via `rune::rewind::capture::prepare_from_runtime` with `PrivacyPolicy::Strict` and `window_label: None`, verifying `cap.privacy.is_strict()` before leaving the UI thread and again after encoding. Raw prompt text, element labels, tooltips, descriptions, selected text, dynamic/unmarked element keys, full element paths, secure input values and node names, pre-routing IME/keyboard `WindowEvent` payloads, and external network/IPC payloads are excluded at ingestion time rather than redacted after export.
- **Off-UI-thread encoding & interval-preserving truncation:** A transient `"runecap-encode"` worker runs `rune::rewind::capture::encode_runecap` within Rune's default `512 KiB` byte budget (`DEFAULT_CAPTURE_MAX_BYTES`), using zero-DOM streaming JSON byte counting, proportional trimming that preserves compact `perf_observations` and `frame_intervals` ahead of heavy timeline history, and single-buffer BLAKE3 packing (`RUNECAP\0`, 68-byte binary header, schema v1). The unencoded `Runecap` is dropped before the OS Save dialog opens so `Phase::Picking` holds only `<= 512 KiB`. If entries are evicted from the `Rewind` ring or trimmed to fit the budget, the completion toast and bundle `truncation` report list the exact machine-readable `TruncationReason` codes.
- **Safe off-UI-thread disk I/O:** The encoded `.runecap` buffer writes on a transient `"runecap-save"` worker thread to a sibling `.part` file (`create_new(true)` with a process-wide monotonic sequence counter) followed by an atomic rename (retrying transient Windows `ERROR_ACCESS_DENIED` / `ERROR_SHARING_VIOLATION` locks). Unwind-safe drop guards clean up `.part` files and wake the event loop if either worker unwinds. If `.runecap` had to be appended to a filename lacking that extension and that destination already exists, saving fails instead of silently overwriting a file the OS Save dialog never confirmed.
- **Zero extra idle overhead:** `apps/desktop/src/shell/diag/capture/` allocates no `Rewind` ring buffer, continuous `CaptureRecorder`, worker thread, or timer while idle. On each drawn frame, `on_frame_drawn` only increments a `Cell<u64>` counter and checks a `FrameHandoff` enum. **Settings › Developer › Rewind** (`crate::glitch`) is opt-in and off by default (`60 s`, up to `24 MB` once enabled in Settings or by the first `⌘⇧⌥R` / `Ctrl+Alt+Shift+R` press), and `diag.save_capture` reuses that already-attached `Rewind` handle non-destructively; when Rewind is turned off, it writes a strict semantic snapshot with `0` timeline frames.

Inspect or diff saved captures offline with `rune-cli`:

```bash
rune capture inspect opencode-capture-20261209T120000.runecap
rune capture diff before.runecap after.runecap
```

## Live inspector socket (`--inspect-socket` v2)

Native `opencode-desktop` builds link `rune/tooling`, enabling Rune's newline-delimited JSON-RPC 2.0 v2 inspector endpoint (strict superset of v1):

- **macOS / Linux:** `--inspect-socket /path/to/opencode.sock` (Unix domain socket)
- **Windows:** `--inspect-socket \\.\pipe\opencode-inspect` (same-user local named pipe guarded by a protected single-ACE `TokenUser` DACL and `PIPE_REJECT_REMOTE_CLIENTS`)

New v2 methods exposed alongside `hello`, `windows`, `tree`, `snap`, `input`, `wait`, and `clock`:

- `tree.diff`: incremental allowlisted semantic deltas from a bounded per-window history ring.
- `action`: revision-fenced semantic actions (`Click`, `Focus`, `Expand`, `Collapse`, `Increment`, `Decrement`, `ScrollIntoView`, `ContextMenu`); returns `-32007` (`ERR_STALE_REVISION`) when mutations are uncommitted or the target revision is stale.
- `capture.save`: prepares observations on the UI thread and runs JSON encoding, BLAKE3 hashing, byte-budget trimming, and disk write off the UI thread (requires a `.runecap` file extension).

Compatible `rune-cli` adapters: `rune capture save`, `rune inspect mcp`.

## Controlled fixture replay (`rune::rewind::replay` / `rune replay`)

`.runecap` captures report `capture_kind = "observed_diagnostic"` and `exact_replay_supported = false`. Arbitrary live desktop sessions cannot be replayed deterministically because they depend on wall clocks, server streams, SQLite storage, plugins, OS fonts, and GPU timing.

Similarly, `apps/desktop/src/tick.rs` (`poll_stream`) advances `--fixture` playback against `App`'s live runtime (`fixture_run.playback` and `fixture_run.base_ms`) rather than a hermetically effect-injected `rune::rewind::replay::ReplayFixture`.

Deterministic semantic replay via `rune::rewind::replay::run_fixture_replay` and `rune replay` is strictly opt-in for isolated fixtures that supply **all five** `ExternalEffects` categories explicitly:

1. `clock_dt_s`
2. `seed`
3. `network_responses`
4. `ipc_responses`
5. `assets`

Omitting any category fails explicitly with `ReplayOutcome::MissingExternalEffects` (`rune replay` exit code `3`). Semantic revision divergence exits with code `4`, and plans without `actualRevisions` exit with code `5` unless `--validate-only` is passed.
