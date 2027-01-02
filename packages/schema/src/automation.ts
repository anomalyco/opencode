export * as Automation from "./automation.js"

import { Duration, Effect, Option, Result, Schema, SchemaParser } from "effect"
import { Base64Url } from "effect/encoding"
import { Agent } from "./agent.js"
import { ascending } from "./identifier.js"
import { Model } from "./model.js"
import { ProjectID } from "./project-id.js"
import { AbsolutePath, DateTimeUtcFromMillis, NonNegativeInt, optional, PositiveInt, statics } from "./schema.js"
import { SessionID } from "./session-id.js"

export const ID = Schema.String.check(Schema.isStartingWith("aut_")).pipe(
  Schema.brand("Automation.ID"),
  Schema.annotate({ identifier: "Automation.ID" }),
  statics((schema) => ({ create: () => schema.make("aut_" + ascending()) })),
)
export type ID = typeof ID.Type

const decodeDuration = Schema.decodeUnknownOption(Schema.DurationFromString)

/** Milliseconds in a duration string, or `None` when it is not one. */
export const durationMillis = (value: string) => decodeDuration(value).pipe(Option.map(Duration.toMillis))

/** Formats positive whole milliseconds as a compact duration string accepted by `durationMillis`. */
export const formatDuration = (ms: number) => {
  if (ms % 3_600_000 === 0) return `${ms / 3_600_000} ${ms === 3_600_000 ? "hour" : "hours"}`
  if (ms % 60_000 === 0) return `${ms / 60_000} ${ms === 60_000 ? "minute" : "minutes"}`
  if (ms % 1_000 === 0) return `${ms / 1_000} ${ms === 1_000 ? "second" : "seconds"}`
  return `${ms} millis`
}

/** A duration such as "90 seconds", "5 minutes" or "2 hours". The service validates it, since clients cannot run a custom check. */
export const DurationString = Schema.String.annotate({
  identifier: "Automation.Duration",
  description: 'A duration such as "90 seconds", "5 minutes" or "2 hours".',
})
export type DurationString = typeof DurationString.Type

// Integer epoch ms on the wire: `DateTimeUtcFromMillis` alone uses `Schema.Finite` (f64), which Rust codegen rejects
// inside `optional(Schema.NullOr(...))`.
const Instant = Schema.Int.pipe(Schema.decodeTo(DateTimeUtcFromMillis))
const Millis = PositiveInt

/** Runs once at an epoch-millisecond instant. */
export const At = Schema.Struct({
  type: Schema.tag("at"),
  at: Instant.annotateKey({ description: "When to run, in Unix epoch milliseconds." }),
}).annotate({ identifier: "Automation.Trigger.At" })
export interface At extends Schema.Schema.Type<typeof At> {}

/** Runs repeatedly on a fixed millisecond interval. */
export const Every = Schema.Struct({
  type: Schema.tag("every"),
  every: Millis.annotateKey({ description: "Interval between runs, in milliseconds." }),
}).annotate({ identifier: "Automation.Trigger.Every" })
export interface Every extends Schema.Schema.Type<typeof Every> {}

/** Runs on a cron expression evaluated in an explicit IANA time zone. */
export const Cron = Schema.Struct({
  type: Schema.tag("cron"),
  cron: Schema.NonEmptyString.annotateKey({ description: 'Cron expression, such as "0 9 * * 1-5".' }),
  tz: Schema.NonEmptyString.annotateKey({ description: 'IANA time zone, such as "America/New_York" or "UTC".' }),
}).annotate({ identifier: "Automation.Trigger.Cron" })
export interface Cron extends Schema.Schema.Type<typeof Cron> {}

export const TimerTrigger = Schema.Union([At, Every, Cron]).pipe(
  Schema.toTaggedUnion("type"),
  Schema.annotate({ identifier: "Automation.TimerTrigger" }),
)
export type TimerTrigger = typeof TimerTrigger.Type

/** Runs when a connected MCP server emits a matching event. Read-only over HTTP, SDK, and plugin APIs. */
export const EventTrigger = Schema.Struct({
  type: Schema.tag("event"),
  server: Schema.NonEmptyString,
  event: Schema.NonEmptyString,
  args: Schema.Record(Schema.String, Schema.Json).pipe(optional),
}).annotate({ identifier: "Automation.Trigger.Event" })
export interface EventTrigger extends Schema.Schema.Type<typeof EventTrigger> {}

