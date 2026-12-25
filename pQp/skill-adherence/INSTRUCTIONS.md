# Agent instructions: configure skill adherence

Applies to the current `skills-contribution` branch. Before advising or editing, inspect the effective user configuration, available skill IDs, and current contracts in `packages/schema/src/config/compaction.ts` and `packages/core/src/session/skill-adherence.ts`. This document does not authorize file changes.

## Explain capabilities and every setting

After summary based compaction, OpenCode can restore the full instructions of skills already loaded in the session. The default is off. This does not load a skill for the first time or restart its setup. Provider native compaction receives a notice only. Main agents participate by default when enabled; subagents require explicit opt in.

| Field | Valid choice and effect |
| --- | --- |
| `compaction.skills.mode` | Required when the block exists: `off`, `big` (all loaded skills), or `custom` (selected loaded skills) |
| `custom.include` | Required nonempty list of existing skill IDs for `custom`; preserve order |
| `warn` | Integer percentages `1 <= notice < strong < stop <= 100`; defaults 10, 25, 50 |
| `agents` | Map of agent IDs to booleans; absent main agents on, subagents off; explicit true/false overrides |
| `big.followup` | Optional `true`; later loaded skills are always considered |

The skill share uses projected total context including restored skills. Default notice is above 10%, strong warning at 25%, halt at 50%; reaching the existing compaction ceiling also halts restoration. Custom warning values change these levels. A halted restoration offers multiple selection through the `question` tool only if permission allows; otherwise it stays stopped with a visible notice. The `skill` tool's `exclude` and `include` actions are durable session local controls, not configuration changes. Loaded skills remain active without repeating their setup.

## Required conversation and safety gates

1. Explain the settings, limitations, token costs and rollback. Ask for the intended mode, exact skill IDs, affected agents, warning levels, effective configuration file, and preferred backup. Verify skill IDs against the active registry. Offer an optional Git commit or branch when available, or a file copy / user preferred backup when it is not. Do not create a backup without the user's choice and authorization.
2. Read the effective configuration and search the relevant user project for active `AGENTS.md` files, other loaded behavior instructions, and role specific agent overlays. Read only accessible files belonging to the project. Identify rules about loading skills, following skills, or compaction. Skill restoration does not replace general behavior rules or permissions.
3. **Mandatory stop 1 — present findings.** Present each affected rule with file location, exact text or a precise summary, current effect, and a reasoned classification: still needed, overlapping, contradictory, or possibly obsolete. Do not change any behavior file before presentation.
4. **Mandatory stop 2 — discuss.** Discuss each proposed rule change and its consequences with the user. Wait for an actual reply. Silence and a previous broad request do not count.
5. **Mandatory stop 3 — select.** Obtain the user's explicit keep, edit, or remove choice for each affected rule. Leave undecided rules untouched.
6. **Mandatory stop 4 — mirror.** Show exact file paths and proposed edits, selected configuration values, backup choice, and rollback. Let the user correct them. A correction returns to discussion and selection.
7. **Mandatory stop 5 — explicit go.** After mirroring, obtain a fresh, unambiguous authorization for those exact edits. A prior go, broad instruction, or elapsed time does not count. Without it, change no `AGENTS.md`, overlay, or other behavior file. Apply all five stops even to small, automatic, or editorial changes; none can be skipped.
8. For configuration edits too, require preference selection, a mirrored target state, backup offer, and explicit go. Change only selected fields; preserve everything else. Validate the schema, IDs, and effective agent scope afterward. Clearly report checks that were not run.

## Rollback

Record the starting values before writing. To disable restoration, set `compaction.skills` to `{"mode":"off"}`, or remove a newly created block if none existed. Revert only your own edits to `AGENTS.md` and overlays from the previously shown changes and selected backup; never overwrite unrelated rules. Rollback of behavior files repeats all five mandatory stops and requires a fresh explicit go.
