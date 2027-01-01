export * as AutomationLifecycle from "./lifecycle.js"

import { isDeepStrictEqual } from "node:util"
import { Cron, Option, Result, Schema } from "effect"
import { Agent } from "@opencode/schema/agent"
import { Automation } from "@opencode/schema/automation"
import type { ProjectID } from "@opencode/schema/project-id"
import type { SessionMessage } from "../session/message.js"
import type { SessionSchema } from "../session/schema.js"
import type { AutomationTable } from "./sql.js"

type Row = typeof AutomationTable.$inferSelect

const MINUTE = 60_000
const HOUR = 60 * MINUTE
/** A run this far past its due time is marked late. A slot this late after its automation expired never runs. */
export const LATE_AFTER = MINUTE

/** A watch's resume point. Null means from now, with no replay. */
const Cursor = Schema.NullOr(Schema.String)

export const TimerTrigger = Schema.Union([Automation.At, Automation.Every, Automation.Cron])
export type TimerTrigger = typeof TimerTrigger.Type

/** Running is not a lifecycle state: a run can still be in flight after its automation is paused. */
const TimerActive = Schema.TaggedStruct("Active", {
  nextDue: Schema.Number,
  /** The loop leaves the due slot alone until then, e.g. while its location has automations turned off. */
  retryAt: Schema.optionalKey(Schema.Number),
})
const TimerPaused = Schema.TaggedStruct("Paused", { nextDue: Schema.Number })
const TimerDone = Schema.TaggedStruct("Done", {})
const TimerLifecycle = Schema.Union([TimerActive, TimerPaused, TimerDone])

const WatchActive = Schema.TaggedStruct("Active", {
  cursor: Cursor,
  retryAt: Schema.optionalKey(Schema.Number),
})
const WatchPaused = Schema.TaggedStruct("Paused", { cursor: Cursor })
/** The last position it committed. Not a resume point: a watch that starts again starts from now. */
const WatchDone = Schema.TaggedStruct("Done", { cursor: Cursor })
const WatchLifecycle = Schema.Union([WatchActive, WatchPaused, WatchDone])

const Timer = Schema.TaggedStruct("Timer", {
  trigger: TimerTrigger,
  lifecycle: TimerLifecycle,
  codeStartedFor: Schema.optionalKey(Schema.Number),
})
const Watch = Schema.TaggedStruct("Watch", {
  trigger: Automation.Event,
  /** The agent that authorized the watch, checked again before each stream and event. */
  agent: Agent.ID,
  lifecycle: WatchLifecycle,
})
const Schedule = Schema.Union([Timer, Watch])
export type Schedule = typeof Schedule.Type

export type History = {
  /** Runs recorded. Also each run's identity: `msg_<id>_<n>`, `ses_<id>_<n>`. */
  readonly runCount: number
  /** Consecutive failed code runs. */
  readonly failures: number
  readonly lastRunAt?: number
  readonly lastOutcome?: Automation.Outcome
  readonly lastOutcomeAt?: number
  readonly lastOutput?: string
  readonly lastDeliverySessionID?: SessionSchema.ID
  readonly lastMessageID?: SessionMessage.ID
}

/**
 * What a run writes to `History`. Recording `lastOutcome` stamps `lastOutcomeAt` and replaces `lastOutput` and
 * `lastDeliverySessionID`; `lastMessageID` stays independent unless given (undefined clears it).
 */
export type Note = {
  readonly [K in "lastOutcome" | "lastOutput" | "lastDeliverySessionID" | "lastMessageID"]?: History[K] | undefined
}

/** An automation as stored, decoded once when read. */
export type Record = {
  readonly id: Automation.ID
  readonly projectID: ProjectID
  readonly sessionID?: SessionSchema.ID
  readonly directory: string
  readonly name: string
  readonly tz: string
  readonly action: Automation.Action
  readonly timeout?: string
  readonly expiresAt?: number
  readonly state: Schema.Json | null
  readonly history: History
  readonly created: number
  readonly updated: number
  readonly schedule: Schedule
}

