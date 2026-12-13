export * as Automation from "./automation.js"

import { Duration, Option, Schema } from "effect"
import { Agent } from "./agent.js"
import { ascending } from "./identifier.js"
import { ProjectID } from "./project-id.js"
import { DateTimeUtcFromMillis, NonNegativeInt, optional, statics } from "./schema.js"
import { SessionID } from "./session-id.js"
import { SessionInbox } from "./session-inbox.js"

export const ID = Schema.String.check(Schema.isStartingWith("aut_")).pipe(
  Schema.brand("Automation.ID"),
  Schema.annotate({ identifier: "Automation.ID" }),
  statics((schema) => ({
    create: () => schema.make("aut_" + ascending()),
  })),
)
export type ID = typeof ID.Type

const decodeDuration = Schema.decodeUnknownOption(Schema.DurationFromString)

/** Milliseconds in a duration string, or `None` when it is not one. */
export const durationMillis = (value: string) => decodeDuration(value).pipe(Option.map(Duration.toMillis))

/** A duration such as "90 seconds", "5 minutes" or "2 hours". The service validates it, since clients cannot run a custom check. */
export const DurationString = Schema.String.annotate({
  identifier: "Automation.Duration",
  description: 'A duration such as "90 seconds", "5 minutes" or "2 hours".',
})
export type DurationString = typeof DurationString.Type

const zone = {
  tz: Schema.String.annotate({
    description: "IANA time zone. Defaults to the configured timezone, then the server's local zone.",
  }).pipe(optional),
}

/** Runs once: at an instant with an offset, a wall-clock time in `tz` such as "2026-10-27T09:00", or "in 10 minutes". */
export const At = Schema.Struct({
  type: Schema.tag("at"),
  at: Schema.String.annotate({
    description: 'An instant with an offset, a wall-clock time in tz such as "2026-10-27T09:00", or "in 10 minutes".',
  }),
  ...zone,
}).annotate({ identifier: "Automation.Trigger.At" })
export interface At extends Schema.Schema.Type<typeof At> {}
export const Every = Schema.Struct({ type: Schema.tag("every"), every: DurationString, ...zone }).annotate({
  identifier: "Automation.Trigger.Every",
})
export interface Every extends Schema.Schema.Type<typeof Every> {}
export const Cron = Schema.Struct({ type: Schema.tag("cron"), cron: Schema.String, ...zone }).annotate({
  identifier: "Automation.Trigger.Cron",
})
export interface Cron extends Schema.Schema.Type<typeof Cron> {}

export const Event = Schema.Struct({
  type: Schema.tag("event"),
  server: Schema.NonEmptyString,
  event: Schema.NonEmptyString,
  args: Schema.Record(Schema.String, Schema.Json).pipe(optional),
}).annotate({ identifier: "Automation.Trigger.Event" })
export interface Event extends Schema.Schema.Type<typeof Event> {}

export const Trigger = Schema.Union([At, Every, Cron, Event]).pipe(
  Schema.toTaggedUnion("type"),
  Schema.annotate({ identifier: "Automation.Trigger" }),
)
export type Trigger = typeof Trigger.Type

/** Declares a variant field absent, so `{ session, subagent }` fails instead of silently dropping one. */
const absent = Schema.optionalKey(Schema.Never)

