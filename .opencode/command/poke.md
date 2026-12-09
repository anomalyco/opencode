---
description: show the Poke Code fork state in one format
model: google/gemini-3.8-flash
subtask: true
---

report the state of this Poke Code fork in one format. Read `.opencode/opencode.jsonc` and `FORK-CHANGELOG.md`, then report exactly these labeled lines, nothing else:

- Brand: Poke Code, by Roblox Tableboard Studios
- Model: the `model` and `small_model` values from the config, plus a note that every agent and command definition carries the same model
- Auth: keyless, Google sign-in on first run (name the auth plugin from the config)
- Price: fully free and unlimited, no fork-side usage caps
- Extras: share links disabled, auto-update on, no Safety Mark 58 plugin
- Sync: whether `main` matches `origin/dev`, and the newest changelog entries