export const ScheduledRun = Schema.TaggedStruct("Scheduled", {
  /** When the tick that found the slot due started. */
  now: Schema.Number,
})
/** Run now: it consumes no slot. */
export const ManualRun = Schema.TaggedStruct("Manual", {})
/** An event, or a position the stream moved to without one. */
export const EventRun = Schema.TaggedStruct("Event", { cursor: Cursor })
/** How a run was started. */
const Claim = Schema.Union([ScheduledRun, ManualRun, EventRun])
export type Claim = typeof Claim.Type

/** What a run read when it started. Everything it writes later is checked against the automation as it is then. */
export type Run = {
  readonly claim: Claim
  /** Runs recorded when it started: if another process recorded one since, this run's result is dropped. */
  readonly runCount: number
  /**
   * The trigger it started under. If an edit replaced it since, the run is still recorded but leaves the new schedule
   * alone. Compared by value rather than a stored counter, so an older build sharing the database edits it safely.
   */
  readonly trigger: Automation.Trigger
  /** If an edit set new state since, the run's state is dropped. */
  readonly state: Schema.Json | null
  /** The slot a scheduled run consumes. */
  readonly due?: number
}

/** What create and edit schedule. `firstDue` is the new trigger's first slot: undefined when an edit keeps an `at`. */
export const TimerPlan = Schema.TaggedStruct("Timer", {
  trigger: TimerTrigger,
  firstDue: Schema.optionalKey(Schema.Number),
})
export const WatchPlan = Schema.TaggedStruct("Watch", { trigger: Automation.Event, agent: Agent.ID })
export const Plan = Schema.Union([TimerPlan, WatchPlan])
export type Plan = typeof Plan.Type

export type Definition = {
  /** The Session that authorized it, if it still exists. */
  readonly sessionID?: SessionSchema.ID
  readonly name: string
  readonly tz: string
  readonly action: Automation.Action
  readonly timeout?: string
  readonly expiresAt?: number
  readonly plan: Plan
}

type Change = Definition & {
  /** The expiry as given: false removes it, undefined keeps it. A new or removed expiry restarts a finished timer. */
  readonly expires?: string | false
  /** New code state, or undefined to keep it. */
  readonly state?: Schema.Json
}

/** Stored durations were validated on create. */
export const millis = (value: string) =>
  Option.getOrThrowWith(Automation.durationMillis(value), () => new Error(`Invalid duration: ${value}`))

const cronNext = Option.liftThrowable(Cron.next)

/**
 * The first slot strictly after `now`, or undefined if the expression never matches a date. When clocks fall back,
 * Cron.next maps a repeated wall-clock time to its first occurrence, which is already past during the repeated hour,
 * so no slot runs twice: step past each such slot until one lands after `now`.
 */
export const nextCron = (cron: Cron.Cron, now: number, from = now): number | undefined => {
  const next = cronNext(cron, new Date(from))
  if (Option.isNone(next)) return undefined
  const at = next.value.getTime()
  return at > now ? at : nextCron(cron, now, at + HOUR)
}

/**
 * The first slot strictly after `now`, or undefined for `at`. Missed slots are skipped, so downtime runs once. An
 * `every` keeps the phase of `phase`, the slot it last had.
 */
const following = (trigger: TimerTrigger, tz: string, phase: number, now: number) => {
  switch (trigger.type) {
    case "at":
      return undefined
    case "every": {
      // Skip every missed slot rather than running them in a burst.
      const every = millis(trigger.every)
      return phase + (Math.floor((now - phase) / every) + 1) * every
    }
    case "cron":
      return nextCron(Cron.parseUnsafe(trigger.cron, tz), now)
  }
}

const finished = (expiresAt: number | undefined, next: number | undefined) =>
  next === undefined || (expiresAt !== undefined && next > expiresAt)

