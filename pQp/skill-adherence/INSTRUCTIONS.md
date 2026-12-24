# Agent instructions: configuring skill adherence

This file contains **only the functional and operational knowledge** an OpenCode agent needs to configure `compaction.skills` correctly. No design rationale, no publication context.

## Core rule

All settings live under `compaction.skills` in `opencode.json`. There is no skill frontmatter and no implicit list in a prompt. The default is `"mode": "off"` (upstream behavior, no re-injection).

## Fields

| Field | Default | Meaning |
|---|---|---|
| `mode` | `"off"` | `"off"`, `"big"` (all loaded skills) or `"custom"` (only `include`) |
| `custom.include` | – | non-empty list of skill IDs; **required** for `custom` |
| `warn` | `{ "notice": 10, "strong": 25, "stop": 50 }` | percentage share of skills in the estimated total context; strictly increasing integers, `stop <= 100` |
| `agents` | – | map `agent-id → boolean`; without an entry, subagents are off and main agents are on |
| `big.followup` | `true` | accepted for config compatibility, fixed `true`: newly loaded skills are always picked up |

## What the user says → what the agent does

| User intent (paraphrased) | Agent action |
|---|---|
| "Keep my skills after compaction" | set `compaction.skills.mode = "big"`. |
| "Only keep skill IDs X and Y" | set `mode = "custom"`, `custom.include = ["X", "Y"]`; verify IDs against the skill registry first. |
| "No skill restoration" | set `mode = "off"` or remove the block. |
| "Warn earlier / stop earlier" | set `warn` with strictly increasing integers, e.g. `{ "notice": 5, "strong": 15, "stop": 30 }`. |
| "Also for subagent X" | add `agents: { "X": true }`. |
| "Leave skill Y out of this session" | no config change: the chat opt-out applies to this session (`exclude` control message) until the user re-enables it. |

## Clean pattern (follow this order)

1. **Determine the mode:** `big` for "keep everything", `custom` for an explicit selection, `off` to disable. Never write `custom` without `include`.
2. **Verify IDs:** for `custom`, every `include` ID must exist in `Skill.Service.list()`. Unknown IDs are a config error with path `["compaction", "skills", "custom", "include"]` – do not silently skip.
3. **Check agent scope:** if the affected agent is a subagent, nothing happens without an `agents` opt-in. Main agents are active as soon as `mode != "off"`.
4. **Keep thresholds consistent:** `1 <= notice < strong < stop <= 100`, all integers. Invalid ordering is rejected instead of silently clamped.
5. **Honor a halt:** at `stop` or `total >= E`, **nothing** is injected. The agent calls `question` with `multiple: true` and the skill names listed in the notice; afterwards the selection is recorded via `exclude`/`include` for the session. If `question` is not allowed, report fail-closed and do not attempt a dialog.
6. **Do not alter the wrapper:** retained skills are injected with the fixed prefix "already active, do not restart setup". Do not restart setup or change state.

## Complete, valid example

```json
{
  "compaction": {
    "skills": {
      "mode": "custom",
      "custom": { "include": ["todo", "coding-best-practice"] },
      "warn": { "notice": 10, "strong": 25, "stop": 50 },
      "agents": { "general": true }
    }
  }
}
```

## Do not confuse

- `compaction.skills` controls **what survives after compaction**.
- `compaction.thresholds`, `compactionThreshold` and `compactionThresholdPercent` control **when compaction triggers** (package 1).
- Native compaction does not re-inject skills; it publishes only the visible notice.

## Invalid values (never suggest)

- `mode` outside `off`/`big`/`custom`.
- `custom` without a non-empty `include` list, or with empty strings.
- `warn` with non-increasing, non-integer, or out-of-range (`1..100`) values.
- `agents` with non-boolean values.
