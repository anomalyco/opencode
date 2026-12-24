# Package: Model-dependent compaction thresholds

Date 2026-12-24 · Publish branch `publish/compaction-thresholds` · Base `upstream/dev` @ `84968efb94`

## The problem

OpenCode triggers automatic compaction at the buffered prompt ceiling: the model's input window minus `buffer` (15 % by default, at least 16k tokens in reserve). The same rule applies to every model, although context windows differ by more than an order of magnitude. A 4M-token model is compacted at the same relative point as a 250k model, long before its context becomes expensive, while a small-window model may run too long before the same share is reached. `buffer` is the only share-based control, but it also moves the request ceiling. A fixed token count per provider or model has to be maintained for every model and cannot express "80 % for small windows, 12 % for large ones".

## What we thought

Technical input limit, quality boundary and cost budget are three different things. Instead of replacing the existing protection, we add a **lower additional trigger**: `E = min(B, T)`.

- `B` remains the proven overflow ceiling from `calculateCeiling` and can **never** be raised.
- `T` comes from exactly one source with a fixed precedence: absolute per-model token threshold → per-model percentage → context-size class from `compaction.thresholds`.
- Context-size classes group models by window rather than by name: new models are covered sensibly from day one, without a rule per model.
- Everything is local policy: the fields are stripped before the provider request and never reach the inference API.

## What you get

1. **Better defaults with no configuration:** four context-size classes (≤300k → 80 %, ≤600k → 50 %, ≤1.3M → 30 %, ≤5M → 12 %) cover the real model clusters.
2. **Your own classes globally:** `compaction.thresholds` replaces the defaults completely; `thresholds: []` restores the previous behavior.
3. **Fine-grained control per provider and model:** `compactionThreshold` (absolute input tokens) or `compactionThresholdPercent` (`"1%"` to `"99%"`):
   - a model value replaces the provider value,
   - an absolute value wins over a percentage,
   - a model percentage wins over context-size classes.
4. **Fail-loud validation:** `0`, negative numbers, `"0%"`, `"100%"`, missing fields or malformed classes produce a visible diagnostic with a field path instead of being silently ignored.
5. **No request risk:** a threshold can only make compaction start **earlier**, never later; an unknown window stays overflow-only (compaction starts only on a provider rejection).

### Quick example

```json
{
  "compaction": {
    "thresholds": [
      { "context": 300000, "percent": "80%" },
      { "context": 600000, "percent": "50%" },
      { "context": 1300000, "percent": "30%" },
      { "context": 5000000, "percent": "12%" }
    ]
  },
  "provider": {
    "example": {
      "models": {
        "small": { "settings": { "compactionThresholdPercent": "50%" } },
        "large": { "settings": { "compactionThreshold": 250000 } }
      }
    }
  }
}
```

## Important notes

- **Do not set the threshold too low:** if `T` is below system prompt + `compaction.keep`, the context is above the threshold again immediately after every compaction and a compaction loop follows. Stay clearly above `keep`.
- **Native mode and `keep` are untouched:** the threshold only decides *when*, not *what* is summarized.
- **`context-usage` still displays `B`, not `E`.**
- **How do I enable this?** Tell your agent what you want ("compact at 250k", "50 % for this model", "80 % for small windows and 12 % for large ones"). The exact configuration pattern is in `INSTRUCTIONS.md`.

## Related documents

- `INSTRUCTIONS.md` – how the agent sets the configuration correctly
- `DEVELOPER.md` – architecture, files, tests, PR review
- `PAPER.md` – reasoning, decisions, why the implementation is built this way
- `PLAN.md` – implementation order and acceptance