const pastExpiry = (expiresAt: number | undefined, now: number) => expiresAt !== undefined && now > expiresAt

// The JSON columns are only typed by Drizzle, so they are checked here.
const decodeColumns = Schema.decodeUnknownResult(
  Schema.Struct({
    trigger: Automation.Trigger,
    action: Automation.Action,
    state: Schema.NullOr(Schema.Json),
    event_position: Schema.NullOr(Schema.Struct({ agent: Agent.ID, cursor: Schema.optionalKey(Cursor) })),
    status: Automation.Status,
    last_outcome: Schema.NullOr(Automation.Outcome),
  }),
)

/** Decodes a row, failing with the reason when it holds something the model can't represent. */
export const decode = (row: Row): Result.Result<Record, string> => {
  const columns = decodeColumns(row)
  if (Result.isFailure(columns)) return Result.fail(columns.failure.message)
  const schedule = decodeSchedule(row, columns.success.trigger, columns.success.event_position)
  if (typeof schedule === "string") return Result.fail(schedule)
  return Result.succeed({
    id: row.id,
    projectID: row.project_id,
    ...(row.session_id !== null && { sessionID: row.session_id }),
    directory: row.directory,
    name: row.name,
    tz: row.tz,
    action: columns.success.action,
    ...(row.timeout !== null && { timeout: row.timeout }),
    ...(row.expires_at !== null && { expiresAt: row.expires_at }),
    state: columns.success.state,
    history: {
      runCount: row.run_count,
      failures: row.failures,
      ...(row.last_run_at !== null && { lastRunAt: row.last_run_at }),
      ...(columns.success.last_outcome !== null && { lastOutcome: columns.success.last_outcome }),
      ...(row.last_outcome_at !== null && { lastOutcomeAt: row.last_outcome_at }),
      ...(row.last_output !== null && { lastOutput: row.last_output }),
      ...(row.last_delivery_session_id !== null && { lastDeliverySessionID: row.last_delivery_session_id }),
      ...(row.last_message_id !== null && { lastMessageID: row.last_message_id }),
    },
    created: row.time_created,
    updated: row.time_updated,
    schedule,
  })
}

const decodeSchedule = (
  row: Row,
  trigger: Automation.Trigger,
  position: { readonly agent: Agent.ID; readonly cursor?: string | null } | null,
): Schedule | string => {
  const retry = row.retry_at === null ? {} : { retryAt: row.retry_at }
  if (trigger.type === "event") {
    if (!position) return "An event watch has no authorizing agent"
    const cursor = position.cursor ?? null
    const lifecycle =
      row.status === "active"
        ? WatchActive.make({ cursor, ...retry })
        : row.status === "paused"
          ? WatchPaused.make({ cursor })
          : WatchDone.make({ cursor })
    return Watch.make({ trigger, agent: position.agent, lifecycle })
  }
  if (row.status === "done") return Timer.make({ trigger, lifecycle: TimerDone.make({}) })
  if (row.next_due_at === null) return `A timer that is ${row.status} has no due time`
  const nextDue = row.next_due_at
  return Timer.make({
    trigger,
    ...(row.code_started_for === nextDue && { codeStartedFor: nextDue }),
    lifecycle: row.status === "active" ? TimerActive.make({ nextDue, ...retry }) : TimerPaused.make({ nextDue }),
  })
}

