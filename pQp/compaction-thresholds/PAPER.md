# Paper: Model-Dependent Compaction Thresholds

As of 2026-12-24 · A paper about the problem, reasoning, implementation, and rationale
Implementation: `publish/compaction-thresholds` · Operation: `README.md`, `INSTRUCTIONS.md`

## 1 · The Actual Problem

Compaction is not a storage problem; it is an **economics and quality problem**. OpenCode had exactly one control for it: `buffer`, that is, how much reserve below the context window should remain free. The trigger was therefore always `window − reserve`: the same relative utilization for both 250k and 4M tokens.

Three quantities were being conflated, even though they are different:

| Quantity | Meaning | Who may change it? |
|---|---|---|
| Technical input limit | What the provider accepts at all | Nobody (property of the model) |
| Overflow protection `B` | What keeps the request from being aborted | `buffer`, but never upward |
| Cost/quality threshold `T` | When summarization becomes economically sensible | We determine it, per model or class |

When running agentically, a 250k model uses nearly its entire context, and an average of 140k tokens per inference is economically reasonable. With a 4M model, the same settings would allow up to 3.2M tokens per inference, which is far from economically viable. And a fixed token count per model does not scale with a catalog that changes weekly.

## 2 · The Reasoning

The obvious idea of "simply setting `buffer` per model" was rejected because `buffer` performs two jobs at once: it moves the request ceiling *and* compaction planning. Increasing the reserve to compact earlier also reduces the maximum request size—exactly the opposite of what a large window is meant to provide.

The second idea, "a global percentage," fails because of the spread between window sizes: 80% of 250k (200k) and 80% of 4M (3.2M) are two completely different operating points.

This led to the separation that underpins the entire design:

> **The protection remains, but the trigger moves earlier:** `E = min(B, T)`.

This is asymmetric and intentional: `T` must **never** increase `B`. That makes the change resistant to misconfiguration in the "too late" direction—it can only compact too early. An unknown window remains exactly at the previous overflow-only behavior (`E = B`), because a percentage rule has no meaning without a window size.

The second decision was **classes instead of model names**. Models cluster at approximately 250–264k, 500–520k, ~1M, and multi-million token contexts. Four class boundaries (300k/600k/1.3M/5M with 80%/50%/30%/12%) cover these clusters without maintaining a database of model-specific exceptions. A new model is configured sensibly from day one.

The third decision was **a single priority chain** instead of three competing rules: Absolute token threshold > model percentage > class > buffer only. Each level can replace the level below it, but can never extend it.

## 3 · Why the Implementation Is Clean

1. **A single resolution point.** `triggerCeiling`, `thresholdTokens`, and `shareTokens` in `compaction.ts` are the only code that calculates `T`. Both the automatic decision (`due`) and background preparation use the same value—there is no divergence between "when to trigger" and "when to prepare."
2. **No second inheritance mechanism.** `compactionThreshold` and `compactionThresholdPercent` are declared directly next to `compaction` in `Provider.Settings` and included in `Model.Settings`. The existing merge chain (provider → model → overlay) handles the hierarchy; there is no new lookup or state table.
3. **Local policy stays local.** Both fields are explicitly declared in `Provider.Settings`. `nativeSettings` removes declared keys before the request, so not a single control value is sent to the inference API.
4. **Fail loudly instead of silently accepting a partial configuration.** `PositiveInt` and `Percent` reject `0`, `"100%"`, fractions, strings, and `null` with a field path; `decodeEncoded` discards the entire `compaction.thresholds` list if it is invalid instead of retaining valid entries. A typo cannot become half-effective.
5. **Order independence as a contract.** The class list is sorted before selection; the order in `opencode.json` is irrelevant. The smallest class that covers the window wins deterministically, even if the user creates the list differently.
6. **Migration is a value.** `thresholds: []` restores the previous behavior exactly; all new fields are optional. Existing configurations remain valid.
7. **WHY in code for every decision.** Priority, `min`, unknown windows, sorting, and rounding are captured in source-code comments with `WHY (pQp)` and protected against regression by deterministic tests (`C01–C06`, schema tests, and normalization tests).

## 4 · What Happened in Empirical Testing

A local fork run used `ollama/ibm/granite4.1:3b` with a 64k test window and the same approximately 123 KB prompt:

| Threshold | Compactions | Follow-up prompt |
|---|---:|---|
| 60% (38.4k) | **1** (`completed`, `reason: auto`) | 191 input + 14,005 cache read |
| 90% (57.6k) | **0** (control) | 16,382 input |

This demonstrates both triggering and threshold dependence, not just a single successful case.

The WARN finding is equally informative: with a 25.6k threshold and 15k `keep`, compaction ran 154 times in succession because the system prompt plus `keep` had already exceeded the threshold. This is not a loop in the code, but a physical lower bound on every threshold configuration. That is precisely why the rule "keep the threshold clearly above the system prompt plus `keep`" appears in `INSTRUCTIONS.md` rather than as a heuristic debug hint somewhere in a log.

## 5 · Deliberate Limitations and Alternatives

- **Default classes change behavior without opt-in.** This is intentional and is also the point an upstream reviewer will check first. `thresholds: []` provides a clean rollback.
- **`context-usage` continues to show `B`.** The display represents the request boundary, not the trigger threshold; combining the two would mislead the user about actual capacity.
- **Native compaction and `keep` remain untouched.** This paper answers *when*, not *what* is summarized. The second paper (Skill-Adherence) answers *what should be preserved afterward*.
- **Instead of a plugin:** A plugin cannot feed the trigger threshold into the existing `due()` decision and background preparation without patching the same core files; a separate reconciler would introduce a second, competing trigger point. The core change is the smaller intervention.

## 6 · Key Conclusion

The elegance of the solution lies not in a new number, but in the **separation of protection and target**: the existing ceiling remains untouched, the new threshold may only complement it downward, and the priority chain makes conflicting preferences unambiguous. Context classes replace model lists, allowing the rule to grow with the model market instead of lagging behind it.
