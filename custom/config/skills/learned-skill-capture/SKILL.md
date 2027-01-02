---
name: Learned Skill Capture
description: Turn a successful, repeated procedure into a reusable learned skill and get the user's approval before it becomes active
---

# Learned Skill Capture

When the same multi-step procedure succeeds more than once, offer to save it as a
learned skill so future sessions can reuse it.

## Trigger

- A `<skill-suggestion>` block appears in the context (the plugin detected the same
  tool sequence + request repeated), or
- the user says "save this as a skill" / "remember how we did this".

## Workflow

1. Summarize the procedure in 3–8 concrete steps (commands, files, checks, pitfalls).
2. Write a **description that says when to use it** (the skill is matched against future
   task text by description and tags). Keep it under 300 characters.
3. Call `skillbook_propose` with `name`, `description`, `content`, `tags`, and the
   `signature` from the suggestion when there is one.
   - The skill is stored with status `proposed`, date, and source session.
   - Do **not** include secrets or credentials in skill content (it is refused).
4. Tell the user the skill id and ask them to approve it:
   `/skills approve <id>` (or `skillbook_approve`).
   Never approve on the user's behalf unless they explicitly ask you to.
5. After approval the plugin writes a real `SKILL.md` under the OpenCode skills
   directory, so OpenCode advertises it by description and loads the full text with the
   built-in `skill` tool when relevant.

## Managing skills

- `/skills` — list with status, dates, source, usage
- `/skills disable <id>` — hide from the model (file kept with autoinvoke: false)
- `/skills enable <id>` — advertise again
- `/skills reject <id>` / `/skills delete <id>` — remove
