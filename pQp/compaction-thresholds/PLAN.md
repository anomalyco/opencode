# Plan: Model-dependent compaction thresholds

Date 2026-12-24 · Implementation outline and acceptance (concise; details in `DEVELOPER.md` and `PAPER.md`)

## Goal

An optional, local trigger `E = min(B, T)` for automatic compaction, configurable via global context-size classes plus absolute token or percentage values per provider and model. `B` remains the immutable overflow ceiling.

## Order

1. **Schema (`packages/schema`)**: `Threshold` + `compaction.thresholds`; `compactionThreshold` (`PositiveInt`) and `compactionThresholdPercent` (`Percent`) in `Provider.Settings`; pick both into `Model.Settings`.
2. **Resolution (`packages/core`)**: `DEFAULT_THRESHOLDS`, `triggerCeiling`, `thresholdTokens`, `shareTokens` in `session/compaction.ts`; carry both values on `model-resolver.ts:Resolved`.
3. **Config flow**: `config/normalize.ts` decodes `thresholds` (reject the whole field on error); `config/plugin/observers.ts` forwards them to the compaction service.
4. **Wiring**: switch `due()` and background preparation to `triggerCeiling`; keep the `selectModel` summary budget at `B`.
5. **Docs**: extend `services/site/src/docs/content/compaction.mdx` without new headings (all 17 locale translations remain structurally valid).
6. **Tests**: acceptance matrix `C01–C06`, schema rejection cases, normalization, existing compaction suites.

## Acceptance criteria

- `E = min(B, T)` in both paths; unknown window → `E = B`.
- Precedence: absolute value > model percentage > class > buffer; model > provider.
- Smallest covering class wins, list order irrelevant; `thresholds: []` = previous behavior.
- Invalid values fail visibly with field path, no partial adoption.
- No new fields in the provider request (`nativeSettings`).
- Deterministic: `bun run check` (35/35), schema/core/site checks, `check-translations.ts`, site build.

## Provenance

Origin: `pQp/OpenCode-Compaction-Plan.md` (internal), `pQp/OpenCode-Compaction-Ergebnis.md` (internal, including live proof), commits `c09a5f6726` + `bb6902238b` on `origin/dev` @ `32b6188ec4`, rebased onto `upstream/dev` @ `84968efb94` without conflicts.
