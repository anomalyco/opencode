/** @deprecated Use `Automation` from `@opencode/schema/automation`. Removed in the next minor. */
export * as AutomationLegacy from "./automation-legacy.js"

import { Schema } from "effect"
import { Agent } from "./agent.js"
import { DurationString, ID, Outcome, Status } from "./automation.js"
import { ProjectID } from "./project-id.js"
import { DateTimeUtcFromMillis, NonNegativeInt, optional } from "./schema.js"
import { SessionID } from "./session-id.js"

const zone = {
  tz: Schema.String.annotate({
    description: "IANA time zone. Defaults to the configured timezone, then the server's local zone.",
  }).pipe(optional),
}

/** @deprecated Use `Automation.At`. Removed in the next minor. */
export const At = Schema.Struct({
  type: Schema.tag("at"),
  at: Schema.String.annotate({
    description: 'An instant with an offset, a wall-clock time in tz such as "2026-10-27T09:00", or "in 10 minutes".',
  }),
  ...zone,
}).annotate({ identifier: "ExperimentalAutomation.Trigger.At" })
/** @deprecated Use `Automation.At`. Removed in the next minor. */
export interface At extends Schema.Schema.Type<typeof At> {}

/** @deprecated Use `Automation.Every`. Removed in the next minor. */
export const Every = Schema.Struct({ type: Schema.tag("every"), every: DurationString, ...zone }).annotate({
  identifier: "ExperimentalAutomation.Trigger.Every",
})
/** @deprecated Use `Automation.Every`. Removed in the next minor. */
export interface Every extends Schema.Schema.Type<typeof Every> {}

/** @deprecated Use `Automation.Cron`. Removed in the next minor. */
export const Cron = Schema.Struct({ type: Schema.tag("cron"), cron: Schema.String, ...zone }).annotate({
  identifier: "ExperimentalAutomation.Trigger.Cron",
})
/** @deprecated Use `Automation.Cron`. Removed in the next minor. */
export interface Cron extends Schema.Schema.Type<typeof Cron> {}

/** @deprecated Use `Automation.EventTrigger`. Removed in the next minor. */
export const Event = Schema.Struct({
  type: Schema.tag("event"),
  server: Schema.NonEmptyString,
  event: Schema.NonEmptyString,
  args: Schema.Record(Schema.String, Schema.Json).pipe(optional),
}).annotate({ identifier: "ExperimentalAutomation.Trigger.Event" })
/** @deprecated Use `Automation.EventTrigger`. Removed in the next minor. */
export interface Event extends Schema.Schema.Type<typeof Event> {}

/** @deprecated Use `Automation.Trigger`. Removed in the next minor. */
export const Trigger = Schema.Union([At, Every, Cron, Event]).pipe(
  Schema.toTaggedUnion("type"),
  Schema.annotate({ identifier: "ExperimentalAutomation.Trigger" }),
)
/** @deprecated Use `Automation.Trigger`. Removed in the next minor. */
export type Trigger = typeof Trigger.Type

/** Declares a variant field absent, so `{ session, subagent }` fails instead of silently dropping one. */
const absent = Schema.optionalKey(Schema.Never)