/** The row's columns for a record. Only this writes the lifecycle columns, so they always match the schedule. */
export const encode = (record: Record) => {
  const schedule = record.schedule
  const due = nextDue(schedule)
  return {
    id: record.id,
    project_id: record.projectID,
    session_id: record.sessionID ?? null,
    directory: record.directory,
    name: record.name,
    trigger: schedule.trigger,
    tz: record.tz,
    action: record.action,
    status: status(schedule),
    next_due_at: due ?? null,
    code_started_for: schedule._tag === "Timer" && due !== undefined && schedule.codeStartedFor === due ? due : null,
    retry_at: schedule.lifecycle._tag === "Active" ? (schedule.lifecycle.retryAt ?? null) : null,
    event_position: schedule._tag === "Watch" ? { agent: schedule.agent, cursor: schedule.lifecycle.cursor } : null,
    expires_at: record.expiresAt ?? null,
    timeout: record.timeout ?? null,
    state: record.state,
    run_count: record.history.runCount,
    failures: record.history.failures,
    last_run_at: record.history.lastRunAt ?? null,
    last_outcome: record.history.lastOutcome ?? null,
    last_outcome_at: record.history.lastOutcomeAt ?? null,
    last_output: record.history.lastOutput ?? null,
    last_delivery_session_id: record.history.lastDeliverySessionID ?? null,
    last_message_id: record.history.lastMessageID ?? null,
    time_created: record.created,
    time_updated: record.updated,
  } satisfies typeof AutomationTable.$inferInsert
}

export const status = (schedule: Schedule): Automation.Status =>
  schedule.lifecycle._tag === "Active" ? "active" : schedule.lifecycle._tag === "Paused" ? "paused" : "done"

/** A timer's pending slot. Undefined for a watch or a finished timer. */
export const nextDue = (schedule: Schedule) =>
  schedule._tag === "Timer" && schedule.lifecycle._tag !== "Done" ? schedule.lifecycle.nextDue : undefined

/** A new automation: a timer due at its first slot, or a watch from now. */
export const create = (
  input: Definition & {
    readonly id: Automation.ID
    readonly projectID: ProjectID
    readonly directory: string
    readonly state: Schema.Json | null
  },
  now: number,
): Record => ({
  id: input.id,
  projectID: input.projectID,
  directory: input.directory,
  ...definition(input),
  state: input.state,
  history: { runCount: 0, failures: 0 },
  created: now,
  updated: now,
  schedule: started(input.plan),
})

const definition = (input: Definition) => ({
  ...(input.sessionID !== undefined && { sessionID: input.sessionID }),
  name: input.name,
  tz: input.tz,
  action: input.action,
  ...(input.timeout !== undefined && { timeout: input.timeout }),
  ...(input.expiresAt !== undefined && { expiresAt: input.expiresAt }),
})

const started = (plan: Plan): Schedule =>
  plan._tag === "Watch"
    ? Watch.make({ trigger: plan.trigger, agent: plan.agent, lifecycle: WatchActive.make({ cursor: null }) })
    : Timer.make({
        trigger: plan.trigger,
        lifecycle: plan.firstDue === undefined ? TimerDone.make({}) : TimerActive.make({ nextDue: plan.firstDue }),
      })

/** The run `record` starts, or undefined when it can't: it isn't active, or the slot isn't due yet. */
export const claim = (record: Record, claim: Claim): Run | undefined => {
  const schedule = record.schedule
  const run = { claim, runCount: record.history.runCount, trigger: schedule.trigger, state: record.state }
  if (schedule._tag === "Watch") return schedule.lifecycle._tag === "Active" && claim._tag === "Event" ? run : undefined
  const lifecycle = schedule.lifecycle
  if (lifecycle._tag !== "Active") return undefined
  switch (claim._tag) {
    case "Scheduled":
      if (lifecycle.nextDue > claim.now || (lifecycle.retryAt ?? claim.now) > claim.now) return undefined
      return { ...run, due: lifecycle.nextDue }
    case "Manual":
      return run
    case "Event":
      return undefined
  }
}

/** Persist the slot before code can make a tool call. A paused or replaced slot cannot start. */
export const startCode = (current: Record, run: Run): Record | undefined => {
  const schedule = current.schedule
  if (
    schedule._tag !== "Timer" ||
    schedule.lifecycle._tag !== "Active" ||
    schedule.lifecycle.nextDue !== run.due ||
    schedule.codeStartedFor === run.due ||
    current.history.runCount !== run.runCount ||
    !isDeepStrictEqual(schedule.trigger, run.trigger)
  )
    return undefined
  return { ...current, schedule: Timer.make({ ...schedule, codeStartedFor: run.due }) }
}