export const Trigger = Schema.Union([At, Every, Cron, EventTrigger]).pipe(
  Schema.toTaggedUnion("type"),
  Schema.annotate({ identifier: "Automation.Trigger" }),
)
export type Trigger = typeof Trigger.Type

export const Status = Schema.Literals(["active", "paused", "done"]).annotate({ identifier: "Automation.Status" })
export type Status = typeof Status.Type

export const Outcome = Schema.Literals(["fired", "late", "skipped", "disabled", "failed", "expired"]).annotate({
  identifier: "Automation.Outcome",
})
export type Outcome = typeof Outcome.Type

export const DoneReason = Schema.Literals(["finished", "expired"]).annotate({ identifier: "Automation.DoneReason" })
export type DoneReason = typeof DoneReason.Type

export const TimerActive = Schema.Struct({ type: Schema.tag("active"), nextDue: Instant }).annotate({
  identifier: "Automation.TimerState.Active",
})
export interface TimerActive extends Schema.Schema.Type<typeof TimerActive> {}

export const TimerPaused = Schema.Struct({ type: Schema.tag("paused"), nextDue: Instant }).annotate({
  identifier: "Automation.TimerState.Paused",
})
export interface TimerPaused extends Schema.Schema.Type<typeof TimerPaused> {}

export const TimerDone = Schema.Struct({ type: Schema.tag("done"), reason: DoneReason }).annotate({
  identifier: "Automation.TimerState.Done",
})
export interface TimerDone extends Schema.Schema.Type<typeof TimerDone> {}

export const TimerState = Schema.Union([TimerActive, TimerPaused, TimerDone]).pipe(
  Schema.toTaggedUnion("type"),
  Schema.annotate({ identifier: "Automation.TimerState" }),
)
export type TimerState = typeof TimerState.Type

export const WatchActive = Schema.Struct({ type: Schema.tag("active") }).annotate({
  identifier: "Automation.WatchState.Active",
})
export interface WatchActive extends Schema.Schema.Type<typeof WatchActive> {}

export const WatchPaused = Schema.Struct({ type: Schema.tag("paused") }).annotate({
  identifier: "Automation.WatchState.Paused",
})
export interface WatchPaused extends Schema.Schema.Type<typeof WatchPaused> {}

export const WatchDone = Schema.Struct({ type: Schema.tag("done"), reason: DoneReason }).annotate({
  identifier: "Automation.WatchState.Done",
})
export interface WatchDone extends Schema.Schema.Type<typeof WatchDone> {}

export const WatchState = Schema.Union([WatchActive, WatchPaused, WatchDone]).pipe(
  Schema.toTaggedUnion("type"),
  Schema.annotate({ identifier: "Automation.WatchState" }),
)
export type WatchState = typeof WatchState.Type

export const TimerSchedule = Schema.Struct({
  type: Schema.tag("timer"),
  trigger: TimerTrigger,
  state: TimerState,
}).annotate({ identifier: "Automation.Schedule.Timer" })
export interface TimerSchedule extends Schema.Schema.Type<typeof TimerSchedule> {}

export const WatchSchedule = Schema.Struct({
  type: Schema.tag("watch"),
  trigger: EventTrigger,
  state: WatchState,
}).annotate({ identifier: "Automation.Schedule.Watch" })
export interface WatchSchedule extends Schema.Schema.Type<typeof WatchSchedule> {}

export const Schedule = Schema.Union([TimerSchedule, WatchSchedule]).pipe(
  Schema.toTaggedUnion("type"),
  Schema.annotate({ identifier: "Automation.Schedule" }),
)
export type Schedule = typeof Schedule.Type

export const SessionTarget = Schema.Struct({ type: Schema.tag("session"), sessionID: SessionID }).annotate({
  identifier: "Automation.Target.Session",
})
export interface SessionTarget extends Schema.Schema.Type<typeof SessionTarget> {}

export const SubagentTarget = Schema.Struct({
  type: Schema.tag("subagent"),
  agent: Agent.ID,
  model: Model.Ref.pipe(optional),
}).annotate({ identifier: "Automation.Target.Subagent" })
export interface SubagentTarget extends Schema.Schema.Type<typeof SubagentTarget> {}

