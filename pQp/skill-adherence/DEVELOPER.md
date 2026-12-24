# Developer / PR review guide: Skill adherence after compaction

Base: `publish/compaction-thresholds` (stacked on `upstream/dev` @ `84968efb94`) · Branch: `publish/skill-adherence`

## Summary for review

After summary compaction, selected loaded skills are re-injected verbatim as durable synthetic messages under a fixed wrapper, so hard baseline instructions survive unchanged without re-triggering setup. A two-guard ladder (share 10/25/50% on one denominator, plus `total >= E`) prevents a re-injection loop. Config-driven modes `off` (default), `big`, `custom`; subagents opt-in only. No new table, migration, event type, or prompt cache invalidation.

## Contract (`packages/core/src/session/skill-adherence.ts`)

Pure, Effect-free and DB-free so config normalization, the runner, and deterministic tests share one definition.

| Function | Contract |
|---|---|
| `decode` | `compaction.skills` → `Settings`; unknown/missing `mode`, empty `custom.include`, invalid `warn` ordering or non-boolean `agents` fail with field path |
| `validateInclude` | every `custom.include` ID must exist in `Skill.Service.list()`; unknown IDs are a visible config error (C3) |
| `agentEnabled` | `off` → false; explicit `agents[id]` wins; otherwise subagents off, main agents on (C6) |
| `omitListB` | in `big` for enabled agents, replace Liste B in recent compaction text with a short notice (names, tokens, share); Liste A stays (C8) |
| `WRAPPER` / `wrap` | fixed prefix "already active, do not restart setup", then full `skill.text` (03.1) |
| `candidates` | `off` → none; `custom` → configured order, deduplicated; `big` → all loaded minus runtime exclusions |
| `measure` | `skillTokens` from `wrap`, `total = baseTokens + skillTokens`, `share = skillTokens / total * 100`; level `ceiling` if `total >= ceiling`, else `stop`/`strong`/`notice`/`none` from `warn` |
| `notice` | visible text with skill names, total, skill tokens, share, E, and level message |
| `haltOutcome` | `question` permitted → `"question"`, denied → `"fail-closed"` (03.6) |
| `injectionKey` | `${compactionSeq}:${skillID}` for deterministic replay idempotency |

## Service (`packages/core/src/session/skill-adherence-service.ts`)

- Hooked after `Compaction.Ended` in `session/compaction.ts` with the resolved `Settings`, effective ceiling `E` (`triggerCeiling` from package 1), `baseTokens`, `agent`, `session`, `compactionSeq`, and `native`.
- **Replay guard:** queries `SessionEvent.Synthetic` rows with `metadata.skillAdherence.compactionSeq` before injecting; `SessionHistory.synthetics` is the same epoch boundary.
- **Durable activation sources (§03.5):** `skill` messages, `user` messages with `message.skills` that carry text, and prior `reinject` synthetics (prefix stripped).
- **Durable runtime opt-outs:** synthetic control messages with `metadata.skillAdherence: { kind: "exclude" | "include", skill }`, empty prompt text, ordered by `seq`; last control per skill wins. No new table, migration, event type, or inheritance into children/forks; reverted with the normal synthetic boundary.
- **Halt:** publishes visible notice instructing the agent to call `question` (`multiple: true`); `Permission.Policy.evaluate(policy, "question", "*")` denies → fail-closed with explicit notice, no dialog attempt. The service does **not** auto-evaluate question answers; the agent records choices via `exclude`/`include`.
- **Native compaction:** provider-owned, publishes only the visible notice, no re-injection (03.7).
- **`big.followup`:** accepted for config compatibility, fixed `true` per §03.7; new skills loaded later in the session are always picked up, no static exclusion list.

## Files and why each changed

| File | Change | Why |
|---|---|---|
| `packages/schema/src/config/compaction.ts` | `SkillSettings` | published config JSON schema |
| `packages/core/src/config/normalize.ts` | `normalizeCompactionSkills` | config validation with field path |
| `packages/core/src/config/plugin/observers.ts` | live `skills` observer | config reload reaches active sessions |
| `packages/core/src/session/skill-adherence.ts` | pure contract | one authoritative spec |
| `packages/core/src/session/skill-adherence-service.ts` | `Effect` service + `Layer` | durable synthetic injection, opt-out, halt |
| `packages/core/src/session/compaction.ts` | hook after `Compaction.Ended`, `Settings.skillAdherence` | runs at the exact boundary with measured ceiling |
| `packages/core/src/session/recent-text.ts` | Liste B suppression in `big` | avoids duplicate skill listing / prompt waste |
| `packages/core/src/session/context.ts`, `history.ts`, `runner/to-llm-message.ts` | synthetic boundary helpers | durable synthetic messages render correctly in LLM history |
| `services/site/src/docs/content/compaction.mdx` | user docs, **no new headings** | keeps 17 locale translations structurally valid |
| `packages/core/test/session-skill-adherence.test.ts` | S01–S16 contract tests | pins decode, candidates, ladder, notice, halt, keys, wrapper |
| `packages/core/test/session-skill-adherence-service.test.ts` | 6 integration tests with in-memory SQLite | pins injection, opt-out, exclude/include precedence, halt fail-closed, epoch idempotency |

## Review checklist

1. Does `mode: "off"` leave the baseline byte-for-byte unchanged?
2. Is the wrapper constant across all skills and compactions (prompt-cache preservation, no re-trigger)?
3. Is there exactly **one** denominator for the 10/25/50 ladder, including planned skill tokens, and does `total >= E` halt independently of share?
4. Are unknown `custom.include` IDs a visible load error, not silent omission?
5. Are subagents off unless explicitly opted in by agent ID?
6. Are runtime opt-outs session-local, revert-safe, and non-inherited, with last control message winning?
7. Is `question` fail-closed when denied, and is native compaction notice-only?
8. Are `WHY:` comments present on wrapper, one-denominator, halt, idempotency, and `big.followup` decisions?

## Verification

```bash
cd packages/core && bun test test/session-skill-adherence.test.ts test/session-skill-adherence-service.test.ts
cd packages/core && bun test test/config/normalization.test.ts \
  test/session-compaction.test.ts test/session-compaction-threshold.test.ts \
  test/session-compaction-transport.test.ts test/session-native-compaction.test.ts
bun run check
cd services/site && bun typecheck && bun src/docs/script/check-translations.ts && bun run build
```

## Known limits

- S17 (revert) relies on the normal synthetic revert boundary; no dedicated revert test.
- `question` selection is executed by the agent with the existing tool, not auto-evaluated by the service.
- No live TUI or nightrun acceptance; all evidence is deterministic and local.