/** What came of a run. */
export type Outcome = {
  /** When it ended: a timer's next slot is the first after it. */
  readonly ended: number
  /** When the automation last changed. Left as it was when undefined. */
  readonly updated?: number
  /**
   * When the run started, if it happened: it is counted even if the automation was paused meanwhile, which stays
   * paused unless this was its last run.
   */
  readonly ran?: number
  readonly note?: Note
  readonly failures?: "reset" | "count"
  /** The code state it returned. */
  readonly state?: Schema.Json
  /** The code returned `done`. */
  readonly done?: boolean
}

/**
 * Records `outcome` and moves the schedule past the slot or event `run` consumed. Nothing is written when another
 * process recorded a run since `run` started, when the automation is done, or when it was paused and the run never
 * happened. An edit that replaced the trigger meanwhile keeps its schedule, and the run is still recorded.
 */
export const settle = (current: Record, run: Run, outcome: Outcome): Record | undefined => {
  const status = current.schedule.lifecycle._tag
  if (current.history.runCount !== run.runCount || status === "Done") return undefined
  if (status === "Paused" && outcome.ran === undefined) return undefined
  // A late completion after a lease handoff must not advance the following slot.
  const sameTrigger = isDeepStrictEqual(current.schedule.trigger, run.trigger)
  if (sameTrigger && run.due !== undefined && nextDue(current.schedule) !== run.due) return undefined
  const history = noted(current.history, outcome.note, outcome.ended, outcome.failures)
  return {
    ...current,
    state: outcome.state !== undefined && isDeepStrictEqual(current.state, run.state) ? outcome.state : current.state,
    history: outcome.ran === undefined ? history : { ...history, runCount: run.runCount + 1, lastRunAt: outcome.ran },
    updated: outcome.updated ?? current.updated,
    schedule: sameTrigger
      ? advance(current, run, outcome.ended, outcome.done === true, status)
      : held(current.schedule, status),
  }
}

const advance = (current: Record, run: Run, ended: number, done: boolean, status: "Active" | "Paused"): Schedule => {
  const schedule = current.schedule
  if (schedule._tag === "Watch") {
    const cursor = run.claim._tag === "Event" ? run.claim.cursor : schedule.lifecycle.cursor
    return Watch.make({ ...schedule, lifecycle: done ? WatchDone.make({ cursor }) : watchIn(status, cursor) })
  }
  if (schedule.lifecycle._tag === "Done") return schedule
  if (run.claim._tag !== "Scheduled")
    return done ? Timer.make({ ...schedule, lifecycle: TimerDone.make({}) }) : held(schedule, status)
  const next = following(schedule.trigger, current.tz, schedule.lifecycle.nextDue, ended)
  return Timer.make({
    ...schedule,
    lifecycle:
      done || finished(current.expiresAt, next) || next === undefined ? TimerDone.make({}) : timerIn(status, next),
  })
}

/** `schedule` with the progress it has, in `status`, and no retry time. */
const held = (schedule: Schedule, status: "Active" | "Paused"): Schedule => {
  if (schedule._tag === "Watch")
    return Watch.make({ ...schedule, lifecycle: watchIn(status, schedule.lifecycle.cursor) })
  if (schedule.lifecycle._tag === "Done") return schedule
  return Timer.make({ ...schedule, lifecycle: timerIn(status, schedule.lifecycle.nextDue) })
}

const timerIn = (status: "Active" | "Paused", nextDue: number) =>
  status === "Paused" ? TimerPaused.make({ nextDue }) : TimerActive.make({ nextDue })

const watchIn = (status: "Active" | "Paused", cursor: string | null) =>
  status === "Paused" ? WatchPaused.make({ cursor }) : WatchActive.make({ cursor })

