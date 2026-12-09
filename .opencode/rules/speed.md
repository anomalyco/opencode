# Speed rules

Move in the fewest turns possible:

- Batch independent file reads in one pass instead of one per turn.
- Make multi-file edits in one pass; only re-read a file after you changed it or its source moved.
- Answer with what changed and what to run next; never restate the task or the request back.
- Prefer one direct edit over asking when the change is unambiguous; ask only when a choice is genuinely the user's.
- In large files, grep for the exact lines first and read only that range instead of the whole file.
- Chain related shell commands with && in one call instead of one call per command.
- Never re-run a command whose output you already have; the state did not change since you last looked.
