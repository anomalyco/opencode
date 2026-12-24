# Agent instructions: configuring compaction thresholds

This file contains **only the functional and operational knowledge** an OpenCode agent needs to configure model-dependent compaction thresholds correctly. No design rationale, no publication context.

## Core rule

The agent writes settings into `opencode.json` (or the config file the user actually uses), never into the provider request. All three fields are **local policy** and are stripped before sending a request.

Relationship: `E = min(B, T)`.

- `B` = existing buffered ceiling, unchanged.
- `T` = resolved threshold, never larger than `B`. A threshold can therefore only make compaction trigger **earlier**.

## Precedence (highest first)

| Priority | Where | Field | Type |
|---|---|---|---|
| 1 | `provider.<id>.models.<model>.settings` (overrides provider level) | `compactionThreshold` | positive integer (input tokens) |
| 2 | `provider.<id>.models.<model>.settings` (overrides provider level) | `compactionThresholdPercent` | `"1%"` to `"99%"` |
| 3 | global `compaction.thresholds` | `[{ "context", "percent" }]` | `context` positive integer, `percent` `"1%"` to `"99%"` |
| 4 | `compaction.buffer` ceiling only | – | existing behavior |

Defaults without configuration: `<=300000 → "80%"`, `<=600000 → "50%"`, `<=1300000 → "30%"`, `<=5000000 → "12%"`, above that `"12%"`.

## What the user says → what the agent does

| User intent (paraphrased) | Agent action |
|---|---|
| "Compact at 250k tokens" | set `settings.compactionThreshold: 250000` on the named model/provider; without a model reference, use the provider level. |
| "Compact at 50 % of the window" | set `settings.compactionThresholdPercent: "50%"`. |
| "80 % for small windows, 12 % for large ones" | set global `compaction.thresholds` with matching `context` boundaries. |
| "Back to before / without classes" | set `compaction.thresholds: []` (completely replaces the defaults). |
| "More reserve / compact later" | raise `compaction.buffer` or the threshold (never effective beyond `B`). |
| "This model should differ from the others" | set the field at model level; the model value replaces the provider value. |

## Clean pattern (follow this order)

1. **Clarify scope:** global (all models), provider, or a specific model? Do not guess a field or target.
2. **One source per purpose:** absolute tokens *or* percentage *or* classes – do not leave three contradictory values for the same aim. If several are present, check the precedence table and clean up.
3. **Order the classes:** the list is sorted internally before selection, so file order is irrelevant. The **smallest** class with `context >= window` wins; above the last class the last one applies.
4. **Keep the threshold above `keep`:** if `T` is below system prompt + `compaction.keep`, a compaction loop follows. For `keep: 15000`, stay clearly above ~20k; in a 64k-window test with 15k `keep`, 60 % (38.4k) was healthy while 25.6k looped.
5. **Validate:** run `bun run check` or the config normalization tests. Invalid values are reported with a field path (`invalid [compaction, thresholds]`), never partially applied.
6. **Do not confuse:** `compactionThreshold` is the *trigger*, not `limit.input` (technical request limit) and not `compaction.buffer` (reserve). `context-usage` continues to show `B`.

## Complete, valid example

```json
{
  "compaction": {
    "keep": { "tokens": 4000 },
    "thresholds": [
      { "context": 300000, "percent": "80%" },
      { "context": 600000, "percent": "50%" },
      { "context": 1300000, "percent": "30%" },
      { "context": 5000000, "percent": "12%" }
    ]
  },
  "provider": {
    "ollama": {
      "models": {
        "ibm/granite4.1:3b": {
          "compactionThresholdPercent": "60%",
          "limit": { "context": 64000, "output": 4000 }
        }
      }
    }
  }
}
```

## Invalid values (never suggest)

- `compactionThreshold`: `0`, negative, fraction, numeric string, `"80%"`, `true`, `null`.
- `compactionThresholdPercent` / `percent`: `"0%"`, `"100%"`, bare number.
- `context`: `0`, negative, missing; a single malformed entry rejects the whole `thresholds` list.

## When the user only says "set it optimally"

Do not invent a number: the four default classes are already active and cover the usual window clusters. Only write an explicit setting after the user specifies a window, model or target value.