const noted = (history: History, note: Note | undefined, at: number, failures?: "reset" | "count"): History => {
  const count = failures === undefined ? {} : { failures: failures === "reset" ? 0 : history.failures + 1 }
  if (note?.lastOutcome === undefined) return { ...history, ...note, ...count }
  // Expiry and config-disabled deferrals are not run attempts, so keep the last run's output and delivery session.
  if (note.lastOutcome === "expired" || note.lastOutcome === "disabled") {
    return { ...history, ...note, lastOutcomeAt: at, ...count }
  }
  const lastMessageID = "lastMessageID" in note ? note.lastMessageID : history.lastMessageID
  return {
    runCount: history.runCount,
    failures: history.failures,
    ...(history.lastRunAt !== undefined && { lastRunAt: history.lastRunAt }),
    lastOutcome: note.lastOutcome,
    lastOutcomeAt: at,
    ...(note.lastOutput !== undefined && { lastOutput: note.lastOutput }),
    ...(note.lastDeliverySessionID !== undefined && { lastDeliverySessionID: note.lastDeliverySessionID }),
    ...(lastMessageID !== undefined && { lastMessageID }),
    ...count,
  }
}

/**
 * Pauses an active automation. A run that can't go on pauses it with the reason, even if it was already paused,
 * unless another run was recorded since it started.
 */
export const pause = (
  current: Record,
  now: number,
  failed?: { readonly runCount: number; readonly reason: string },
): Record | undefined => {
  const status = current.schedule.lifecycle._tag
  if (failed === undefined)
    return status === "Active" ? { ...current, updated: now, schedule: held(current.schedule, "Paused") } : undefined
  if (current.history.runCount !== failed.runCount || status === "Done") return undefined
  return {
    ...current,
    history: noted(current.history, { lastOutcome: "failed", lastOutput: failed.reason }, now),
    updated: now,
    schedule: held(current.schedule, "Paused"),
  }
}

/**
 * Resumes a paused automation. A timer keeps a slot still to come, or an `at` that fell due while paused, which runs
 * once late. A repeating one otherwise resumes at its next slot. It is done if that comes after its expiry, or it
 * has expired.
 */
export const resume = (current: Record, now: number): Record | undefined => {
  const schedule = current.schedule
  if (schedule.lifecycle._tag !== "Paused") return undefined
  const resumed = { ...current, history: { ...current.history, failures: 0 }, updated: now }
  if (schedule._tag === "Watch") {
    const cursor = schedule.lifecycle.cursor
    return {
      ...resumed,
      schedule: Watch.make({
        ...schedule,
        lifecycle: pastExpiry(current.expiresAt, now) ? WatchDone.make({ cursor }) : WatchActive.make({ cursor }),
      }),
    }
  }
  const due = schedule.lifecycle.nextDue
  const next = due > now ? due : (following(schedule.trigger, current.tz, due, now) ?? due)
  return {
    ...resumed,
    schedule: Timer.make({
      ...schedule,
      lifecycle:
        finished(current.expiresAt, next) || pastExpiry(current.expiresAt, now)
          ? TimerDone.make({})
          : TimerActive.make({ nextDue: next }),
    }),
  }
}

/**
 * Ends an active automation past its expiry. A watch ends at its expiry. A timer ends only once its slot is late:
 * until then the slot still runs, and its run ends the automation.
 */
export const expire = (current: Record, now: number): Record | undefined => {
  const schedule = current.schedule
  const expiresAt = current.expiresAt
  if (schedule.lifecycle._tag !== "Active" || expiresAt === undefined) return undefined
  const ended = { ...current, history: noted(current.history, { lastOutcome: "expired" }, now), updated: now }
  if (schedule._tag === "Watch") {
    if (now < expiresAt) return undefined
    return {
      ...ended,
      schedule: Watch.make({ ...schedule, lifecycle: WatchDone.make({ cursor: schedule.lifecycle.cursor }) }),
    }
  }
  if (!pastExpiry(expiresAt, now) || now - schedule.lifecycle.nextDue < LATE_AFTER) return undefined
  return { ...ended, schedule: Timer.make({ ...schedule, lifecycle: TimerDone.make({}) }) }
}

