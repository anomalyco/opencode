# Paper: Skill adherence after compaction

Date 2026-12-24 · Paper on the problem, reasoning, implementation and why it is built this way
Implementation: `publish/skill-adherence` · Operation: `README.md`, `INSTRUCTIONS.md`
Predecessor paper: `pQp/compaction-thresholds/PAPER.md` (decides *when*, this decides *what survives*)

## 1 · The problem

Before compaction, OpenCode treats loaded skills as hard instructions. Afterwards they are at best a name in a list, a path, or a mention in the summary. For optional helpers that is enough; for baseline rules it is not. A skill like the TO-DO state machine is not a suggestion, it is the agent's operating manual. If it degrades into an option after compaction, the behavior of the session changes without any error being reported.

The real problem is therefore not "text lost", but **loss of status while staying silent**.

The obvious countermeasure – replaying every skill text after compaction – creates a new problem: skill texts are themselves a substantial part of the context. Re-injecting them unmeasured can trigger compaction again immediately (or reach the threshold from package 1 on its own). Fidelity turns into a loop.

## 2 · The reasoning

Four decisions carry the design.

**First: re-injection as a durable synthetic, not as an instruction source.**
OpenCode already has a clean boundary for durable follow-up messages (`SessionEvent.Synthetic`, as used by `SessionInstructions`). A skill is published as a full text in exactly that form. This keeps the normal system prompt – and thus the prompt cache – stable; adding a new instruction source per compaction would destroy the cache on every cycle.

**Second: a constant wrapper instead of a new instruction per skill.**
Every re-injected skill starts with the same fixed sentence: *already active, do not restart setup, do not change state*. This frames the text as a continuation, not a fresh order. The skill can keep enforcing its own rules as binding without replaying its initialization ritual. The constant is deliberately identical for all skills and all cycles.

**Third: configuration instead of prompt heuristics.**
Whether `off`, `big` or `custom`, which thresholds apply and which subagents are included is stated exclusively in `compaction.skills`. No frontmatter flag in skills, no implicit list in the prompt, no "this might be important" guessing. Behavior is deterministic, reviewable and controllable via `opencode.json`.

**Fourth: two independent loop guards on one denominator.**
The skill share is not measured against the context *before* injection, but against the *projected* context `total = baseTokens + skillTokens` – the same denominator for all three levels (10 % notice, 25 % strong warning, 50 % halt). In addition, `total >= E`, where `E` is the effective compaction threshold from package 1, halts independently of share. Re-injection can therefore **never drive itself into** the next compaction.

## 3 · Why the implementation is clean

1. **No second state, no migration.** Both re-injection (`kind: "reinject"`) and runtime opt-outs (`kind: "exclude" | "include"`) live in `metadata.skillAdherence` on the same `SessionEvent.Synthetic` messages. The last control message per skill wins, so re-enabling clears a prior opt-out. Revert, restart and idempotency are handled by the normal synthetic boundary; child/fork sessions inherit nothing.
2. **Idempotency per epoch.** `compactionSeq` in the metadata makes replaying the same compaction harmless: the service checks before injecting whether this epoch was already injected. No duplicate skill text on event replay.
3. **Durable sources instead of shadow tracking.** Which skills were actually loaded is read from existing history (`skill` messages, user messages with `message.skills`, earlier `reinject` synthetics). No parallel in-memory state that could drift after a restart or compaction.
4. **Halt is visible, not magical.** At `stop` or `ceiling`, the service publishes a visible notice with skill names, token counts, share and `E`, and instructs the agent to call `question` (`multiple: true`). The service does **not** auto-evaluate answers – there is no hidden second channel. If `question` permission is missing, it fails closed with an explicit notice and no dialog attempt.
5. **`big` cleans up.** In `big`, the skill enumeration in the compaction output (Liste B) is replaced by a short notice with names, tokens and share, while Liste A stays. Otherwise the same skills would appear twice in context and artificially inflate the share.
6. **Subagents are off by default.** A subagent is driven by its parent; unwanted re-injection would fill its context with rules the parent already carries. An explicit `agents: { "<id>": true }` is the only way in.
7. **Compatibility without special-case logic.** `big.followup` is accepted for config compatibility but fixed `true`: newly loaded skills are always picked up. There is deliberately no static exclusion list.
8. **WHY-in-code + contract tests.** Every critical decision (wrapper, one denominator, halt, epoch key, `big.followup`) is justified in the source and protected by 14 contract plus 6 integration tests with in-memory SQLite against regression.

## 4 · The limits we deliberately set

- **Native compaction belongs to the provider.** No re-injection there, only the visible notice. Manipulating native windows would require rebuilding provider-managed context and would break on every provider update.
- **The agent chooses, the service computes.** The 50 % decision is deterministic; selecting which skills to keep is a user decision through the existing `question` tool. This keeps responsibilities clean.
- **No performance claim without measurement.** Token estimation uses the existing `Token.estimate`; thresholds are deliberately conservative (10/25/50 %) and not tuned to a single provider.
- **Revert is implicit, not separately tested (S17).** It relies on the normal synthetic revert boundary; a dedicated revert test would be extra work, not a wrong one.
- **No live TUI/nightrun acceptance.** All evidence is deterministic and local (20/20 adherence tests, 151/151 extended core suites, site build).

## 5 · Core statement

The solution makes skills **binding again after compaction without starting them again**. The fixed wrapper solves the triggering problem, the constant synthetic form solves the cache problem, configuration solves the control problem, and the two guards on one denominator solve the loop problem. All of this without a new table, without a migration, and without truncating a single skill text.
