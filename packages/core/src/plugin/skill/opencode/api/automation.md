# automation

## GET /api/automation

List automations, oldest first by creation time and ID, skipping automations whose directory disables them. Pass cursor.next to read the following page.

Parameters:
- `projectID?: string` Only automations belonging to this project.
- `sessionID?: string` Only automations created by this Session.
- `status?: "active" | "paused" | "done"` Only automations in this lifecycle status.
- `limit?: string` Maximum number of automations to return (1-200). Defaults to 50.
- `cursor?: string` Opaque cursor from a previous page's cursor.next. It carries that page's filters, so projectID, sessionID, and status are ignored.

Returns: `Automation.ListResponse`

## POST /api/automation

Create a timer automation owned by a Session that sends a prompt, runs a Code Mode program, or runs a shell command at an instant, every interval, or on a cron. MCP event watches are read-only over HTTP and must be created with the automation_create tool in a local session.

Body:
- `sessionID: string`
- `name: unknown`
- `trigger: Automation.TimerTrigger`
- `action: Automation.ActionInput`
- `expires?: number`

Returns: `{ data: Automation.Info }`

## GET /api/automation/{automationID}

Read one automation.

Returns: `{ data: Automation.Info }`

## PATCH /api/automation/{automationID}

Update an automation in place, keeping its id, session, run count, and omitted fields. Pass null to clear expires, args, timeout, or state. Switching action.type returns 409; remove and recreate the automation instead. Changing an MCP event watch's trigger or executable requires the automation_update tool in a local session.

Body:
- `name?: string`
- `trigger?: Automation.TimerTrigger`
- `expires?: number`
- `action?: Automation.ActionUpdate`

Returns: `{ data: Automation.Info }`

## DELETE /api/automation/{automationID}

Delete an automation.

Returns: nothing

## POST /api/automation/{automationID}/pause

Stop an automation from running until it is resumed. Idempotent when already paused; returns 409 when done.

Returns: `{ data: Automation.Info }`

## POST /api/automation/{automationID}/resume

Resume a paused automation. A missed `at` runs once; repeating timers resume at their next slot; event watches request replay from their saved cursor. Idempotent when already active; returns 409 when done.

Returns: `{ data: Automation.Info }`

## POST /api/automation/{automationID}/run

Run an active timer automation once now without changing its schedule. Returns 409 when paused, done, already running, or backed by an MCP event watch.

Returns: `{ data: Automation.Info }`

## Types

- `Automation.Action`: `Automation.Action.Prompt | Automation.Action.Code | Automation.Action.Shell`
- `Automation.Action.Code`: `{ type: "code"; code: string; args?: unknown; state: unknown; timeout?: number }`
- `Automation.Action.Prompt`: `{ type: "prompt"; prompt: string; to: Automation.Target }`
- `Automation.Action.Shell`: `{ type: "shell"; command: string; timeout?: number }`
- `Automation.ActionInput`: `Automation.PromptActionInput | Automation.CodeActionInput | Automation.ShellActionInput`
- `Automation.ActionUpdate`: `Automation.ActionUpdate.Prompt | Automation.ActionUpdate.Code | Automation.ActionUpdate.Shell`
- `Automation.ActionUpdate.Code`: `{ type: "code"; code?: string; args?: unknown; timeout?: number; state?: unknown }`
- `Automation.ActionUpdate.Prompt`: `{ type: "prompt"; prompt?: string; to?: Automation.Target }`
- `Automation.ActionUpdate.Shell`: `{ type: "shell"; command?: string; timeout?: number }`
- `Automation.CodeActionInput`: `{ type: "code"; code: unknown; args?: unknown; state?: unknown; timeout?: number }`
- `Automation.Info`: `{ id: string; name: string; projectID: string; sessionID?: string; directory: string; schedule: Automation.Schedule; action: Automation.Action; running: boolean; runCount: number; last?: Automation.LastResult; time: Automation.Time }`
- `Automation.LastResult`: `Automation.LastResult.Fired | Automation.LastResult.Late | Automation.LastResult.Skipped | Automation.LastResult.Failed | Automation.LastResult.Disabled | Automation.LastResult.Expired`
- `Automation.LastResult.Disabled`: `{ type: "disabled"; at?: number }`
- `Automation.LastResult.Expired`: `{ type: "expired"; at?: number }`
- `Automation.LastResult.Failed`: `{ type: "failed"; at?: number; output?: string }`
- `Automation.LastResult.Fired`: `{ type: "fired"; at?: number; output?: string; sessionID?: string }`
- `Automation.LastResult.Late`: `{ type: "late"; at?: number; output?: string; sessionID?: string }`
- `Automation.LastResult.Skipped`: `{ type: "skipped"; at?: number; output?: string }`
- `Automation.ListResponse`: `{ data: Automation.Info[]; cursor: { next } }`
- `Automation.PromptActionInput`: `{ type: "prompt"; prompt: unknown; to?: Automation.Target }`
- `Automation.Schedule`: `Automation.Schedule.Timer | Automation.Schedule.Watch`
- `Automation.Schedule.Timer`: `{ type: "timer"; trigger: Automation.TimerTrigger; state: Automation.TimerState }`
- `Automation.Schedule.Watch`: `{ type: "watch"; trigger: Automation.Trigger.Event; state: Automation.WatchState }`
- `Automation.ShellActionInput`: `{ type: "shell"; command: unknown; timeout?: number }`
- `Automation.Target`: `Automation.Target.Session | Automation.Target.Subagent`
- `Automation.Target.Session`: `{ type: "session"; sessionID: string }`
- `Automation.Target.Subagent`: `{ type: "subagent"; agent: string; model?: Model.Ref }`
- `Automation.Time`: `{ created: number; updated: number; expires?: number; lastRun?: number }`
- `Automation.TimerState`: `Automation.TimerState.Active | Automation.TimerState.Paused | Automation.TimerState.Done`
- `Automation.TimerState.Active`: `{ type: "active"; nextDue: number }`
- `Automation.TimerState.Done`: `{ type: "done"; reason: "finished" | "expired" }`
- `Automation.TimerState.Paused`: `{ type: "paused"; nextDue: number }`
- `Automation.TimerTrigger`: `Automation.Trigger.At | Automation.Trigger.Every | Automation.Trigger.Cron`
- `Automation.Trigger.At`: `{ type: "at"; at: number }`
- `Automation.Trigger.Cron`: `{ type: "cron"; cron: unknown; tz: unknown }`
- `Automation.Trigger.Event`: `{ type: "event"; server: string; event: string; args?: Record<string, unknown> }`
- `Automation.Trigger.Every`: `{ type: "every"; every: unknown }`
- `Automation.WatchState`: `Automation.WatchState.Active | Automation.WatchState.Paused | Automation.WatchState.Done`
- `Automation.WatchState.Active`: `{ type: "active" }`
- `Automation.WatchState.Done`: `{ type: "done"; reason: "finished" | "expired" }`
- `Automation.WatchState.Paused`: `{ type: "paused" }`
- `Model.Ref`: `{ id: string; providerID: string; variant?: string }`