/** A model written "providerID/modelID", or "providerID/modelID#variant" to include a variant. */
const model = Schema.String.check(Schema.isPattern(/^[^/#]+\/[^#]+(?:#[^#]+)?$/u)).annotate({
  description: 'A model written "providerID/modelID", or "providerID/modelID#variant" to include a variant.',
})

/** @deprecated Use `Automation.Target`. Removed in the next minor. */
export const Target = Schema.Union([
  Schema.Struct({ session: SessionID, subagent: absent, model: absent }),
  Schema.Struct({ subagent: Agent.ID, session: absent, model: model.pipe(optional) }),
]).annotate({ identifier: "ExperimentalAutomation.Target" })
/** @deprecated Use `Automation.Target`. Removed in the next minor. */
export type Target = typeof Target.Type

/** @deprecated Use `Automation.PromptAction`. Removed in the next minor. */
export const PromptAction = Schema.Struct({ type: Schema.tag("prompt"), prompt: Schema.String, to: Target }).annotate({
  identifier: "ExperimentalAutomation.Action.Prompt",
})
/** @deprecated Use `Automation.PromptAction`. Removed in the next minor. */
export interface PromptAction extends Schema.Schema.Type<typeof PromptAction> {}

/** @deprecated Use `Automation.CodeAction`. Removed in the next minor. */
export const CodeAction = Schema.Struct({
  type: Schema.tag("code"),
  code: Schema.String,
  args: Schema.Json.pipe(optional),
}).annotate({ identifier: "ExperimentalAutomation.Action.Code" })
/** @deprecated Use `Automation.CodeAction`. Removed in the next minor. */
export interface CodeAction extends Schema.Schema.Type<typeof CodeAction> {}

const shellFields = { type: Schema.tag("shell"), command: Schema.NonEmptyString }

/** @deprecated Use `Automation.ShellAction`. Removed in the next minor. */
export const ShellAction = Schema.Struct(shellFields).annotate({ identifier: "ExperimentalAutomation.Action.Shell" })
/** @deprecated Use `Automation.ShellAction`. Removed in the next minor. */
export interface ShellAction extends Schema.Schema.Type<typeof ShellAction> {}

/** @deprecated Use `Automation.Action`. Removed in the next minor. */
export const Action = Schema.Union([PromptAction, CodeAction, ShellAction]).pipe(
  Schema.toTaggedUnion("type"),
  Schema.annotate({ identifier: "ExperimentalAutomation.Action" }),
)
/** @deprecated Use `Automation.Action`. Removed in the next minor. */
export type Action = typeof Action.Type

/** @deprecated Use `Automation.Info`. Removed in the next minor. */
export const Info = Schema.Struct({
  id: ID,
  name: Schema.String,
  projectID: ProjectID,
  /** The Session that created it, if any. Deleting that Session does not delete the automation. */
  sessionID: SessionID.pipe(optional),
  directory: Schema.String,
  trigger: Trigger,
  tz: Schema.String,
  action: Action,
  expires: DateTimeUtcFromMillis.pipe(optional),
  status: Status,
  nextDueAt: DateTimeUtcFromMillis.pipe(optional),
  runCount: NonNegativeInt,
  lastRunAt: DateTimeUtcFromMillis.pipe(optional),
  lastOutcome: Outcome.pipe(optional),
  lastOutput: Schema.String.pipe(optional),
  /** A run that takes longer than this is stopped and recorded as failed. */
  timeout: DurationString.pipe(optional),
  /** True while a shell command or code run is in progress on the server that answered. Prompt runs only enqueue. */
  running: Schema.Boolean.pipe(optional),
  state: Schema.Json.pipe(optional),
  time: Schema.Struct({ created: DateTimeUtcFromMillis, updated: DateTimeUtcFromMillis }),
}).annotate({ identifier: "ExperimentalAutomation.Info" })
/** @deprecated Use `Automation.Info`. Removed in the next minor. */
export interface Info extends Schema.Schema.Type<typeof Info> {}

/** @deprecated Use `Automation.PromptActionInput`. Removed in the next minor. */
export const PromptActionInput = Schema.Struct({
  type: Schema.tag("prompt"),
  prompt: Schema.String.check(Schema.isMinLength(1)).annotate({
    description: "The message the target Session receives, with enough context to act on it without this conversation.",
  }),
  to: Target.annotateKey({
    description:
      'Where the prompt goes: { session: "ses_..." }, or { subagent: "<agent>", model?: "providerID/modelID" | "providerID/modelID#variant" } to start a new child of the creating Session each run (model overrides the agent\'s and creating Session\'s). Defaults to the creating Session.',
  }).pipe(optional),
}).annotate({ identifier: "ExperimentalAutomation.PromptActionInput" })
/** @deprecated Use `Automation.PromptActionInput`. Removed in the next minor. */
export interface PromptActionInput extends Schema.Schema.Type<typeof PromptActionInput> {}

/** @deprecated Use `Automation.CodeActionInput`. Removed in the next minor. */
export const CodeActionInput = Schema.Struct({
  type: Schema.tag("code"),
  code: Schema.String.check(Schema.isMinLength(1)).annotate({
    description: [
      "Code Mode JavaScript run on each trigger with no model (32 KB output cap).",
      'Call tools statically as tools.<ns>.<tool>(...) or tools["ns-name"].tool(...); each is authorized once at creation to run unattended.',
      "A shell command still running at its timeout is stopped and the call throws; it never moves to the background.",
      "Receives input = { state, now, runs, args } (also globals): state starts null, now is epoch ms, runs counts earlier runs.",
      "Event triggers also receive input.event = { id, timestamp, data }; data follows the event type's payloadSchema.",
      "Return nothing, or { state?, done?, send? }. JSON state is kept for the next run; done: true stops. lastOutput shows the delivery target and any logs.",
      'Return at most one send per run. { send: { prompt } } steers the creating session; { send: { prompt, to: { subagent, model? } } } starts a permitted child that does not report back, where model "providerID/modelID" (or "providerID/modelID#variant") picks the child\'s model. No session IDs. Omit send to stay quiet. A rejected send commits neither state nor done.',
      'Example code string: if (runs < 2) return; return { done: true, send: { prompt: "Three checks elapsed. Review the build." } }',
    ].join(" "),
  }),
  args: Schema.Json.annotate({ description: "JSON passed to every run as input.args." }).pipe(optional),
}).annotate({ identifier: "ExperimentalAutomation.CodeActionInput" })
/** @deprecated Use `Automation.CodeActionInput`. Removed in the next minor. */
export interface CodeActionInput extends Schema.Schema.Type<typeof CodeActionInput> {}

/** @deprecated Use `Automation.ShellActionInput`. Removed in the next minor. */
export const ShellActionInput = Schema.Struct({
  ...shellFields,
  command: shellFields.command.annotate({
    description: "The fixed shell command to run on each trigger without a model.",
  }),
}).annotate({ identifier: "ExperimentalAutomation.ShellActionInput" })
/** @deprecated Use `Automation.ShellActionInput`. Removed in the next minor. */
export interface ShellActionInput extends Schema.Schema.Type<typeof ShellActionInput> {}

/** @deprecated Use `Automation.ActionInput`. Removed in the next minor. */
export const ActionInput = Schema.Union([PromptActionInput, CodeActionInput, ShellActionInput]).pipe(
  Schema.toTaggedUnion("type"),
  Schema.annotate({ identifier: "ExperimentalAutomation.ActionInput" }),
)
/** @deprecated Use `Automation.ActionInput`. Removed in the next minor. */
export type ActionInput = typeof ActionInput.Type

/** @deprecated Use `Automation.CreateInput`. Removed in the next minor. */
export const Request = Schema.Struct({
  name: Schema.String.check(Schema.isMinLength(1)).annotate({ description: "A short label shown in lists." }),
  trigger: Trigger.annotate({
    description:
      'When it runs: { type: "at", at: "in 20 minutes" | "2026-10-27T09:00" }, { type: "every", every: "1 hour" } or { type: "cron", cron: "0 9 * * 1-5" }, each with an optional tz. Or { type: "event", server, event, args? } for an event from a connected MCP server.',
  }),
  action: ActionInput.annotate({
    description:
      'What it does: { type: "prompt", prompt, to? } sends a prompt; { type: "code", code, args? } runs Code Mode; { type: "shell", command } runs a fixed shell command.',
  }),
  expires: Schema.String.annotate({
    description: 'When it stops for good: an instant, a wall-clock time in tz, or "in 8 hours".',
  }).pipe(optional),
  timeout: Schema.String.annotate({
    description: 'Max run duration for code and shell only, like "10 minutes" (no limit if unset).',
  }).pipe(optional),
  state: Schema.Json.annotate({
    description: "Initial JSON state (`input.state` for code actions). Defaults to `null`.",
  }).pipe(optional),
}).annotate({ identifier: "ExperimentalAutomation.Request" })
/** @deprecated Use `Automation.CreateInput`. Removed in the next minor. */
export interface Request extends Schema.Schema.Type<typeof Request> {}

/** @deprecated Use `Automation.CreateInput`. Removed in the next minor. */
export const CreateInput = Schema.Struct({
  // A creating Session supplies the directory, default recipient, and authority for code or child actions.
  sessionID: SessionID.pipe(optional),
  directory: Schema.String.annotate({
    description: "Where it runs when there is no Session. Defaults to the server user's home folder.",
  }).pipe(optional),
  ...Request.fields,
}).annotate({ identifier: "ExperimentalAutomation.CreateInput" })
/** @deprecated Use `Automation.CreateInput`. Removed in the next minor. */
export interface CreateInput extends Schema.Schema.Type<typeof CreateInput> {}

/** @deprecated Use `Automation.Update`. Removed in the next minor. */
export const Update = Schema.Struct({
  name: Request.fields.name.pipe(optional),
  trigger: Request.fields.trigger.pipe(optional),
  action: Request.fields.action.pipe(optional),
  expires: Schema.Union([Schema.String, Schema.Literal(false)])
    .annotate({
      description: 'When it stops for good: an instant, a wall-clock time in tz, "in 8 hours", or false to remove.',
    })
    .pipe(optional),
  timeout: Schema.Union([Schema.String, Schema.Literal(false)])
    .annotate({ description: 'Max run duration for code and shell only, like "10 minutes", or false to remove.' })
    .pipe(optional),
  state: Schema.Json.pipe(optional).annotate({
    description: "Replace saved JSON state (`input.state` for code actions). Pass `null` to reset.",
  }),
}).annotate({ identifier: "ExperimentalAutomation.Update" })
/** @deprecated Use `Automation.Update`. Removed in the next minor. */
export interface Update extends Schema.Schema.Type<typeof Update> {}

/** @deprecated Use `Automation.Update`. Removed in the next minor. */
export const UpdateInput = Schema.Struct({ id: ID, ...Update.fields }).annotate({
  identifier: "ExperimentalAutomation.UpdateInput",
})
/** @deprecated Use `Automation.Update`. Removed in the next minor. */
export interface UpdateInput extends Schema.Schema.Type<typeof UpdateInput> {}
