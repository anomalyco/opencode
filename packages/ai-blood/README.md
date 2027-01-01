# `blood-ai`

Standalone, pure Sans-I/O streaming multi-provider LLM SDK written in Blood (`namespace ai`), paired with the `ai_replay` deterministic cassette oracle (`namespace ai_replay`).

- `ai` (repository root) has zero dependencies and zero capabilities (Model B manifest, no `caps`/`test_caps`, `deps: []`).
- `ai_http` (`http_adapter/`) is an optional streaming SSE adapter over upstream `pkg/http` (`http.HttpStream`, `std.tasks.CancelToken` / `CancelSource`, bounded `std.compress.gzip`, and retry/backoff), keeping root `ai` zero-dependency.
- `ai_replay` (`replay/`) depends on `ai` and upstream `http` (`http.SseParser` and `http.write_sse_event` only) to replay `@opencode/http-recorder` v1 cassettes across fragmented read sizes.
- See [INTERFACE.md](INTERFACE.md) for the locked contract and [AGENTS.md](AGENTS.md) for in-tree sync and check instructions.

## Layout

- `package.blood`, `src/` — pure `ai` package (`schema`, `transport`, `dispatch`, and protocol codecs under `src/proto/`).
- `workspace.blood` — workspace root including `.`, `bench`, `http_adapter`, `replay`, and gitignored upstream `pkg/*` dependencies staged for `ai_http` and `ai_replay`.
- `http_adapter/` — optional `ai_http` streaming SSE adapter (`AdapterConfig`, `post_sse`) and loopback tests (run under `BLOOD_RT_SCRUB=1 BLOOD_RT_NOCACHE=1` in CI).
- `replay/` — `ai_replay` cassette parser, `ai_replay.main` oracle runner, and protocol replay tests.
- `oracle/` — generated `index.jsonl` and `recordings.sha256` referencing the shared `../ai/test/fixtures/recordings` corpus (no copied cassette or catalog JSON files are committed; catalogs are validated directly from `../ai/src/providers/catalog/*.json`).
- `tools/` — the TypeScript-vs-Blood differential cassette runner (`diff_cassettes.ts`, run via Bun against `@opencode/ai`) and stdlib-only Python scripts (`index_recordings.py`, `sync_catalog.py`, `summarize_oracle.py`, `check_noncore_parity.py`, and `check_provider_parity.py`) plus their `test_*.py` unit tests.
- `scripts/` — `pins.env`, `bootstrap.sh`, and `remote-gate.sh`.

## Quickstart

Stage the pinned gitignored `pkg/*` dependencies (from a local Blood checkout, default `../blood`):

```sh
./scripts/bootstrap.sh
```

Override the Blood checkout location with `BLOOD_REPO=/path/to/blood` as needed. Point `BLOOD_AI_RECORDINGS_DIR=../ai/test/fixtures/recordings` at the shared `packages/ai/test/fixtures/recordings` corpus when running replay tests (or place/symlink it at `fixtures/recordings`).

Run Blood checks and tests using the pinned toolchain (`scripts/pins.env`):

```sh
blood --db .blood/store load .
blood --db .blood/store check
blood --db .blood/store test
```

To sync and run checks on a remote Linux build host:

```sh
export BLOOD_REMOTE_HOST=your-linux-host
export BLOOD_REMOTE_RECORDINGS_DIR=/path/on/remote/to/recordings
./scripts/remote-gate.sh load .
./scripts/remote-gate.sh check
./scripts/remote-gate.sh test
```

Optional overrides: `BLOOD_REMOTE_DIR` (default `\$HOME/work/blood-ai`), `BLOOD_REMOTE_BIN` (default `blood`), `BLOOD_REMOTE_RECORDINGS_DIR` (remote-side corpus path forwarded as `BLOOD_AI_RECORDINGS_DIR`; supports `\$HOME/...`), and `BLOOD_CPU` (default `x86-64-v3`). These can also be placed in a gitignored `.env.local`. `remote-gate.sh` excludes and protects `fixtures/recordings` during `rsync --delete` so a local symlink is never copied as a dangling link and a remote-only `<remote-dir>/fixtures/recordings` directory or symlink is preserved (use that path on the remote host instead of `BLOOD_REMOTE_RECORDINGS_DIR` if preferred), and refuses any `BLOOD_REMOTE_RECORDINGS_DIR` inside (or resolving inside) the remote workspace outside `fixtures/recordings` before syncing. Because `remote-gate.sh` syncs with `rsync --delete`, it refuses bare protected root paths (including `/tmp` and `/private/tmp`) and guards the target with a `.blood-ai-remote-workspace` ownership marker, creating it only in empty or newly created directories. To reuse a pre-existing non-empty remote checkout, verify its contents first and run `touch <dir>/.blood-ai-remote-workspace` on the remote host once.

## Recording oracle index

Regenerate or verify the deterministic index against a read-only `@opencode/http-recorder` v1 directory:

```sh
python3 tools/index_recordings.py \
  --recordings-dir ../ai/test/fixtures/recordings \
  --out oracle/index.jsonl \
  --manifest oracle/recordings.sha256

python3 tools/index_recordings.py \
  --recordings-dir ../ai/test/fixtures/recordings \
  --out oracle/index.jsonl \
  --manifest oracle/recordings.sha256 \
  --check
```
