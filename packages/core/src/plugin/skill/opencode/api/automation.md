# automation

## GET /api/experimental/automation (experimental)

List automations, oldest first.

Parameters:
- `sessionID?: string` Only automations created by this Session.
- `directory?: string` Only automations in the project that owns this directory.

Returns: `{ data: ExperimentalAutomation.Info[] }`

## POST /api/experimental/automation (experimental)

Create an automation that sends a prompt, runs a Code Mode program, or runs a shell command at a time, every interval, or on a cron. Creating an MCP event watch requires the automation_create tool in a local session; a session ID over HTTP is not a watch authorization.

Body:
- `sessionID?: string`
- `directory?: string` Where it runs when there is no Session. Defaults to the server user's home folder.
- `name: string` A short label shown in lists.
- `trigger: ExperimentalAutomation.Trigger`
- `action: ExperimentalAutomation.ActionInput`
- `expires?: string` When it stops for good: an instant, a wall-clock time in tz, or "in 8 hours".
- `timeout?: string` Max run duration for code and shell only, like "10 minutes" (no limit if unset).
- `state?: unknown` Initial JSON state (`input.state` for code actions). Defaults to `null`.

Returns: `{ data: ExperimentalAutomation.Info }`

## GET /api/experimental/automation/{automationID} (experimental)

Read one automation.

Returns: `{ data: ExperimentalAutomation.Info }`

## PATCH /api/experimental/automation/{automationID} (experimental)

Update an automation in place, keeping its id, session, run count, and omitted fields. A new trigger or expires reactivates a done automation (a paused one stays paused), and runs in progress finish with the old settings. Updating an MCP event watch requires the automation_update tool in a local session.

Body:
- `name?: string` A short label shown in lists.
- `trigger?: ExperimentalAutomation.Trigger`
- `action?: ExperimentalAutomation.ActionInput`
- `expires?: string | false` When it stops for good: an instant, a wall-clock time in tz, "in 8 hours", or false to remove.
- `timeout?: string | false` Max run duration for code and shell only, like "10 minutes", or false to remove.
- `state?: unknown`

Returns: `{ data: ExperimentalAutomation.Info }`

## DELETE /api/experimental/automation/{automationID} (experimental)

Delete an automation.

Returns: nothing

## POST /api/experimental/automation/{automationID}/pause (experimental)

Stop an automation from running until it is resumed.

Returns: `{ data: ExperimentalAutomation.Info }`

## POST /api/experimental/automation/{automationID}/resume (experimental)

Resume a paused automation. A missed `at` runs once; repeating timers resume at their next slot. Event watches request replay from their saved cursor.

Returns: `{ data: ExperimentalAutomation.Info }`

## POST /api/experimental/automation/{automationID}/run (experimental)

Run an active timer automation once now. Its schedule stays as it was, so it still runs at its next slot. Event automations run only when their event arrives.

Returns: `{ data: ExperimentalAutomation.Info }`

## Types

- `ExperimentalAutomation.ActionInput`: `ExperimentalAutomation.PromptActionInput | ExperimentalAutomation.CodeActionInput | ExperimentalAutomation.ShellActionInput` What it does: { type: "prompt", prompt, to? } sends a prompt; { type: "code", code, args? } runs Code Mode; { type: "shell", command } runs a fixed shell command.
- `ExperimentalAutomation.CodeActionInput`: `{ type: "code"; code: string; args?: unknown }`
- `ExperimentalAutomation.Info`: `{ id, name, projectID, sessionID, directory, trigger, tz, action, expires, status, nextDueAt, runCount, lastRunAt, lastOutcome, lastOutput, timeout, running, state, time }`
- `ExperimentalAutomation.PromptActionInput`: `{ type: "prompt"; prompt: string; to?: ExperimentalAutomation.Target }`
- `ExperimentalAutomation.ShellActionInput`: `{ type: "shell"; command: string }`
- `ExperimentalAutomation.Target`: `{ session: string; subagent?: unknown; model?: unknown } | { subagent: string; session?: unknown; model?: string }`
- `ExperimentalAutomation.Trigger`: `ExperimentalAutomation.Trigger.At | ExperimentalAutomation.Trigger.Every | ExperimentalAutomation.Trigger.Cron | ExperimentalAutomation.Trigger.Event` When it runs: { type: "at", at: "in 20 minutes" | "2026-10-27T09:00" }, { type: "every", every: "1 hour" } or { type: "cron", cron: "0 9 * * 1-5" }, each with an optional tz. Or { type: "event", server, event, args? } for an event from a connected MCP server.
- `ExperimentalAutomation.Trigger.At`: `{ type: "at"; at: string; tz?: string }`
- `ExperimentalAutomation.Trigger.Cron`: `{ type: "cron"; cron: string; tz?: string }`
- `ExperimentalAutomation.Trigger.Event`: `{ type: "event"; server: string; event: string; args?: Record<string, unknown> }`
- `ExperimentalAutomation.Trigger.Every`: `{ type: "every"; every: string; tz?: string }`
