# Plan: Skill adherence after compaction

Date 2026-12-24 · Implementation outline and acceptance (concise; details in `DEVELOPER.md` and `PAPER.md`)

## Goal

Selected loaded skills remain fully and unchanged as hard instructions in context after summary compaction, without re-triggering setup and without a re-injection loop. Mode, selection, thresholds and agent scope are configurable via `compaction.skills`.

## Order

1. **Contract (`skill-adherence.ts`)**: `decode`, `validateInclude`, `agentEnabled`, `omitListB`, `WRAPPER`/`wrap`, `candidates`, `measure`, `notice`, `haltOutcome`, `injectionKey`; 14 contract tests S01–S16.
2. **Schema + config**: `SkillSettings` in `packages/schema/src/config/compaction.ts`, validation in `normalize.ts`, live observer in `observers.ts`.
3. **Service (`skill-adherence-service.ts`)**: hook after `Compaction.Ended`, durable synthetic injection, `exclude`/`include` control messages, epoch idempotency via `compactionSeq`, halt with `question` permission check, native notice.
4. **History**: `recent-text.ts` (Liste B suppression in `big`), `context.ts`, `history.ts`, `runner/to-llm-message.ts` for the synthetic boundary.
5. **Docs**: extend `services/site/src/docs/content/compaction.mdx` without new headings (17 locale translations remain structurally valid).
6. **Integration tests**: 6 cases with `TestDatabase.replacement` + mocked `Skill.Service` and explicit agent permissions.

## Acceptance criteria

- `off` leaves the baseline unchanged; `big` keeps all loaded skills, `custom` exactly `include` in configured order.
- Full skill text + constant wrapper; no truncation, no setup restart.
- One ladder (10/25/50 %) on `total = baseTokens + skillTokens`, plus `total >= E` as a second guard.
- Halt injects nothing, publishes a visible notice, `question` fails closed when denied.
- Subagents off without `agents` opt-in; runtime opt-out session-local, last control message wins, not inherited.
- No new table/migration/event type; idempotency per `compactionSeq`.
- Deterministic: 20/20 adherence tests, 151/151 extended core suites, `bun run check` 35/35, site build 2124 pages.

## Provenance

Idea and decisions: `pQp/OpenCode-Skill-Compliance-Compaction-Adherence.md` (internal branch).
Full implementation plan and acceptance protocol §11: `pQp/OpenCode-Skill-Adherence-Plan.md` (internal branch).
Code: commits `878b8d4d6c`, `852ffb01b9`, `13b60e23a7` on `origin/dev` @ `32b6188ec4`,
stacked on `publish/compaction-thresholds` (= `upstream/dev` @ `84968efb94` + package 1), without conflicts.
