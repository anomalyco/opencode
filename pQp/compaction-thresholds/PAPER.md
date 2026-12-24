# Paper: Model-dependent compaction thresholds

Date 2026-12-24 · Paper on the problem, reasoning, implementation and why it is built this way
Implementation: `publish/compaction-thresholds` · Operation: `README.md`, `INSTRUCTIONS.md`

## 1 · The real problem

Compaction is not a memory problem, it is an **economics and quality problem**. OpenCode had exactly one control: `buffer`, the reserve kept below the context window. The trigger was therefore always `window − reserve` – the same relative utilization at 250k and at 4M tokens.

Three quantities were conflated even though they are distinct:

| Quantity | Meaning | Who may change it? |
|---|---|---|
| Technical input limit | what the provider accepts at all | nobody (property of the model) |
| Overflow protection `B` | what prevents the request from failing | `buffer`, but never upward |
| Cost/quality threshold `T` | when summarizing becomes economically sensible | us, per model or class |

A 4M model at 3.2M tokens is nowhere near expensive or unwieldy; a 250k model at 200k has been for a while. A fixed token count per model does not scale with a catalog that changes weekly.

## 2 · The reasoning

The obvious idea "just set `buffer` per model" was rejected because `buffer` does two things at once: it moves both the request ceiling *and* the summary planning. Increasing the reserve to compact earlier also shrinks the maximum request – exactly the opposite of what a large window is for.

The second idea "one global percentage" fails on the spread of windows: 80 % at 250k (200k) and 80 % at 4M (3.2M) are two completely different operating points.

That produced the separation on which the whole design rests:

> **The protection stays, the trigger moves earlier.** `E = min(B, T)`.

This is asymmetric on purpose: `T` may **never** raise `B`. The change is thus immune to misconfiguration in the "too late" direction – at worst it compacts too early. An unknown window keeps exactly the old overflow-only behavior (`E = B`), because a percentage has no meaning without a window.

The second decision was **classes instead of model names**. Models actually cluster at 250–264k, 500–520k, ~1M and multi-million. Four class boundaries (300k/600k/1.3M/5M at 80 %/50 %/30 %/12 %) cover those clusters without maintaining a database of per-model special cases. A new model is sensibly configured from its first day.

The third decision was **a single precedence chain** instead of three competing rules: absolute token threshold > model percentage > class > pure buffer. Each layer can replace the one below it, but none can extend it.

## 3 · Why the implementation is clean

1. **One single resolution point.** `triggerCeiling`, `thresholdTokens` and `shareTokens` in `compaction.ts` are the only place where `T` is computed. Both the auto decision (`due`) and background preparation read the same value – no drift between "when to trigger" and "when to prepare".
2. **No second inheritance mechanism.** `compactionThreshold` and `compactionThresholdPercent` sit right next to `compaction` in `Provider.Settings` and are picked into `Model.Settings`. The existing merge chain (provider → model → overlay) handles hierarchy; there is no new lookup and no new state table.
3. **Local policy stays local.** Both fields are declared by name in `Provider.Settings`. `nativeSettings` removes declared keys before the request, so not a single control value reaches the inference API.
4. **Fail-loud instead of silent partial adoption.** `PositiveInt` and `Percent` reject `0`, `"100%"`, fractions, strings and `null` with a field path; `decodeEncoded` discards the entire `thresholds` list when any entry is malformed instead of keeping valid ones. A typo can never take effect halfway.
5. **Order independence as a contract.** The class list is sorted before selection; its order in `opencode.json` is irrelevant. The smallest class covering the window wins – deterministic even if the user writes the list differently.
6. **Migration is a value.** `thresholds: []` restores the exact previous behavior; all new fields are optional. Existing configurations remain valid.
7. **WHY-in-code at every decision.** Precedence, `min`, unknown window, sorting and rounding are pinned with `WHY (pQp)` comments in the source and protected by deterministic tests (`C01–C06`, schema tests, normalization).

## 4 · What happened empirically

A local fork run with `ollama/ibm/granite4.1:3b`, a 64k test window and the same ~123 KB prompt:

| Threshold | Compactions | Follow-up prompt |
|---|---:|---|
| 60 % (38.4k) | **1** (`completed`, `reason: auto`) | 191 input + 14,005 cache read |
| 90 % (57.6k) | **0** (control) | 16,382 input |

This proves both triggering *and* threshold dependence, not just one successful run.

The WARN finding is equally instructive: at a 25.6k threshold with 15k `keep`, compaction ran 154 times in a row because system prompt + `keep` already exceeded the threshold. That is not a loop in the code, but a physical lower bound on any threshold configuration. This is exactly why the rule "keep the threshold clearly above system prompt + `keep`" lives in `INSTRUCTIONS.md` instead of as a debug hint buried in a log.

## 5 · Deliberate limits and alternatives

- **Default classes change behavior without opt-in.** This is intentional and is the first thing an upstream reviewer will check. `thresholds: []` is the clean way back.
- **`context-usage` still shows `B`.** The display is the request ceiling, not the trigger; conflating the two would mislead the user about actual capacity.
- **Native compaction and `keep` are untouched.** This paper answers *when*, not *what* is summarized. The second paper (Skill adherence) answers *what survives afterwards*.
- **Instead of a plugin:** a plugin cannot hook into the existing `due()` decision and background preparation without patching the same core files; a separate reconciler would be a second, competing trigger point. The core change is the smaller intervention.

## 6 · Core statement

The beauty of the solution is not a new number but the **separation of protection from target**: the existing ceiling stays untouchable, the new threshold may only supplement it downward, and the precedence chain makes contradictory wishes unambiguous. Context classes replace model lists, so the rule grows with the model market instead of chasing it.