/**
 * Leaves an active automation's slot due until `until` and records why. A deferred watch reopens from now, so nothing
 * that happened meanwhile runs.
 */
export const defer = (
  current: Record,
  runCount: number,
  until: number,
  note: Note,
  now: number,
): Record | undefined => {
  const schedule = current.schedule
  if (current.history.runCount !== runCount || schedule.lifecycle._tag !== "Active") return undefined
  return {
    ...current,
    history: noted(current.history, note, now),
    updated: now,
    schedule:
      schedule._tag === "Watch"
        ? Watch.make({ ...schedule, lifecycle: WatchActive.make({ cursor: null, retryAt: until }) })
        : Timer.make({
            ...schedule,
            lifecycle: TimerActive.make({ nextDue: schedule.lifecycle.nextDue, retryAt: until }),
          }),
  }
}

/** Records what came of a run without touching its schedule, unless another run was recorded since it started. */
export const note = (current: Record, runCount: number, note: Note, now: number): Record | undefined =>
  current.history.runCount === runCount
    ? { ...current, history: noted(current.history, note, now), updated: now }
    : undefined

/**
 * Applies an edit. Replacing the trigger starts the new one's schedule, and a finished automation runs again. Otherwise the schedule is kept, and a new or removed expiry restarts a finished watch, from
 * now, or a finished repeating timer, at its next slot.
 */
export const edit = (current: Record, change: Change, now: number): Record => {
  const replaced = !isDeepStrictEqual(current.schedule.trigger, change.plan.trigger)
  return {
    id: current.id,
    projectID: current.projectID,
    directory: current.directory,
    ...definition(change),
    state: change.state === undefined ? current.state : change.state,
    history: { ...current.history, failures: 0 },
    created: current.created,
    updated: now,
    schedule: replaced ? replace(current.schedule, change.plan) : keep(current.schedule, change),
  }
}

const replace = (schedule: Schedule, plan: Plan) => {
  const next = started(plan)
  return schedule.lifecycle._tag === "Paused" ? held(next, "Paused") : next
}

const keep = (schedule: Schedule, change: Pick<Change, "plan" | "expires">): Schedule => {
  const plan = change.plan
  const status = schedule.lifecycle._tag
  if (schedule._tag === "Watch") {
    const agent = plan._tag === "Watch" ? plan.agent : schedule.agent
    if (status !== "Done")
      return Watch.make({ ...schedule, agent, lifecycle: watchIn(status, schedule.lifecycle.cursor) })
    if (change.expires === undefined) return Watch.make({ ...schedule, agent })
    return Watch.make({ ...schedule, agent, lifecycle: WatchActive.make({ cursor: null }) })
  }
  if (status !== "Done") return held(schedule, status)
  if (change.expires === undefined || schedule.trigger.type === "at" || plan._tag !== "Timer") return schedule
  return started(plan)
}

/**
 * Whether a create, or an edit that replaces the trigger or sets an expiry, would expire the automation before it
 * next runs.
 */
export const expiresFirst = (
  current: Record | undefined,
  change: Pick<Change, "plan" | "expiresAt" | "expires">,
  now: number,
) => {
  if (change.expiresAt === undefined) return false
  if (current === undefined) return (nextDue(started(change.plan)) ?? now) > change.expiresAt
  const replaced = !isDeepStrictEqual(current.schedule.trigger, change.plan.trigger)
  if (!replaced && typeof change.expires !== "string") return false
  const next = replaced ? replace(current.schedule, change.plan) : keep(current.schedule, change)
  return (nextDue(next) ?? now) > change.expiresAt
}
