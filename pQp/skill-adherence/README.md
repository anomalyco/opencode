# Package: Skill adherence after compaction

Date 2026-12-24 · Publish branch `publish/skill-adherence` (stacked on `publish/compaction-thresholds`) · Base `upstream/dev` @ `84968efb94`

## The problem

After compaction, loaded skills survive at best as a path, a list entry, or a passing mention in the summary. A skill that was a hard instruction in context before compaction degrades into an option. For optional aids that is fine; for baseline rules it is not. A skill such as the TO-DO state machine is not a recommendation, it is the agent's operating manual. If it becomes optional after compaction, the session changes behavior with no visible error.

The real problem is therefore not "text lost", but **loss of status while staying silent**.

The naive fix – simply re-injecting every skill text after compaction – creates a new problem: the skill texts themselves are a significant share of the context. Replaying them unmeasured can trigger compaction again immediately (or reach the threshold from package 1 on its own). Fidelity turns into a loop.

## What we thought

1. **Full text, fixed wrapper:** each retained skill returns verbatim, prefixed by a constant line ("This skill is already active and remains in effect. Do not restart it…"). The normal system prompt and therefore the prompt cache stay stable, and the skill does not re-trigger its own setup.
2. **Configuration is the single source:** no skill frontmatter, no hidden allowlist in a prompt. Everything runs through `compaction.skills`.
3. **Three modes:** `off` (default, upstream behavior), `big` (all loaded skills, Liste B in compaction output disappears), `custom` (explicit `include` list).
4. **Two loop guards:** a 10/25/50 ladder on the skill share of *one* denominator (`total`, including planned skill texts) plus the hard limit `total >= E` (the effective compaction threshold from package 1). On halt, **nothing** is injected.
5. **Subagents off by default:** opt-in per agent ID (`skills.agents`).
6. **No new table, migration or event type:** both re-injection and runtime opt-outs are durable `SessionEvent.Synthetic` messages with `metadata.skillAdherence`. The last control message per skill wins; revert, restart and idempotency use the normal synthetic boundary.

## What you get

- **Safe by default:** without `compaction.skills`, nothing changes.
- **One switch for full fidelity:** `"mode": "big"` keeps every skill loaded during the session verbatim in context after summary compaction.
- **Targeted selection:** `"mode": "custom"` with `"include": ["..."]` keeps exactly the named skill IDs; unknown IDs are a visible config error.
- **50 % halt with user choice:** at the stop threshold a visible notice shows skill names, token counts, share and `E`; the agent is instructed to use `question` (`multiple: true`) so you choose which skills remain. Without the `question` permission, fail-closed with no dialog attempt.
- **Chat opt-out:** telling the agent in chat to drop a skill excludes it for later compactions of that session until you re-enable it. Not inherited by child/fork sessions.
- **New skills are picked up:** in `big`, skills loaded later in the same session are included automatically; there is no static exclusion list.

### Quick example

```json
{
  "compaction": {
    "skills": {
      "mode": "big",
      "warn": { "notice": 10, "strong": 25, "stop": 50 },
      "agents": { "general": true }
    }
  }
}
```

## Important notes

- **Native compaction is provider-owned:** no re-injection there, only the visible notice. Re-injection applies exclusively to summary compaction.
- **The agent makes the selection, not the service:** the service publishes the notice and does not auto-evaluate `question` answers.
- **How do I enable this?** Tell your agent "keep my skills after compaction" or "only keep these skills". The exact configuration pattern is in `INSTRUCTIONS.md`.

## Related documents

- `INSTRUCTIONS.md` – how the agent sets the configuration correctly
- `DEVELOPER.md` – architecture, files, tests, PR review
- `PAPER.md` – reasoning, decisions, why the implementation is built this way
- `PLAN.md` – implementation order and acceptance
