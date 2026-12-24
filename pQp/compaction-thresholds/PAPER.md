# Paper: Model-dependent compaction thresholds

Date 2026-12-24 · Paper on the problem, reasoning, implementation and why it is built this way
Implementation: `publish/compaction-thresholds` · Operation: `README.md`, `INSTRUCTIONS.md`

## 1 · The actual problem

Compaction is not merely a storage problem. It is also an economics and quality problem. OpenCode previously had one control: `buffer`, which reserves a fixed amount below the context window. The trigger was therefore always `window - buffer`, creating the same relative utilization for a 250k-token model and a 4M-token model.

Three different quantities were being conflated:

| Quantity | Meaning | Who may change it? |
|---|---|---|
| Technical input limit | What the provider accepts | nobody (model property) |
| Overflow protection `B` | What prevents a request from overflowing | `buffer`, but never upward |
| Cost/quality threshold `T` | When summarizing becomes economically sensible | us, per model or class |

A 4M context model at 3.2M tokens is far from expensive or difficult to understand; a 250k context model at 200k is already close to that point. A fixed token target per model does not scale with a catalog that changes weekly.

## 2 · The reasoning

The obvious idea of setting `buffer` per model was rejected because `buffer` performs two separate tasks: it moves the request ceiling and also affects compaction planning. Increasing the reserve to compact earlier also reduces the maximum request size, the opposite of what a large context window should provide.

A global percentage is also insufficient because context windows are spread across very different scales. Eighty percent of 250k is 200k; eighty percent of 4M is 3.2M, two fundamentally different operating points.

This led to the separation that carries the design:

> **Protection stays fixed while triggering becomes earlier.** `E = min(B, T)`.

This is intentionally asymmetric: `T` may never raise `B`. Misconfiguration can make compaction occur earlier, but never later. When the context window is unknown, behavior remains exactly the existing overflow-only behavior (`E = B`) because a percentage rule has no meaningful window.

The second decision was to use classes instead of model names. Real models cluster around 250-264k, 500-520k, approximately 1M, and multi-million contexts. Four class boundaries (300k/600k/1.3M/5M with 80%/50%/30%/12%) cover these clusters without maintaining a database of model exceptions. A new model receives a reasonable configuration immediately.

The third decision was to use a single priority chain instead of three competing rules: absolute token threshold > model percentage > class > buffer alone. Each level may replace the level below it, but never extend it.

## 3 · Why the implementation is clean

1. **One resolution point.** `triggerCeiling`, `thresholdTokens`, and `shareTokens` in `compaction.ts` are the only places that calculate `T`. Both the automatic `due` decision and background preparation use the same result, preventing triggering and preparation from diverging.
2. **No second inheritance mechanism.** `compactionThreshold` and `compactionThresholdPercent` live directly beside `compaction` in `Provider.Settings` and are accepted in `Model.Settings`. The existing provider-to-model-to-overlay merge chain handles precedence; there is no lookup table or new state table.
3. **Local policy stays local.** Both fields are declared in `Provider.Settings`. `nativeSettings` removes declared keys before the request, so no threshold control reaches the inference API.
4. **Fail loudly instead of partially accepting invalid configuration.** `PositiveInt` and `Percent` reject `0`, `"100%"`, fractions, strings, and `null` with a field path. `decodeEncoded` rejects the whole `compaction.thresholds` list rather than retaining valid entries. A typo cannot become partially effective.
5. **Ordering is not a contract for configuration.** The class list is sorted before selection. The order in `opencode.json` is irrelevant. The smallest class covering the window wins deterministically.
6. **Migration is value-neutral.** `thresholds: []` restores the previous behavior exactly, and all new fields remain optional. Existing configuration continues to validate.
7. **WHY comments record every decision.** Priority, `min`, unknown windows, sorting, and rounding are documented in the source and covered by deterministic tests (`C01-C06`, schema tests, and normalization tests).

## 4 · What was observed locally

A local fork run used `ollama/ibm/granite4.1:3b` with a 64k test window and the same approximately 123 KB prompt:

| Threshold | Compactions | Follow-up prompt |
|---:|---:|---|
| 60% (38.4k) | **1** (`completed`, `reason: auto`) | 191 input + 14,005 cache read |
| 90% (57.6k) | **0** (control) | 16,382 input |

This verifies both triggering and threshold sensitivity, not just a successful individual case.

The warning finding is equally informative. At a 25.6k threshold with 15k retained context, compaction ran 154 times consecutively because the system prompt plus retained context had already exceeded the threshold. This is not a code loop; it is a physical lower boundary for threshold configuration. That is why `INSTRUCTIONS.md` requires the threshold to remain clearly above the system prompt and retained context.

## 5 · Deliberate boundaries and alternatives

- **Default classes change behavior without opt-in.** This is intentional and is the point an upstream reviewer will examine first. `thresholds: []` is the clean return path.
- **`context-usage` continues to show `B`.** It represents the request limit, not the trigger threshold. Combining the two would misrepresent the available capacity.
- **Native compaction and `keep` remain unchanged.** This paper answers *when*; the skill-adherence paper answers *what survives afterward*.
- **Instead of a plugin:** a plugin cannot inject a new trigger into the existing `due()` decision and background preparation without modifying the same core files. A separate reconciler would add a competing trigger. The core change is smaller.

## 6 · Core statement

The value of the solution is not a new number, but the separation of protection and target. The existing ceiling remains unchanged, the threshold may only reduce it, and the priority chain resolves conflicting requirements deterministically. Context classes replace model lists so that the rule grows with the model market instead of falling behind it.
