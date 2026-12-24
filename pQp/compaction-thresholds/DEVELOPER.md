# Developer / PR review guide: Context-size compaction thresholds

Base: `upstream/dev` @ `84968efb94` · Branch: `publish/compaction-thresholds`

## Summary for review

Adds an optional, local automatic-compaction trigger below the existing buffered ceiling. The effective trigger is `E = min(B, T)`: `B` (`calculateCeiling`) stays the absolute upper bound, `T` comes from one of three optional sources. No request option, no provider API field, no change to native compaction, `keep`, `summarize`, or `context-usage`.

## Resolution contract

| Priority | Source | Field | Type |
|---|---|---|---|
| 1 | resolved model settings (model overrides provider) | `compactionThreshold` | `PositiveInt` input tokens |
| 2 | resolved model settings (model overrides provider) | `compactionThresholdPercent` | `Percent` (`"1%"`–`"99%"`) |
| 3 | global config | `compaction.thresholds` | array of `{ context: PositiveInt, percent: Percent }` |
| 4 | – | `compaction.buffer` ceiling only | previous behavior |

- `thresholdTokens` sorts classes by `context` before selection, so file order cannot change the result: the smallest class with `window <= context` wins; above the last class the last one applies.
- `shareTokens` parses `"80%"` or a numeric `80` and rounds once to whole tokens.
- `triggerCeiling` returns `B` unchanged if `window <= 0` (unknown window) or `T` is undefined. It never returns more than `B`.
- Default classes (`DEFAULT_THRESHOLDS`): 300k/80%, 600k/50%, 1.3M/30%, 5M/12%. An explicit `compaction.thresholds` replaces them; `[]` disables classes.
- Both `due()` (auto decision) and the background precomputation ceiling call `triggerCeiling`, so preparation starts early but swapping in a summary still happens only when compaction is due.

## Files and why each changed

| File | Change | Why |
|---|---|---|
| `packages/schema/src/config/compaction.ts` | `Threshold` class, `Info.thresholds` with description | Schema-driven config JSON and validation with field path |
| `packages/schema/src/provider.ts` | `compactionThreshold`, `compactionThresholdPercent` in `Provider.Settings` | `nativeSettings` strips named keys, so policy never reaches the provider |
| `packages/schema/src/model.ts` | pick both fields into `Model.Settings` | Reuses existing `Provider.modelSettings + mergeOverlay` inheritance; no second mechanism |
| `packages/core/src/model-resolver.ts` | carry both values on `Resolved` | Session resolves its trigger from the resolved model without another config lookup |
| `packages/core/src/config/normalize.ts` | decode `compaction.thresholds` via `decodeEncoded` | Whole field rejected with `[compaction, thresholds]` on any malformed entry |
| `packages/core/src/config/plugin/observers.ts` | pass `thresholds` into compaction `Settings` | Live config updates reach the compaction service |
| `packages/core/src/session/compaction.ts` | `DEFAULT_THRESHOLDS`, `triggerCeiling`, `thresholdTokens`, `shareTokens`, two call sites | Single authoritative resolution point; `WHY:` comments pin precedence and `min` invariant |
| `services/site/src/docs/content/compaction.mdx` | user docs (no new headings) | Keeps all 17 locale translations structurally valid |
| `packages/core/test/session-compaction-threshold.test.ts` | C01–C06 acceptance matrix | Pins `E = min(B, T)`, class boundaries, order independence, precedence, unknown window |
| `packages/schema/test/provider-compaction-threshold.test.ts` | schema rejection cases | Pins fail-loud validation of bad types and malformed classes |
| `packages/core/test/config/normalization.test.ts`, `session-compaction.test.ts` | normalization + existing compaction contract | Regression coverage |

## Review checklist

1. Is `E = min(B, T)` strictly enforced for every path (auto trigger and background preparation), including unknown windows?
2. Are both new provider/model fields absent from the outgoing request body (`nativeSettings`)?
3. Does a model-level value override a provider-level value through the existing merge, with no new inheritance layer?
4. Does an invalid class reject the full list rather than keeping partial rules?
5. Does `compaction.thresholds: []` restore exact pre-change behavior?
6. Are `WHY:` comments present on the precedence, `min`, unknown-window, and sorting decisions?
7. Do the 17 translated `compaction.mdx` pages still match the English heading structure?

## Verification

```bash
bun run check                                                    # root, 35/35 tasks
cd packages/schema && bun typecheck
cd packages/core && bun test test/session-compaction-threshold.test.ts \
  test/session-compaction.test.ts test/config/normalization.test.ts
cd services/site && bun typecheck && bun src/docs/script/check-translations.ts
```

## Known behavior change and limits

- **Default classes are active without opt-in.** Models with windows up to 5M compact at the class share when it is below `B`. Set `thresholds: []` for exact legacy behavior.
- A threshold below system prompt + `keep` causes repeated compaction (verified in a local 64k-window test at 25.6k); this is misconfiguration, not a loop bug.
- `context-usage` continues to display `B`, not `E`.
- No live TUI or nightrun acceptance; evidence is deterministic and local.