/** Where a prompt action goes: an existing Session, or a new child of the creating Session with an agent on every run. */
export const Target = Schema.Union([SessionTarget, SubagentTarget]).pipe(
  Schema.toTaggedUnion("type"),
  Schema.annotate({ identifier: "Automation.Target" }),
)
export type Target = typeof Target.Type

/** The child Session a subagent run starts, derived from the run so a retry adopts it instead of starting another. */
export const runSessionID = (id: ID, run: number) => SessionID.make(`ses_${id}_${run}`)

/** Whether a Session is a subagent run's child, which finishes without reporting to or waking its parent. */
export const isRunSession = (sessionID: SessionID) => sessionID.startsWith("ses_aut_")

const codeResultModel = Schema.String.check(Schema.isPattern(/^[^/#]+\/[^#]+(?:#[^#]+)?$/u)).annotate({
  description: 'A model written "providerID/modelID", or "providerID/modelID#variant" to include a variant.',
})

/** Code can hand off one prompt, but cannot choose a Session by id. Reject unknown keys rather than dropping a target. */
export const CodeResult = Schema.Struct({
  state: Schema.Json.pipe(optional),
  done: Schema.Boolean.pipe(optional),
  send: Schema.Struct({
    prompt: Schema.String.check(Schema.isPattern(/\S/)),
    to: Schema.Struct({
      subagent: Agent.ID.check(Schema.isPattern(/\S/)),
      model: codeResultModel.pipe(optional),
    }).pipe(optional),
  }).pipe(optional),
}).annotate({ identifier: "Automation.CodeResult" })
export interface CodeResult extends Schema.Schema.Type<typeof CodeResult> {}
// Code Mode represents a program that returns nothing as JSON null.
export const decodeCodeResult = Schema.decodeUnknownResult(Schema.NullOr(CodeResult), { onExcessProperty: "error" })

export const PromptAction = Schema.Struct({
  type: Schema.tag("prompt"),
  prompt: Schema.NonEmptyString,
  to: Target,
}).annotate({ identifier: "Automation.Action.Prompt" })
export interface PromptAction extends Schema.Schema.Type<typeof PromptAction> {}

/**
 * Runs `code` in a confined Code Mode runtime with no model call. Tools called statically as `tools.<path>(...)` are
 * extracted from the AST and authorized at creation. The program receives `input = { state, now, runs, args, event? }`
 * and returns nothing or a `CodeResult`.
 */
export const CodeAction = Schema.Struct({
  type: Schema.tag("code"),
  code: Schema.NonEmptyString,
  args: Schema.Json.pipe(optional),
  state: Schema.Json,
  timeout: Millis.pipe(optional),
}).annotate({ identifier: "Automation.Action.Code" })
export interface CodeAction extends Schema.Schema.Type<typeof CodeAction> {}

export const ShellAction = Schema.Struct({
  type: Schema.tag("shell"),
  command: Schema.NonEmptyString,
  timeout: Millis.pipe(optional),
}).annotate({ identifier: "Automation.Action.Shell" })
export interface ShellAction extends Schema.Schema.Type<typeof ShellAction> {}

export const Action = Schema.Union([PromptAction, CodeAction, ShellAction]).pipe(
  Schema.toTaggedUnion("type"),
  Schema.annotate({ identifier: "Automation.Action" }),
)
export type Action = typeof Action.Type

const timeoutInput = Millis.pipe(optional).annotateKey({
  description: "Maximum run duration in milliseconds. No limit when omitted.",
})

export const PromptActionInput = Schema.Struct({
  type: Schema.tag("prompt"),
  prompt: Schema.NonEmptyString.annotateKey({
    description: "The message the target Session receives, with enough context to act on it without this conversation.",
  }),
  to: Target.pipe(optional).annotateKey({ description: "Where the prompt goes. Defaults to the owning Session." }),
}).annotate({ identifier: "Automation.PromptActionInput" })
export interface PromptActionInput extends Schema.Schema.Type<typeof PromptActionInput> {}

export const CodeActionInput = Schema.Struct({
  type: Schema.tag("code"),
  code: Schema.NonEmptyString.annotateKey({
    description: "Code Mode JavaScript run on each trigger with no model call.",
  }),
  args: Schema.Json.pipe(optional).annotateKey({ description: "JSON passed to every run as input.args." }),
  state: Schema.Json.pipe(optional).annotateKey({ description: "Initial JSON state (input.state). Defaults to null." }),
  timeout: timeoutInput,
}).annotate({ identifier: "Automation.CodeActionInput" })
export interface CodeActionInput extends Schema.Schema.Type<typeof CodeActionInput> {}

export const ShellActionInput = Schema.Struct({
  type: Schema.tag("shell"),
  command: Schema.NonEmptyString.annotateKey({
    description: "The fixed shell command to run on each trigger without a model.",
  }),
  timeout: timeoutInput,
}).annotate({ identifier: "Automation.ShellActionInput" })
export interface ShellActionInput extends Schema.Schema.Type<typeof ShellActionInput> {}

export const ActionInput = Schema.Union([PromptActionInput, CodeActionInput, ShellActionInput]).pipe(
  Schema.toTaggedUnion("type"),
  Schema.annotate({ identifier: "Automation.ActionInput" }),
)
export type ActionInput = typeof ActionInput.Type

const resultAt = { at: Instant.pipe(optional) }
const resultOutput = { ...resultAt, output: Schema.String.pipe(optional) }
const resultDelivered = { ...resultOutput, sessionID: SessionID.pipe(optional) }

export const FiredResult = Schema.Struct({ type: Schema.tag("fired"), ...resultDelivered }).annotate({
  identifier: "Automation.LastResult.Fired",
})
export interface FiredResult extends Schema.Schema.Type<typeof FiredResult> {}

export const LateResult = Schema.Struct({ type: Schema.tag("late"), ...resultDelivered }).annotate({
  identifier: "Automation.LastResult.Late",
})
export interface LateResult extends Schema.Schema.Type<typeof LateResult> {}

export const SkippedResult = Schema.Struct({ type: Schema.tag("skipped"), ...resultOutput }).annotate({
  identifier: "Automation.LastResult.Skipped",
})
export interface SkippedResult extends Schema.Schema.Type<typeof SkippedResult> {}

export const FailedResult = Schema.Struct({ type: Schema.tag("failed"), ...resultOutput }).annotate({
  identifier: "Automation.LastResult.Failed",
})
export interface FailedResult extends Schema.Schema.Type<typeof FailedResult> {}

export const DisabledResult = Schema.Struct({ type: Schema.tag("disabled"), ...resultAt }).annotate({
  identifier: "Automation.LastResult.Disabled",
})
export interface DisabledResult extends Schema.Schema.Type<typeof DisabledResult> {}

export const ExpiredResult = Schema.Struct({ type: Schema.tag("expired"), ...resultAt }).annotate({
  identifier: "Automation.LastResult.Expired",
})
export interface ExpiredResult extends Schema.Schema.Type<typeof ExpiredResult> {}

export const LastResult = Schema.Union([
  FiredResult,
  LateResult,
  SkippedResult,
  FailedResult,
  DisabledResult,
  ExpiredResult,
]).pipe(Schema.toTaggedUnion("type"), Schema.annotate({ identifier: "Automation.LastResult" }))
export type LastResult = typeof LastResult.Type

export const Time = Schema.Struct({
  created: Instant,
  updated: Instant,
  expires: Instant.pipe(optional),
  lastRun: Instant.pipe(optional),
}).annotate({ identifier: "Automation.Time" })
export interface Time extends Schema.Schema.Type<typeof Time> {}

export const Info = Schema.Struct({
  id: ID,
  name: Schema.String,
  projectID: ProjectID,
  /** The Session that created it, if any. Optional only for older sessionless rows. */
  sessionID: SessionID.pipe(optional),
  directory: AbsolutePath,
  schedule: Schedule,
  action: Action,
  /** True while a shell command or code run is in progress on the server that answered. Prompt runs only enqueue. */
  running: Schema.Boolean,
  runCount: NonNegativeInt,
  last: LastResult.pipe(optional),
  time: Time,
}).annotate({ identifier: "Automation.Info" })
export interface Info extends Schema.Schema.Type<typeof Info> {}

export const CreateInput = Schema.Struct({
  sessionID: SessionID.annotateKey({
    description: "The owning Session. Supplies the directory, default prompt recipient, and authorization scope.",
  }),
  name: Schema.NonEmptyString.annotateKey({ description: "A short label shown in lists." }),
  trigger: TimerTrigger.annotateKey({ description: "When the automation runs." }),
  action: ActionInput.annotateKey({ description: "What the automation does on each run." }),
  expires: Instant.pipe(optional).annotateKey({
    description: "When the automation stops for good, in Unix epoch milliseconds.",
  }),
}).annotate({ identifier: "Automation.CreateInput" })
export interface CreateInput extends Schema.Schema.Type<typeof CreateInput> {}

export const PromptActionUpdate = Schema.Struct({
  type: Schema.tag("prompt"),
  prompt: Schema.NonEmptyString.pipe(optional),
  to: Target.pipe(optional),
}).annotate({ identifier: "Automation.ActionUpdate.Prompt" })
export interface PromptActionUpdate extends Schema.Schema.Type<typeof PromptActionUpdate> {}

export const CodeActionUpdate = Schema.Struct({
  type: Schema.tag("code"),
  code: Schema.NonEmptyString.pipe(optional),
  args: optional(Schema.NullOr(Schema.Json)),
  timeout: optional(Schema.NullOr(Millis)),
  // `NullOr` keeps explicit `null` distinct from omitted in generated Rust (`Option<Option<Value>>`).
  state: optional(Schema.NullOr(Schema.Json)),
}).annotate({ identifier: "Automation.ActionUpdate.Code" })
export interface CodeActionUpdate extends Schema.Schema.Type<typeof CodeActionUpdate> {}

export const ShellActionUpdate = Schema.Struct({
  type: Schema.tag("shell"),
  command: Schema.NonEmptyString.pipe(optional),
  timeout: optional(Schema.NullOr(Millis)),
}).annotate({ identifier: "Automation.ActionUpdate.Shell" })
export interface ShellActionUpdate extends Schema.Schema.Type<typeof ShellActionUpdate> {}

export const ActionUpdate = Schema.Union([PromptActionUpdate, CodeActionUpdate, ShellActionUpdate]).pipe(
  Schema.toTaggedUnion("type"),
  Schema.annotate({ identifier: "Automation.ActionUpdate" }),
)
export type ActionUpdate = typeof ActionUpdate.Type

/** Changes to an automation. Omitted fields stay as they are; `null` clears nullable fields. */
export const Update = Schema.Struct({
  name: Schema.NonEmptyString.pipe(optional),
  trigger: TimerTrigger.pipe(optional),
  expires: optional(Schema.NullOr(Instant)),
  action: ActionUpdate.pipe(optional),
}).annotate({ identifier: "Automation.Update" })
export interface Update extends Schema.Schema.Type<typeof Update> {}

const ListCursorInput = Schema.Struct({
  projectID: ProjectID.pipe(optional),
  sessionID: SessionID.pipe(optional),
  status: Status.pipe(optional),
  created: Schema.Int,
  id: ID,
})
const ListCursorJson = Schema.fromJsonString(ListCursorInput)
const encodeListCursor = Schema.encodeSync(ListCursorJson)
const decodeListCursor = Schema.decodeUnknownEffect(ListCursorJson)

/** Opaque pagination cursor carrying the filters and `(created, id)` anchor of the previous page. */
export const ListCursor = Schema.String.pipe(
  Schema.brand("Automation.ListCursor"),
  Schema.annotate({
    identifier: "Automation.ListCursor",
    description: "Opaque pagination cursor returned as cursor.next in the previous response.",
  }),
  statics((schema) => {
    const make = SchemaParser.make(schema)
    return {
      make: (input: typeof ListCursorInput.Type) => make(Base64Url.encode(encodeListCursor(input))),
      parse: (input: string) =>
        Effect.suspend(() => {
          const result = Base64Url.decodeString(input)
          return Result.isFailure(result)
            ? Effect.fail("Invalid cursor" as const)
            : decodeListCursor(result.success).pipe(Effect.mapError(() => "Invalid cursor" as const))
        }),
    }
  }),
)
export type ListCursor = typeof ListCursor.Type