/** A model written "providerID/modelID", or "providerID/modelID#variant" to include a variant. */
const model = Schema.String.check(Schema.isPattern(/^[^/#]+\/[^#]+(?:#[^#]+)?$/u)).annotate({
  description: 'A model written "providerID/modelID", or "providerID/modelID#variant" to include a variant.',
})

/** Where a prompt action goes: an existing Session, or a new child of the creating Session with an agent on every run. */
export const Target = Schema.Union([
  Schema.Struct({ session: SessionID, subagent: absent, model: absent }),
  Schema.Struct({ subagent: Agent.ID, session: absent, model: model.pipe(optional) }),
]).annotate({ identifier: "Automation.Target" })
export type Target = typeof Target.Type

/** The child Session a `{ subagent }` run starts, derived from the run so a retry adopts it instead of starting another. */
export const runSessionID = (id: ID, run: number) => SessionID.make(`ses_${id}_${run}`)

/** Whether a Session is a `{ subagent }` run's child, which finishes without reporting to or waking its parent. */
export const isRunSession = (sessionID: SessionID) => sessionID.startsWith("ses_aut_")

export const PromptAction = Schema.Struct({
  type: Schema.tag("prompt"),
  prompt: Schema.String,
  to: Target,
  delivery: SessionInbox.Delivery.pipe(optional),
}).annotate({
  identifier: "Automation.Action.Prompt",
})
export interface PromptAction extends Schema.Schema.Type<typeof PromptAction> {}

/** Code can hand off one prompt, but cannot choose a Session by id. Reject unknown keys rather than dropping a target. */
export const CodeResult = Schema.Struct({
  state: Schema.Json.pipe(optional),
  done: Schema.Boolean.pipe(optional),
  send: Schema.Struct({
    prompt: Schema.String.check(Schema.isPattern(/\S/)),
    to: Schema.Struct({ subagent: Agent.ID.check(Schema.isPattern(/\S/)), model: model.pipe(optional) }).pipe(optional),
    delivery: SessionInbox.Delivery.pipe(optional),
  }).pipe(optional),
}).annotate({ identifier: "Automation.CodeResult" })
export interface CodeResult extends Schema.Schema.Type<typeof CodeResult> {}
// Code Mode represents a program that returns nothing as JSON null.
export const decodeCodeResult = Schema.decodeUnknownResult(Schema.NullOr(CodeResult), { onExcessProperty: "error" })

/**
 * Runs `code` in a confined Code Mode runtime with no model call and no `fetch`. Tools called statically as
 * `tools.<path>(...)` are extracted from the AST and authorized at creation. The program receives
 * `input = { state, now, runs, args, event? }` and returns nothing or a `CodeResult`.
 */
export const CodeAction = Schema.Struct({
  type: Schema.tag("code"),
  code: Schema.String,
  args: Schema.Json.pipe(optional),
}).annotate({ identifier: "Automation.Action.Code" })
export interface CodeAction extends Schema.Schema.Type<typeof CodeAction> {}

const shellFields = { type: Schema.tag("shell"), command: Schema.NonEmptyString }

export const ShellAction = Schema.Struct(shellFields).annotate({ identifier: "Automation.Action.Shell" })
export interface ShellAction extends Schema.Schema.Type<typeof ShellAction> {}

export const Action = Schema.Union([PromptAction, CodeAction, ShellAction]).pipe(
  Schema.toTaggedUnion("type"),
  Schema.annotate({ identifier: "Automation.Action" }),
)
export type Action = typeof Action.Type

export const Status = Schema.Literals(["active", "paused", "done"]).annotate({ identifier: "Automation.Status" })
export type Status = typeof Status.Type

export const Outcome = Schema.Literals(["fired", "late", "skipped", "disabled", "failed", "expired"]).annotate({
  identifier: "Automation.Outcome",
})
export type Outcome = typeof Outcome.Type

export const OnExpire = Schema.Literals(["silent", "notify"]).annotate({
  identifier: "Automation.OnExpire",
  description:
    'What happens when expires stops the automation: "silent" (default) ends quietly, "notify" wakes the owning or target session with a summary.',
})
export type OnExpire = typeof OnExpire.Type

export const MaxFailures = Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 100 })).annotate({
  identifier: "Automation.MaxFailures",
  description:
    "Pause the automation and notify the owning or target session after this many consecutive failed runs (1-100).",
})
export type MaxFailures = typeof MaxFailures.Type

export const RunRecord = Schema.Struct({
  at: DateTimeUtcFromMillis,
  outcome: Outcome,
  durationMs: NonNegativeInt,
  output: Schema.String.pipe(optional),
}).annotate({ identifier: "Automation.RunRecord" })
export interface RunRecord extends Schema.Schema.Type<typeof RunRecord> {}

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
  onExpire: OnExpire.pipe(optional),
  maxFailures: MaxFailures.pipe(optional),
  status: Status,
  nextDueAt: DateTimeUtcFromMillis.pipe(optional),
  runCount: NonNegativeInt,
  lastRunAt: DateTimeUtcFromMillis.pipe(optional),
  lastOutcome: Outcome.pipe(optional),
  lastOutput: Schema.String.pipe(optional),
  /** Up to the last 20 recorded runs, oldest first. */
  recentRuns: Schema.Array(RunRecord).pipe(optional),
  /** A run that takes longer than this is stopped and recorded as failed. */
  timeout: DurationString.pipe(optional),
  /** True while a shell command or code run is in progress on the server that answered. Prompt runs only enqueue. */
  running: Schema.Boolean.pipe(optional),
  state: Schema.Json.pipe(optional),
  time: Schema.Struct({ created: DateTimeUtcFromMillis, updated: DateTimeUtcFromMillis }),
}).annotate({ identifier: "Automation.Info" })
export interface Info extends Schema.Schema.Type<typeof Info> {}

