# AI Blood Package Guide

`packages/ai-blood` is the pure Sans-I/O Blood port of `@opencode/ai` (`namespace ai`), paired with the optional `ai_http` adapter (`http_adapter/`), the `ai_replay` cassette oracle (`replay/`), and `ai_bench` (`bench/`). See `packages/ai/AGENTS.md` and `packages/ai-rs/AGENTS.md` for the TypeScript and Rust sides, and `INTERFACE.md` for the public contract.

## Sync with `packages/ai` and `packages/ai-rs`

- **Same wire behavior and cassettes.** Keep `packages/ai-blood` aligned with `@opencode/ai` (`packages/ai`) and `opencode-ai` (`packages/ai-rs`) on wire formats, defaults, error classification, providers, and catalog parsing. When a shared change is large, open a linked follow-up PR rather than letting parity drift silently.
- **Single cassette store.** Cassettes live only in `packages/ai/test/fixtures/recordings/`. Replay them directly in place via `BLOOD_AI_RECORDINGS_DIR=../ai/test/fixtures/recordings` or `--recordings-dir ../ai/test/fixtures/recordings`; never copy, edit, or re-record a cassette for one side only.
- **Catalogs and oracle manifests.** Provider catalogs are read directly from `packages/ai/src/providers/catalog/*.json` (never committed under `packages/ai-blood/catalog/`). Only `oracle/catalog.sha256`, `oracle/recordings.sha256`, and `oracle/index.jsonl` are committed; refresh them with `tools/sync_catalog.py` and `tools/index_recordings.py` when upstream catalogs or recordings change.
- **Never loosen parity checks.** If a cassette or conformance check fails in Blood, fix the Blood code rather than weakening `tools/diff_cassettes.ts`, `tools/check_noncore_parity.py`, or `tools/check_provider_parity.py`.

## Package constraints

- **Zero-dependency, zero-capability root `ai`.** `package.blood` must keep `deps: []` and declare no `caps` or `test_caps` (Model B manifest, no `needs {}` clauses). Callers perform HTTP/TLS I/O externally via `ai.HttpPost` and `ai.StreamStop` (or the optional `http_adapter/` package).
- **Pinned toolchain.** `scripts/pins.env` pins the Blood release tag (`BLOOD_TAG`), commit (`BLOOD_REF`), and archive SHA-256 digests. Upstream `pkg/*` trees are needed only by `http_adapter/` and `replay/` and are staged gitignored via `scripts/bootstrap.sh`.

## Checks and tests

Run from `packages/ai-blood` with the pinned Blood toolchain (`scripts/pins.env`) and a staged `pkg/` (`BLOOD_REPO=/path/to/blood bash scripts/bootstrap.sh`):

```bash
# Python tooling and manifest checks
python3 -m py_compile tools/*.py
python3 -m unittest discover -s tools -p 'test_*.py'
python3 tools/sync_catalog.py --source ../ai/src/providers/catalog --manifest oracle/catalog.sha256 --check-manifest
python3 tools/index_recordings.py --recordings-dir ../ai/test/fixtures/recordings --out oracle/index.jsonl --manifest oracle/recordings.sha256 --check
python3 tools/check_provider_parity.py --recordings-dir ../ai/test/fixtures/recordings

# Blood check, lint, and tests (use a temp --db store to avoid polluting the repo)
DB="$(mktemp -d)/store"
blood --db "$DB" load --stage-only .
blood --db "$DB" --frozen --no-color check --all-errors src/ bench/src/ http_adapter/src/ replay/src/
blood --db "$DB" --frozen --no-color lint --json src/ bench/src/ http_adapter/src/ replay/src/
BLOOD_RT_SCRUB=1 blood --db "$DB" --frozen --no-color test --all-reaching src/
BLOOD_RT_SCRUB=1 blood --db "$DB" --frozen --no-color test --all-reaching bench/src/
BLOOD_RT_SCRUB=1 BLOOD_RT_NOCACHE=1 blood --db "$DB" --frozen --no-color test --all-reaching http_adapter/src/
for f in replay/src/oracle_main_tests.blood replay/src/cassette_tests.blood replay/src/protocols_tests.blood replay/src/ws_cassette_tests.blood; do
  BLOOD_RT_SCRUB=1 blood --db "$DB" --frozen --no-color test --all-reaching "$f"
done

# Oracle, catalog, error-classification, and differential TS <-> Blood cassette parity
blood --db "$DB" --frozen --no-color build ai_replay.main --dev -o .build/ai_replay
.build/ai_replay --self-check
.build/ai_replay --check-errors ../ai/test/fixtures/conformance/error-classification.json
for f in ../ai/src/providers/catalog/*.json; do
  .build/ai_replay --check-catalog "$(basename "$f" .json)" "$f"
done
.build/ai_replay --recordings-dir ../ai/test/fixtures/recordings --index oracle/index.jsonl > .build/oracle-out.jsonl
python3 tools/check_noncore_parity.py --oracle-bin .build/ai_replay --recordings-dir ../ai/test/fixtures/recordings --index oracle/index.jsonl
bun tools/diff_cassettes.ts --ai-dir ../ai --oracle .build/oracle-out.jsonl --index oracle/index.jsonl --max-diffs 20
```

CI runs these checks (plus an isolated zero-dependency workspace check for `ai` and `bench`) in `.github/workflows/check-ai-blood.yml`.
