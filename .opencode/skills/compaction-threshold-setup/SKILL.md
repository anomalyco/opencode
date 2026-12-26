---
name: compaction-threshold-setup
description: Use when a user wants to understand, configure, tune, activate, or roll back automatic context-size compaction thresholds.
---

# Set up compaction thresholds together

Read `pQp/compaction-thresholds/INSTRUCTIONS.md` on this branch and follow it completely. First explain all options and limits; ask about goals, models, windows, and effective configuration. Explain the effective trigger with `E = min(B, T)`; check precedence and the lower bound from the system prompt and `keep`.

Before any file edit, show the selected target state, rollback, and optional Git or backup offer. Wait for an explicit go. If information is missing or the proposal changes, discuss and mirror again. Use current branch sources; do not claim skill restoration from the other PR branch.