export const PromptActionInput = Schema.Struct({
  type: Schema.tag("prompt"),
  prompt: Schema.String.check(Schema.isMinLength(1)).annotate({
    description: "The message the target Session receives, with enough context to act on it without this conversation.",
  }),
  to: Target.annotateKey({
    description:
      'Where the prompt goes: { session: "ses_..." }, or { subagent: "<agent>", model?: "providerID/modelID" | "providerID/modelID#variant" } to start a new child of the creating Session each run (model overrides the agent\'s and creating Session\'s). Defaults to the creating Session.',
  }).pipe(optional),
  delivery: SessionInbox.Delivery.pipe(optional),
}).annotate({ identifier: "Automation.PromptActionInput" })
export interface PromptActionInput extends Schema.Schema.Type<typeof PromptActionInput> {}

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
      'Return at most one send per run. { send: { prompt, delivery? } } wakes the creating session (delivery defaults to "steer"; use "queue" to wait until the session is idle); { send: { prompt, to: { subagent, model? }, delivery? } } starts a permitted child that does not report back, where model "providerID/modelID" (or "providerID/modelID#variant") picks the child\'s model. No session IDs. Omit send to stay quiet. A rejected send commits neither state nor done. fetch("opencode:///api/session/...") and fetch("opencode:///api/experimental/automation/...") support read-only GET/HEAD requests in-process.',
      'Example code string: if (runs < 2) return; return { done: true, send: { prompt: "Three checks elapsed. Review the build." } }',
    ].join(" "),
  }),
  args: Schema.Json.annotate({ description: "JSON passed to every run as input.args." }).pipe(optional),
}).annotate({ identifier: "Automation.CodeActionInput" })
export interface CodeActionInput extends Schema.Schema.Type<typeof CodeActionInput> {}

export const ShellActionInput = Schema.Struct({
  ...shellFields,
  command: shellFields.command.annotate({
    description: "The fixed shell command to run on each trigger without a model.",
  }),
}).annotate({ identifier: "Automation.ShellActionInput" })
export interface ShellActionInput extends Schema.Schema.Type<typeof ShellActionInput> {}

export const ActionInput = Schema.Union([PromptActionInput, CodeActionInput, ShellActionInput]).pipe(
  Schema.toTaggedUnion("type"),
  Schema.annotate({ identifier: "Automation.ActionInput" }),
)
export type ActionInput = typeof ActionInput.Type

/** An automation as callers describe it: a name, when it runs, what it does, and when it stops. */
export const Request = Schema.Struct({
  name: Schema.String.check(Schema.isMinLength(1)).annotate({ description: "A short label shown in lists." }),
  trigger: Trigger.annotate({
    description:
      'When it runs: { type: "at", at: "in 20 minutes" | "2026-10-27T09:00" }, { type: "every", every: "1 hour" } or { type: "cron", cron: "0 9 * * 1-5" }, each with an optional tz. Or { type: "event", server, event, args? } for a connected MCP server advertising push delivery.',
  }),
  action: ActionInput.annotate({
    description:
      'What it does: { type: "prompt", prompt, to? } sends a prompt; { type: "code", code, args? } runs Code Mode; { type: "shell", command } runs a fixed shell command.',
  }),
  expires: Schema.String.annotate({
    description: 'When it stops for good: an instant, a wall-clock time in tz, or "in 8 hours".',
  }).pipe(optional),
  onExpire: OnExpire.pipe(optional),
  maxFailures: MaxFailures.pipe(optional),
  timeout: Schema.String.annotate({
    description: 'Max run duration for code and shell only, like "10 minutes" (no limit if unset).',
  }).pipe(optional),
  state: Schema.Json.annotate({
    description: "Initial JSON state (`input.state` for code actions). Defaults to `null`.",
  }).pipe(optional),
}).annotate({ identifier: "Automation.Request" })
export interface Request extends Schema.Schema.Type<typeof Request> {}

export const CreateInput = Schema.Struct({
  // A creating Session supplies the directory, default recipient, and authority for code or child actions.
  sessionID: SessionID.pipe(optional),
  directory: Schema.String.annotate({
    description: "Where it runs when there is no Session. Defaults to the server user's home folder.",
  }).pipe(optional),
  ...Request.fields,
}).annotate({ identifier: "Automation.CreateInput" })
export interface CreateInput extends Schema.Schema.Type<typeof CreateInput> {}

/** Changes to an automation. Fields left out stay as they are. */
export const Update = Schema.Struct({
  name: Request.fields.name.pipe(optional),
  trigger: Request.fields.trigger.pipe(optional),
  action: Request.fields.action.pipe(optional),
  expires: Schema.Union([Schema.String, Schema.Literal(false)])
    .annotate({
      description: 'When it stops for good: an instant, a wall-clock time in tz, "in 8 hours", or false to remove.',
    })
    .pipe(optional),
  onExpire: OnExpire.pipe(optional),
  maxFailures: Schema.Union([MaxFailures, Schema.Literal(false)])
    .annotate({
      description: "Pause and notify after this many consecutive failed runs (1-100), or false to remove.",
    })
    .pipe(optional),
  timeout: Schema.Union([Schema.String, Schema.Literal(false)])
    .annotate({ description: 'Max run duration for code and shell only, like "10 minutes", or false to remove.' })
    .pipe(optional),
  state: Schema.Json.pipe(optional).annotate({
    description: "Replace saved JSON state (`input.state` for code actions). Pass `null` to reset.",
  }),
}).annotate({ identifier: "Automation.Update" })
export interface Update extends Schema.Schema.Type<typeof Update> {}

export const UpdateInput = Schema.Struct({ id: ID, ...Update.fields }).annotate({
  identifier: "Automation.UpdateInput",
})
export interface UpdateInput extends Schema.Schema.Type<typeof UpdateInput> {}
