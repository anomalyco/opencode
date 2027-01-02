# AI Blood Package Guide

`packages/ai-blood` is the Blood AI package (`namespace ai`) built on `http.Client`, paired with the `ai_replay` cassette oracle (`replay/`) and `ai_bench` (`bench/`). See `packages/ai/AGENTS.md` and `packages/ai-rs/AGENTS.md` for the TypeScript and Rust sides, and `INTERFACE.md` for the public contract.

## Sync with `packages/ai` and `packages/ai-rs`

- **Same capabilities, wire behavior, and cassettes — one PR.** Keep `packages/ai-blood` in sync with `@opencode/ai` (`packages/ai`) and `opencode-ai` (`packages/ai-rs`) at all times on capabilities, wire formats, defaults, error classification, options, providers, models, and catalog parsing. Ship shared changes across all three libraries in the same PR (except features listed under **Known Scope Gaps** in `INTERFACE.md`; keep that list current) — do not split matching changes into follow-up PRs.
- **Single cassette store.** Cassettes live only in `packages/ai/test/fixtures/recordings/`. Replay them directly in place via `BLOOD_AI_RECORDINGS_DIR=../ai/test/fixtures/recordings` or `--recordings-dir ../ai/test/fixtures/recordings`; never copy, edit, or re-record a cassette for one side only.
- **Catalogs and oracle manifests.** Provider catalogs are read and validated directly from `packages/ai/src/providers/catalog/*.json` by `src/catalog_tests.blood` (`BLOOD_AI_CATALOG_DIR` and `BLOOD_AI_CATALOG_COUNT`, defaulting to `../ai/src/providers/catalog`; never committed under `packages/ai-blood/catalog/`). Only `oracle/recordings.sha256` and `oracle/index.jsonl` are committed; refresh them with `tools/index_recordings.py` when recordings change.
- **Never loosen parity checks.** If a cassette or conformance check fails in Blood, fix the Blood code rather than weakening `tools/diff_cassettes.ts`, `tools/check_noncore_parity.py`, or `tools/check_provider_parity.py`.

## Package constraints

- **Single package on `http.Client`.** `package.blood` depends only on `http` (`source: .Blood`), contains zero FFI and zero `provide` in library code, and declares `http`'s capabilities plus `.Env` (for `Provider.with_env` / `Provider.from_env`). Callers supply `http.Client`, a TLS layer (`tls.awslc`, `tls.Unaudited`, or `tls.Disabled`, or `http.Client.Stub` in tests), and `std.sys.Clock`.
- **Keep internals `priv`.** Raw `build_*`, `encode_*`, `decode_*`, `detect_*`, `proto/*`, `sigv4`, `cache_policy`, `cloud_providers`, `catalog`, `cost`, and internal HTTP request structs stay `priv`. In Blood, `priv fn T.f` is file-private; use bare `priv fn` names for helpers shared across files in `namespace ai`. Custom transports use `ai.codec` (`src/codec.blood`).
- **Pinned toolchain.** `scripts/pins.env` pins the Blood release tag (`BLOOD_TAG`), commit (`BLOOD_REF`), and archive SHA-256 digests; `workspace.blood` and `package.lock` lock `http` and its transitive dependencies via `blood pkg fetch`.

## Checks and tests

Run the full check, lint, test, catalog, conformance, and parity suite with the pinned Blood toolchain on `PATH`:

```bash
bash packages/ai-blood/scripts/ci.sh
```

CI invokes `packages/ai-blood/scripts/ci.sh` from `.github/workflows/check-ai-blood.yml`.
