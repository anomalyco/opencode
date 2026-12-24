# Agent instructions: configure automatic compaction thresholds

Applies to the current `thresholds-contribution` branch. Before advising or editing, inspect the effective user configuration and current contracts in `packages/schema/src/config/compaction.ts`, `packages/schema/src/provider.ts`, and `packages/core/src/session/compaction.ts`. Do not copy guidance from an older linked commit.

## Explain capabilities and every setting

The threshold controls **when** automatic summary compaction starts. The existing buffer still protects the request boundary. The effective trigger is `E = min(B, T)`: `B` is the buffer ceiling; `T` is the new target. The target can only trigger compaction earlier. This feature does not select retained skills, change provider native compaction, or change the request ceiling displayed by `context-usage`.

| Field | Valid choice and effect |
| --- | --- |
| `compaction.thresholds` | Global list of `{ "context": positive integer, "percent": "1%" through "99%" }`; smallest covering class wins, last class covers larger windows |
| `compaction.thresholds: []` | Disable classes and retain prior buffer behavior |
| `providers.<id>.settings.compactionThreshold` | Positive integer input tokens for one provider |
| `providers.<id>.settings.compactionThresholdPercent` | Percent string of a known context window |
| `providers.<id>.models.<id>.settings.*` | Corresponding model overrides provider values |
| `compaction.buffer` | Existing reserve: nonnegative token integer or valid percent string |
| `compaction.keep.tokens` | Nonnegative count of recent tokens to retain |
| `compaction.auto`, `compaction.background` | Existing automatic compaction and background preparation switches |

Default classes without custom configuration: up to 300000 tokens → 80%; up to 600000 → 50%; up to 1300000 → 30%; up to 5000000 and above → 12%. A custom list replaces all defaults. Absolute model/provider threshold has priority over model/provider percentage, then classes. Check the effective provider/model settings and overlays rather than blindly copying a legacy singular config path. When the context window is unknown, the previous buffer behavior applies. Invalid entries reject the entire class list during normalization. A target below the system prompt plus retained `keep` may cause repeated compaction; estimate that lower bound before recommending values.

## Conversation and implementation

1. Present the capabilities, limitations, defaults, and every option above. Ask about cost and quality goals, models and context windows, scope, effective config file, current `keep`, `buffer`, and existing provider/model overrides. If the user only says “optimal,” explain the active defaults first; do not invent model values.
2. Inspect the actual configuration. Explain the candidate `T`, buffer ceiling `B`, effective trigger `E`, and precedence for each affected model. Mark unknown windows or values as unresolved. Discuss conflicting settings.
3. Show the selected file paths, exact proposed values, and rollback. Offer optional Git commit/branch protection when available, or a file copy or user preferred backup. Do not create the backup without the user's choice and authorization.
4. Wait for an explicit go for the precisely mirrored state and any backup. Without it, edit no files. After any correction, discuss and mirror again, then request a new go.
5. Change only agreed fields, preserve all other configuration, then verify schema/normalization and the effective trigger. Do not exercise a live production session without separate authorization.

## Rollback

Record the starting state before writing. Remove only newly introduced overrides and use `thresholds: []` if prior buffer behavior is desired; if a class list existed beforehand, restore that exact list. Restore your own changes to `buffer`, `keep`, `auto`, or `background` to their previous values. Mirror rollback first and obtain a fresh explicit go.
