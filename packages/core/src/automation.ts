export * as Automation from "./automation.js"

import { randomUUID } from "node:crypto"
import os from "node:os"
import path from "node:path"
import { isDeepStrictEqual } from "node:util"
import { and, asc, eq, gt, isNotNull, isNull, lte, min, or } from "drizzle-orm"
import {
  absurd,
  Cause,
  Clock,
  Context,
  Cron,
  DateTime,
  Deferred,
  Effect,
  Fiber,
  FiberHandle,
  FiberMap,
  Latch,
  Layer,
  Option,
  Result,
  Schema,
  Semaphore,
  Stream,
  SubscriptionRef,
} from "effect"
import { spaced } from "effect/Schedule"
import { Node, makeGlobalNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { FSUtil } from "@opencode/util/fs-util"
import {
  Action,
  ActionInput,
  ActionUpdate,
  CreateInput,
  DoneReason,
  durationMillis,
  EventTrigger,
  ID,
  Info,
  LastResult,
  ListCursor,
  Outcome,
  runSessionID,
  Schedule,
  Status,
  Target,
  TimerTrigger,
  Trigger,
  Update,
} from "@opencode/schema/automation"
import { AutomationLegacy } from "@opencode/schema/automation-legacy"
import type { ProjectID } from "@opencode/schema/project-id"
import { AbsolutePath } from "@opencode/schema/schema"
import { Agent } from "./agent.js"
import { type Invocation, matchesAuthor } from "./automation/author.js"
import { AutomationCode } from "./automation/code.js"
import { AutomationEvent } from "./automation/event.js"
import { AutomationLifecycle } from "./automation/lifecycle.js"
import { AutomationShell } from "./automation/shell.js"
import { AutomationTable } from "./automation/sql.js"
import { Config } from "./config.js"
import { Database } from "./database/database.js"
import { EnvironmentHost } from "./environment/host.js"
import { FileSystem } from "./filesystem.js"
import { Instance } from "./instance/service.js"
import { LeaderLease } from "./kv/lease.js"
import { Location } from "./location.js"
import { LocationServiceMap } from "./location-service-map.js"
import { Model } from "./model.js"
import { Permission } from "./permission.js"
import { Plugin } from "./plugin/service.js"
import { Project } from "./project.js"
import { Session } from "./session.js"
import { SessionDoorbell } from "./session/doorbell.js"
import { SessionExecution } from "./session/execution.js"
import { SessionMessage } from "./session/message.js"
import { SessionSchema } from "./session/schema.js"
import { requireOpen } from "./session/session.js"
import { SessionInboxTable, SessionTable } from "./session/sql.js"
import { SubagentDepth } from "./session/subagent-depth.js"
import { ShellResult } from "./shell/result.js"

export {
  Action,
  ActionInput,
  ActionUpdate,
  CreateInput,
  DoneReason,
  EventTrigger,
  ID,
  Info,
  LastResult,
  ListCursor,
  Outcome,
  Schedule,
  Status,
  Target,
  TimerTrigger,
  Trigger,
  Update,
}

export class NotFoundError extends Schema.TaggedError<NotFoundError>()("Automation.NotFoundError", {
  automationID: ID,
}) {
  override get message() {
    return `Automation not found: ${this.automationID}`
  }
}

export class InvalidError extends Schema.TaggedError<InvalidError>()("Automation.InvalidError", {
  reason: Schema.String,
}) {
  override get message() {
    return this.reason
  }
}

export class ConflictError extends Schema.TaggedError<ConflictError>()("Automation.ConflictError", {
  reason: Schema.String,
}) {
  override get message() {
    return this.reason
  }
}

export class InvalidCursorError extends Schema.TaggedError<InvalidCursorError>()("Automation.InvalidCursorError", {
  reason: Schema.String,
}) {
  override get message() {
    return this.reason
  }
}

export class DisabledError extends Schema.TaggedError<DisabledError>()("Automation.DisabledError", {}) {
  override get message() {
    return "Automations are disabled. Set automations to true in config to enable them."
  }
}

export interface ListInput {
  readonly sessionID?: SessionSchema.ID
  readonly projectID?: ProjectID
  /** Only automations in the project that owns this absolute directory, or that ran in it. */
  readonly directory?: string
}

export interface ListPageInput {
  readonly projectID?: ProjectID
  readonly sessionID?: SessionSchema.ID
  readonly status?: Status
  readonly limit?: number
  readonly cursor?: ListCursor
}

export interface ListPageOutput {
  readonly data: Info[]
  readonly cursor: { readonly next?: ListCursor }
}

/** First-party stable contract backing `/api/automation` and `ctx.automation`. */
export interface StableInterface {
  readonly create: (
    input: CreateInput,
  ) => Effect.Effect<Info, InvalidError | DisabledError | Session.NotFoundError | Permission.Error>
  readonly update: (
    id: ID,
    input: Update,
  ) => Effect.Effect<
    Info,
    NotFoundError | InvalidError | ConflictError | DisabledError | Session.NotFoundError | Permission.Error
  >
  readonly list: (
    input?: ListPageInput,
  ) => Effect.Effect<ListPageOutput, InvalidCursorError | InvalidError | DisabledError | Session.NotFoundError>
  readonly get: (id: ID) => Effect.Effect<Info, NotFoundError | DisabledError>
  readonly pause: (id: ID) => Effect.Effect<Info, NotFoundError | DisabledError | ConflictError>
  readonly resume: (id: ID) => Effect.Effect<Info, NotFoundError | DisabledError | ConflictError>
  readonly run: (id: ID) => Effect.Effect<Info, NotFoundError | DisabledError | ConflictError>
  readonly remove: (id: ID) => Effect.Effect<void, NotFoundError | DisabledError>
}

export interface Interface {
  readonly stable: StableInterface
  readonly create: (
    input: AutomationLegacy.CreateInput,
    invocation?: Invocation,
  ) => Effect.Effect<AutomationLegacy.Info, InvalidError | DisabledError | Session.NotFoundError | Permission.Error>
  /**
   * Changes an automation in place, keeping its id, owning session, run count and state. Changing its action or
   * trigger authorizes the result as create does; other updates validate without reauthorizing. A run already in
   * progress finishes, and is recorded against the automation as edited.
   */
  readonly update: (
    input: AutomationLegacy.UpdateInput,
    invocation?: Invocation,
  ) => Effect.Effect<
    AutomationLegacy.Info,
    NotFoundError | InvalidError | DisabledError | Session.NotFoundError | Permission.Error
  >
  /** Oldest first, leaving out automations whose directory has automations off. */
  readonly list: (
    input?: ListInput,
  ) => Effect.Effect<AutomationLegacy.Info[], InvalidError | DisabledError | Session.NotFoundError>
  /**
   * These fail with DisabledError when the automation's directory has automations off. `get` with a `projectID`
   * treats an automation in another project as missing, whatever its directory's config.
   */
  readonly get: (
    id: ID,
    options?: { readonly projectID?: ProjectID },
  ) => Effect.Effect<AutomationLegacy.Info, NotFoundError | DisabledError>
  readonly pause: (id: ID) => Effect.Effect<AutomationLegacy.Info, NotFoundError | DisabledError>
  readonly resume: (id: ID) => Effect.Effect<AutomationLegacy.Info, NotFoundError | DisabledError>
  /** Runs an active timer automation once now, leaving its schedule as it was. Event watches can't run now. */
  readonly runNow: (id: ID) => Effect.Effect<AutomationLegacy.Info, NotFoundError | DisabledError | InvalidError>
  readonly remove: (id: ID) => Effect.Effect<void, NotFoundError | DisabledError>
  /** Whether automations are enabled in the config of `directory`. */
  readonly enabled: (directory: string) => Effect.Effect<boolean, FileSystem.DirectoryNotFoundError>
  /** Runs every automation that is due now, at most once each. */
  readonly tick: Effect.Effect<void>
  /**
   * Owns timer ticks and MCP subscriptions until interrupted. A SQLite lease elects one scheduler per database.
   */
  readonly run: Effect.Effect<never>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Automation") {}

type Row = typeof AutomationTable.$inferSelect
type Record = AutomationLifecycle.Record
type Run = AutomationLifecycle.Run

const MINUTE = 60_000
const HOUR = 60 * MINUTE
const MIN_PROMPT_INTERVAL = MINUTE
const MIN_CODE_INTERVAL = 15_000
/** The loop re-reads the table at least this often, so clock jumps and missed doorbells are caught. */
const MAX_SLEEP = 30_000
const LEADER_KEY = "automation:leader"
const LEADER_TTL = 2 * MAX_SLEEP
/** How long a due automation waits before reading config again while automations are disabled there. */
const DISABLED_RETRY = HOUR
/** How long an automation whose prompt failed waits before trying again. */
const FAILED_RETRY = 5 * MINUTE
/** How many scheduled runs this process works on at once. */
const RUN_CONCURRENCY = 4

const duration = (value: string) =>
  Option.match(durationMillis(value), {
    onNone: () => Effect.fail(new InvalidError({ reason: `Invalid duration: ${value}` })),
    onSome: (millis) =>
      millis > 0
        ? Effect.succeed(millis)
        : Effect.fail(new InvalidError({ reason: `Duration must be positive: ${value}` })),
  })

const RELATIVE = /^in\s+(.+)$/i
const ISO_TIME = /^(\d{4})-(\d{2})-(\d{2})[T ](\d{2}):(\d{2})(?::(\d{2})(?:\.(\d+))?)?(Z|([+-])(\d{2}):?(\d{2}))?$/i

const invalidTime = (raw: string) =>
  `Invalid time: ${raw}. Use "in 10 minutes", an ISO 8601 timestamp with offset (2026-10-27T14:00:00Z), or a wall-clock time (2026-10-27T09:00).`

/** Parses "in 10 minutes", an ISO 8601 instant with an offset, or an ISO 8601 wall-clock time in `zone`. */
const parseTime = (raw: string, zone: DateTime.TimeZone, now: number) => {
  const input = raw.trim()
  const relative = RELATIVE.exec(input)
  if (relative) {
    return Option.flatMap(durationMillis(relative[1]), (delay) =>
      delay > 0 ? Option.map(DateTime.make(now + delay), DateTime.toEpochMillis) : Option.none(),
    )
  }
  const match = ISO_TIME.exec(input)
  if (!match) return Option.none()
  const year = Number(match[1])
  const month = Number(match[2])
  const day = Number(match[3])
  const hour = Number(match[4])
  const minute = Number(match[5])
  const second = match[6] === undefined ? 0 : Number(match[6])
  const millisecond = match[7] === undefined ? 0 : Number(match[7].slice(0, 3).padEnd(3, "0"))
  // Build from UTC parts and check them back so parsing never depends on host TZ,
  // engine-specific Date string rules, or silent calendar rollover (such as Feb 30).
  const utc = DateTime.make({ year, month, day, hour, minute, second, millisecond })
  if (Option.isNone(utc)) return Option.none()
  const parts = DateTime.toPartsUtc(utc.value)
  if (
    parts.year !== year ||
    parts.month !== month ||
    parts.day !== day ||
    parts.hour !== hour ||
    parts.minute !== minute ||
    parts.second !== second
  ) {
    return Option.none()
  }
  if (match[8] === undefined) {
    return Option.map(
      DateTime.makeZoned(utc.value, { timeZone: zone, adjustForTimeZone: true }),
      DateTime.toEpochMillis,
    )
  }
  if (match[9] === undefined) return Option.some(DateTime.toEpochMillis(utc.value))
  const offsetHour = Number(match[10])
  const offsetMinute = Number(match[11])
  if (offsetHour > 23 || offsetMinute > 59) return Option.none()
  const offset = (match[9] === "+" ? 1 : -1) * (offsetHour * 60 + offsetMinute) * MINUTE
  return Option.map(
    DateTime.makeZoned(utc.value, { timeZone: offset, adjustForTimeZone: true }),
    DateTime.toEpochMillis,
  )
}

const timedOut = (timeout: string) => `Timed out after ${timeout}`

/** Runs `effect`, switching to `orElse` once `timeout` has passed since the run started at `now`. */
const limited = <A, E, R, A2, E2, R2>(
  timeout: string | undefined,
  now: number,
  effect: Effect.Effect<A, E, R>,
  orElse: (timeout: string) => Effect.Effect<A2, E2, R2>,
) => {
  if (timeout === undefined) return effect
  return Clock.currentTimeMillis.pipe(
    Effect.flatMap((at) =>
      Effect.timeoutOrElse(effect, {
        duration: Math.max(0, now + AutomationLifecycle.millis(timeout) - at),
        orElse: () => orElse(timeout),
      }),
    ),
  )
}

/** What create and update validate: create's input, where an update may also pass false to remove an expiry or timeout. */
type PrepareInput = Omit<AutomationLegacy.CreateInput, "expires" | "timeout"> & {
  readonly expires?: string | false
  readonly timeout?: string | false
}

const DEFAULT_LIST_LIMIT = 50
const MAX_LIST_LIMIT = 200
const MODEL_REF_PATTERN = /^[^/#]+\/[^#]+(?:#[^#]+)?$/u

const optionalTime = (value: number | undefined) => (value === undefined ? undefined : DateTime.makeUnsafe(value))

const formatDuration = (ms: number) =>
  ms % 1000 === 0 ? `${ms / 1000} ${ms === 1000 ? "second" : "seconds"}` : `${ms} millis`

const toLegacyTrigger = (trigger: TimerTrigger): AutomationLegacy.Trigger => {
  switch (trigger.type) {
    case "at":
      return { type: "at", at: DateTime.formatIso(trigger.at) }
    case "every":
      return { type: "every", every: formatDuration(trigger.every) }
    case "cron":
      return { type: "cron", cron: trigger.cron, tz: trigger.tz }
  }
}

const toLegacyTarget = (target: Target): Effect.Effect<AutomationLegacy.Target, InvalidError> => {
  if (target.type === "session") return Effect.succeed({ session: target.sessionID })
  if (target.model === undefined) return Effect.succeed({ subagent: target.agent })
  const formatted =
    target.model.variant === undefined
      ? `${target.model.providerID}/${target.model.id}`
      : `${target.model.providerID}/${target.model.id}#${target.model.variant}`
  if (!MODEL_REF_PATTERN.test(formatted))
    return Effect.fail(new InvalidError({ reason: `Invalid model reference: ${formatted}` }))
  return Effect.succeed({ subagent: target.agent, model: formatted })
}

const toLegacyAction = (
  action: ActionInput,
): Effect.Effect<
  { readonly action: AutomationLegacy.ActionInput; readonly timeout?: string; readonly state?: Schema.Json },
  InvalidError
> => {
  switch (action.type) {
    case "prompt":
      return action.to === undefined
        ? Effect.succeed({ action: { type: "prompt", prompt: action.prompt } })
        : toLegacyTarget(action.to).pipe(
            Effect.map((to) => ({ action: { type: "prompt" as const, prompt: action.prompt, to } })),
          )
    case "code":
      return Effect.succeed({
        action: { type: "code", code: action.code, ...(action.args !== undefined && { args: action.args }) },
        ...(action.timeout !== undefined && { timeout: formatDuration(action.timeout) }),
        ...(action.state !== undefined && { state: action.state }),
      })
    case "shell":
      return Effect.succeed({
        action: { type: "shell", command: action.command },
        ...(action.timeout !== undefined && { timeout: formatDuration(action.timeout) }),
      })
  }
}

/** Compares a stable timer trigger to the stored row by meaning so echoing back a stored trigger stays a no-op. */
const sameStableTrigger = (next: TimerTrigger, previous: Record): boolean => {
  if (previous.schedule._tag !== "Timer") return false
  const prev = previous.schedule.trigger
  switch (next.type) {
    case "at": {
      if (prev.type !== "at") return false
      const zone = Option.getOrElse(DateTime.zoneMakeNamed(previous.tz), () => DateTime.zoneMakeLocal())
      const prevMs = parseTime(prev.at, zone, previous.created)
      return Option.isSome(prevMs) && prevMs.value === DateTime.toEpochMillis(next.at)
    }
    case "every": {
      if (prev.type !== "every") return false
      const prevMs = durationMillis(prev.every)
      return Option.isSome(prevMs) && prevMs.value === next.every
    }
    case "cron":
      return prev.type === "cron" && prev.cron === next.cron && (prev.tz ?? previous.tz) === next.tz
  }
}

const defaultTarget = (to: AutomationLegacy.Target | undefined, owner?: SessionSchema.Info) =>
  to ?? (owner === undefined ? undefined : { session: owner.id })

/**
 * Whether an update supplies the same action as the stored definition, after defaults are applied. Must compare every
 * stored field: when true the stored action is kept, so an ignored field would be silently discarded.
 */
const sameAction = (
  next: AutomationLegacy.ActionInput,
  previous: AutomationLegacy.Action,
  owner?: SessionSchema.Info,
) => {
  if (next === previous) return true
  switch (next.type) {
    case "code":
      return previous.type === "code" && next.code === previous.code && isDeepStrictEqual(next.args, previous.args)
    case "shell":
      return previous.type === "shell" && next.command === previous.command
    case "prompt": {
      if (previous.type !== "prompt" || next.prompt !== previous.prompt) return false
      const to = defaultTarget(next.to, owner)
      if (to === undefined) return false
      return (
        to.session === previous.to.session && to.subagent === previous.to.subagent && to.model === previous.to.model
      )
    }
  }
}

/**
 * Whether an update supplies the same trigger as the stored schedule. Must compare every stored field: when true the
 * stored trigger is kept, so an ignored field would be silently discarded.
 */
const sameTrigger = (next: AutomationLegacy.Trigger, previous: AutomationLegacy.Trigger) => {
  if (next === previous) return true
  switch (next.type) {
    case "at":
      return previous.type === "at" && next.at === previous.at && next.tz === previous.tz
    case "every":
      return previous.type === "every" && next.every === previous.every && next.tz === previous.tz
    case "cron":
      return previous.type === "cron" && next.cron === previous.cron && next.tz === previous.tz
    case "event":
      return (
        previous.type === "event" &&
        next.server === previous.server &&
        next.event === previous.event &&
        isDeepStrictEqual(next.args, previous.args)
      )
  }
}

const deliverySummary = (sessionID: SessionSchema.ID, subagent?: Agent.ID) =>
  `${subagent === undefined ? "Prompted" : "Started subagent"} ${sessionID}`

const toLegacyInfo = (record: Record, running: boolean): AutomationLegacy.Info => ({
  id: record.id,
  name: record.name,
  projectID: record.projectID,
  sessionID: record.sessionID,
  directory: record.directory,
  trigger: record.schedule.trigger,
  tz: record.tz,
  action: record.action,
  expires: optionalTime(record.expiresAt),
  status: AutomationLifecycle.status(record.schedule),
  nextDueAt: optionalTime(AutomationLifecycle.nextDue(record.schedule)),
  runCount: record.history.runCount,
  lastRunAt: optionalTime(record.history.lastRunAt),
  lastOutcome: record.history.lastOutcome,
  lastOutput: record.history.lastOutput,
  timeout: record.timeout,
  ...(running && { running }),
  state: record.state ?? undefined,
  time: { created: DateTime.makeUnsafe(record.created), updated: DateTime.makeUnsafe(record.updated) },
})

const toStableTimerTrigger = (trigger: AutomationLifecycle.TimerTrigger, record: Record): TimerTrigger => {
  switch (trigger.type) {
    case "at": {
      const zone = Option.getOrElse(DateTime.zoneMakeNamed(record.tz), () => DateTime.zoneMakeLocal())
      const ms = Option.getOrElse(
        parseTime(trigger.at, zone, record.created),
        () => AutomationLifecycle.nextDue(record.schedule) ?? record.created,
      )
      return { type: "at", at: DateTime.makeUnsafe(ms) }
    }
    case "every":
      return { type: "every", every: AutomationLifecycle.millis(trigger.every) }
    case "cron":
      return { type: "cron", cron: trigger.cron, tz: trigger.tz ?? record.tz }
  }
}

const toStableSchedule = (record: Record): Schedule => {
  const reason: DoneReason = record.history.lastOutcome === "expired" ? "expired" : "finished"
  const schedule = record.schedule
  if (schedule._tag === "Watch") {
    const trigger: EventTrigger = {
      type: "event",
      server: schedule.trigger.server,
      event: schedule.trigger.event,
      ...(schedule.trigger.args !== undefined && { args: schedule.trigger.args }),
    }
    const state =
      schedule.lifecycle._tag === "Active"
        ? ({ type: "active" } as const)
        : schedule.lifecycle._tag === "Paused"
          ? ({ type: "paused" } as const)
          : ({ type: "done", reason } as const)
    return { type: "watch", trigger, state }
  }
  const trigger = toStableTimerTrigger(schedule.trigger, record)
  const state =
    schedule.lifecycle._tag === "Active"
      ? ({ type: "active", nextDue: DateTime.makeUnsafe(schedule.lifecycle.nextDue) } as const)
      : schedule.lifecycle._tag === "Paused"
        ? ({ type: "paused", nextDue: DateTime.makeUnsafe(schedule.lifecycle.nextDue) } as const)
        : ({ type: "done", reason } as const)
  return { type: "timer", trigger, state }
}

const toStableAction = (record: Record): Action => {
  const action = record.action
  const timeout = record.timeout === undefined ? undefined : AutomationLifecycle.millis(record.timeout)
  switch (action.type) {
    case "prompt": {
      const to: Target =
        action.to.session !== undefined
          ? { type: "session", sessionID: action.to.session }
          : {
              type: "subagent",
              agent: action.to.subagent,
              ...(action.to.model !== undefined && { model: Model.Ref.parse(action.to.model) }),
            }
      return { type: "prompt", prompt: action.prompt, to }
    }
    case "code":
      return {
        type: "code",
        code: action.code,
        ...(action.args !== undefined && { args: action.args }),
        state: record.state,
        ...(timeout !== undefined && { timeout }),
      }
    case "shell":
      return { type: "shell", command: action.command, ...(timeout !== undefined && { timeout }) }
  }
}

const toStableLastResult = (history: AutomationLifecycle.History): LastResult | undefined => {
  const outcome = history.lastOutcome
  if (outcome === undefined) return undefined
  switch (outcome) {
    case "fired":
    case "late": {
      const at = optionalTime(history.lastOutcomeAt ?? history.lastRunAt)
      return {
        type: outcome,
        ...(at !== undefined && { at }),
        ...(history.lastOutput !== undefined && { output: history.lastOutput }),
        ...(history.lastDeliverySessionID !== undefined && { sessionID: history.lastDeliverySessionID }),
      }
    }
    case "skipped":
    case "failed": {
      // Do not fabricate `at` from `time_updated` for pre-migration rows without `last_outcome_at`.
      const at = optionalTime(history.lastOutcomeAt)
      return {
        type: outcome,
        ...(at !== undefined && { at }),
        ...(history.lastOutput !== undefined && { output: history.lastOutput }),
      }
    }
    case "disabled":
    case "expired": {
      const at = optionalTime(history.lastOutcomeAt)
      return { type: outcome, ...(at !== undefined && { at }) }
    }
  }
}

const toInfo = (record: Record, running: boolean): Info => {
  const last = toStableLastResult(record.history)
  return {
    id: record.id,
    name: record.name,
    projectID: record.projectID,
    ...(record.sessionID !== undefined && { sessionID: record.sessionID }),
    directory: AbsolutePath.make(record.directory),
    schedule: toStableSchedule(record),
    action: toStableAction(record),
    running,
    runCount: record.history.runCount,
    ...(last !== undefined && { last }),
    time: {
      created: DateTime.makeUnsafe(record.created),
      updated: DateTime.makeUnsafe(record.updated),
      ...(record.expiresAt !== undefined && { expires: DateTime.makeUnsafe(record.expiresAt) }),
      ...(record.history.lastRunAt !== undefined && { lastRun: DateTime.makeUnsafe(record.history.lastRunAt) }),
    },
  }
}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const database = yield* Database.Service
    const db = database.db
    const fs = yield* FSUtil.Service
    const host = yield* EnvironmentHost.Service
    const sessions = yield* Session.Service
    const projects = yield* Project.Service
    const locations = yield* LocationServiceMap.Service
    const instances = yield* Instance.Service
    const execution = yield* SessionExecution.Service
    const scope = yield* Effect.scope
    const doorbell = yield* Latch.make()
    const watches = yield* FiberMap.make<ID>()
    // The expiry each open watch waits for, so an update can move it without reopening the stream.
    const deadlines = new Map<ID, SubscriptionRef.SubscriptionRef<number | null>>()
    // Scheduled runs, one per automation, owned by leadership like watches.
    const runs = yield* FiberMap.make<ID>()
    const slots = yield* Semaphore.make(RUN_CONCURRENCY)
    const beat = yield* FiberHandle.make()
    // Automations a Run now is running in this process.
    const manual = new Set<ID>()
    // Code and shell runs in progress in this process, counted because a timer slot can start before the previous command exits.
    const inflight = new Map<ID, number>()
    const running = <A, E, R>(id: ID, effect: Effect.Effect<A, E, R>) =>
      Effect.acquireUseRelease(
        Effect.sync(() => inflight.set(id, (inflight.get(id) ?? 0) + 1)),
        () => effect,
        () =>
          Effect.sync(() => {
            const left = (inflight.get(id) ?? 1) - 1
            if (left > 0) inflight.set(id, left)
            else inflight.delete(id)
          }),
      )
    const info = (record: Record, isRunning = inflight.has(record.id)) => toLegacyInfo(record, isRunning)
    const stableInfo = (record: Record, isRunning = inflight.has(record.id)) => toInfo(record, isRunning)

    /**
     * The agent a run's child Session starts with, if `owner` could start it with the subagent tool: not hidden, not
     * primary-only, within the depth limit and already allowed in the owner's current Location. The code/tools
     * authorized when the automation was created do not grant permission to start a child. A `model` the target
     * names is resolved here too, in the same Location as the agent.
     */
    const subagent = (
      owner: SessionSchema.Info,
      id: Agent.ID,
      invocation?: Invocation,
      model?: string,
      authorize = true,
    ) =>
      Effect.gen(function* () {
        yield* Plugin.awaitActivation
        const location = yield* Location.Service
        if (location.project.id !== owner.projectID)
          return yield* new InvalidError({ reason: "The creating session's location is no longer in its project" })
        const config = yield* Config.Service
        const limit = yield* SubagentDepth.reached(owner, sessions, config)
        if (limit !== undefined) return yield* new InvalidError({ reason: `Subagent depth limit reached (${limit})` })
        const agents = yield* Agent.Service
        const agent = yield* agents.resolve(id)
        if (!agent) return yield* new InvalidError({ reason: `Unknown subagent: ${id}` })
        if (agent.hidden) return yield* new InvalidError({ reason: `Subagent ${id} is hidden` })
        if (agent.mode === "primary") return yield* new InvalidError({ reason: `Agent ${id} is primary-only` })
        const creator = yield* agents.resolve(owner.agent)
        if (!creator)
          return yield* new InvalidError({
            reason: `Creating session's agent not found: ${owner.agent ?? "(default)"}`,
          })
        if (invocation && !matchesAuthor(owner, creator, invocation))
          return yield* new InvalidError({ reason: "Use the session's current agent for the automation" })
        const models = yield* Model.Service
        const resolved =
          model === undefined
            ? undefined
            : yield* Model.resolveRef(models, model).pipe(
                Effect.mapError((error) => new InvalidError({ reason: error.reason })),
              )
        if (authorize) {
          const permission = yield* Permission.Service
          yield* permission
            .assert({
              action: "subagent",
              resources: [agent.id],
              ...(invocation ?? { sessionID: owner.id, agent: creator.id }),
            })
            .pipe(
              // Only consulted for an ask. Never borrow an ambient grant, even if a hook turned a config allow into an ask.
              Effect.provideService(Permission.Unattended, [{ action: "subagent", resource: "*", effect: "deny" }]),
            )
        }
        return { agent, model: resolved }
      }).pipe(instances.provide(owner))

    /** Runs `effect` in the Location of `directory`; fails with DirectoryNotFoundError when the folder is gone. */
    const inDirectory =
      (directory: string, workspaceID?: Location.Ref["workspaceID"]) =>
      <A, E, R>(effect: Effect.Effect<A, E, R>) =>
        Effect.provide(
          effect,
          locations.get(LocationServiceMap.canonical({ directory: AbsolutePath.make(directory), workspaceID })),
        )

    // Config is per location, so an automation follows the config of the directory it runs in.
    const settings = (directory: string, workspaceID?: Location.Ref["workspaceID"]) =>
      Effect.gen(function* () {
        const config = yield* Config.Service
        const entries = yield* config.entries()
        return {
          enabled: Config.latest(entries, "automations") ?? true,
          timezone: Config.latest(entries, "timezone"),
        }
      }).pipe(inDirectory(directory, workspaceID))

    // An automation whose folder is gone or unreadable stays manageable, so it can be inspected and deleted.
    // Read cold local directories without booting a full Location or attaching watchers so polls do not churn.
    // Remote workspace placements do not live on the host filesystem, so keep them on the booted Location path.
    const visible = (directory: string, workspaceID?: Location.Ref["workspaceID"]) =>
      Effect.gen(function* () {
        if (workspaceID === undefined && host.available && !(yield* fs.isDir(directory))) return true
        const ref = LocationServiceMap.canonical({ directory: AbsolutePath.make(directory), workspaceID })
        const enabled =
          workspaceID === undefined && locations.configEntries
            ? locations.configEntries(ref).pipe(Effect.map((entries) => Config.latest(entries, "automations") ?? true))
            : settings(directory, workspaceID).pipe(Effect.map((value) => value.enabled))
        return yield* enabled.pipe(
          Effect.catchTags({
            "FileSystem.DirectoryNotFoundError": () => Effect.succeed(true),
            "FileSystem.DirectoryAccessDeniedError": () => Effect.succeed(true),
          }),
        )
      })

    /** No code path writes a row that doesn't decode, so one that doesn't is a defect. */
    const decoded = (row: Row) =>
      Result.match(AutomationLifecycle.decode(row), {
        onSuccess: Effect.succeed,
        onFailure: (reason) => Effect.die(new Error(`Automation ${row.id} is stored in an invalid state: ${reason}`)),
      })

    /** Lists and the scheduler skip a row that doesn't decode, so one bad row doesn't stop the rest. */
    const readable = (rows: ReadonlyArray<Row>) =>
      Effect.forEach(rows, (row) =>
        Result.match(AutomationLifecycle.decode(row), {
          onSuccess: (record) => Effect.succeed([record]),
          onFailure: (reason) =>
            Effect.logWarning("automation skipped: stored in an invalid state", { automationID: row.id, reason }).pipe(
              Effect.as([]),
            ),
        }),
      ).pipe(Effect.map((records) => records.flat()))

    const findRow = (id: ID) =>
      db
        .select()
        .from(AutomationTable)
        .where(eq(AutomationTable.id, id))
        .get()
        .pipe(
          Effect.orDie,
          Effect.flatMap((row) => (row ? Effect.succeed(row) : Effect.fail(new NotFoundError({ automationID: id })))),
        )

    const find = (id: ID) => findRow(id).pipe(Effect.flatMap(decoded))

    /**
     * The row of an automation callers may manage: it exists, is in `projectID` when given, and its directory has
     * automations on. Ownership is checked first so another project's config is never read.
     */
    const findVisibleRow = (id: ID, projectID?: ProjectID) =>
      Effect.gen(function* () {
        const row = yield* findRow(id)
        if (projectID !== undefined && row.project_id !== projectID)
          return yield* new NotFoundError({ automationID: id })
        if (!(yield* visible(row.directory))) return yield* new DisabledError()
        return row
      })

    const findVisible = (id: ID, projectID?: ProjectID) => findVisibleRow(id, projectID).pipe(Effect.flatMap(decoded))

    /**
     * Reads the automation, applies `change` to it and writes what it returns, in one transaction, so nothing written
     * since the caller read it is lost. Undefined writes nothing.
     */
    const transition = <E>(id: ID, change: (current: Record) => Effect.Effect<Record | undefined, E>) =>
      db
        .transaction((tx) =>
          Effect.gen(function* () {
            const row = yield* tx
              .select()
              .from(AutomationTable)
              .where(eq(AutomationTable.id, id))
              .get()
              .pipe(Effect.orDie)
            if (!row) return undefined
            const next = yield* change(yield* decoded(row))
            if (next === undefined) return undefined
            yield* tx
              .update(AutomationTable)
              .set(AutomationLifecycle.encode(next))
              .where(eq(AutomationTable.id, id))
              .run()
              .pipe(Effect.orDie)
            return next
          }),
        )
        .pipe(Effect.catchTag("SqlError", Effect.die))

    const apply = (id: ID, change: (current: Record) => Record | undefined) =>
      transition(id, (current) => Effect.succeed(change(current)))

    const settle = (record: Record, run: Run, outcome: AutomationLifecycle.Outcome) =>
      apply(record.id, (current) => AutomationLifecycle.settle(current, run, outcome))

    const pauseNotice = (record: Record, reason: string) =>
      `Automation "${record.name}" (${record.id}) paused${reason ? `: ${reason}` : ""}`

    /** Pauses with the reason a run couldn't go on, unless another run was recorded since `runCount`. */
    const pauseWith = Effect.fnUntraced(function* (id: ID, runCount: number, now: number, reason: string) {
      let notify = false
      const paused = yield* apply(id, (current) => {
        const next = AutomationLifecycle.pause(current, now, { runCount, reason })
        notify = next !== undefined && current.schedule.lifecycle._tag === "Active"
        return next
      })
      if (!notify || !paused?.sessionID) return paused
      yield* sessions
        .synthetic({
          sessionID: paused.sessionID,
          text: pauseNotice(paused, reason),
          description: `Automation "${paused.name}" paused`,
          metadata: { automation: { id: paused.id, name: paused.name } },
        })
        .pipe(
          Effect.catchTag("Session.NotFoundError", () => Effect.void),
          Effect.catchCause((cause) =>
            Cause.hasInterruptsOnly(cause)
              ? Effect.interrupt
              : Effect.logWarning("automation pause notice failed", {
                  automationID: paused.id,
                  sessionID: paused.sessionID,
                  cause,
                }),
          ),
        )
      return paused
    })

    const pending = (id: SessionMessage.ID) =>
      db
        .select({ delivery: SessionInboxTable.delivery })
        .from(SessionInboxTable)
        .where(eq(SessionInboxTable.id, id))
        .get()
        .pipe(Effect.orDie)

    const existing = (sessionID: SessionSchema.ID) =>
      sessions.get(sessionID).pipe(Effect.catchTag("Session.NotFoundError", () => Effect.undefined))

    const promptTarget = Effect.fnUntraced(function* (record: Record, run: Run, to: AutomationLegacy.Target) {
      if (to.session !== undefined) {
        const target = yield* existing(to.session)
        if (!target) return yield* new InvalidError({ reason: `Target session ${to.session} no longer exists` })
        if (target.projectID !== record.projectID)
          return yield* new InvalidError({ reason: `Target session ${to.session} moved to another project` })
        return yield* requireOpen(target)
      }

      // The child hangs off the creating Session, so a run needs that Session.
      const owner = record.sessionID === undefined ? undefined : yield* existing(record.sessionID)
      if (!owner)
        return yield* new InvalidError({ reason: "The session that created this automation no longer exists" })
      if (owner.projectID !== record.projectID)
        return yield* new InvalidError({ reason: "The session that created this automation moved to another project" })
      const target = yield* subagent(owner, to.subagent, undefined, to.model).pipe(
        Effect.catchTags({
          "Permission.BlockedError": (error) =>
            new InvalidError({ reason: `Cannot start subagent ${to.subagent}: ${error.message}` }),
          "Permission.CorrectedError": (error) =>
            new InvalidError({ reason: `Cannot start subagent ${to.subagent}: ${error.message}` }),
        }),
      )
      // The id is derived from the run too, so a retry adopts the child it already started instead of leaking one.
      // Like the subagent tool's children it inherits the parent's location and permissions, but it reports to no one.
      const child = yield* sessions
        .create({
          id: runSessionID(record.id, run.runCount + 1),
          parentID: owner.id,
          agent: target.agent.id,
          model: target.model ?? target.agent.model ?? owner.model,
          title: record.name,
        })
        .pipe(Effect.catchTag("Session.FolderNotFoundError", (error) => new InvalidError({ reason: error.message })))
      // Session.create adopts an existing ID, even if its caller requested a different parent, agent or model.
      if (
        child.parentID !== owner.id ||
        child.agent !== target.agent.id ||
        child.projectID !== record.projectID ||
        (target.model !== undefined &&
          (child.model?.providerID !== target.model.providerID ||
            child.model?.id !== target.model.id ||
            (child.model?.variant ?? "default") !== (target.model.variant ?? "default")))
      )
        return yield* new InvalidError({
          reason: `Run child ${child.id} has a different parent, agent, model or project`,
        })
      if (!isDeepStrictEqual(child.location, owner.location))
        return yield* new InvalidError({ reason: `Run child ${child.id} is no longer in the creator's location` })
      if (!isDeepStrictEqual(child.permissions, owner.permissions))
        return yield* new InvalidError({ reason: `Run child ${child.id} no longer matches the creator's permissions` })
      return yield* requireOpen(child)
    })

    const codeFailed = Effect.fnUntraced(function* (
      record: Record,
      run: Run,
      outcome: Extract<AutomationCode.Outcome, { ok: false }>,
    ) {
      const ended = yield* Clock.currentTimeMillis
      // Preserve the diagnostic even when logs alone would fill the budget.
      const reason = outcome.output === undefined ? outcome.error : `${outcome.error}\n${outcome.output}`
      return yield* settle(record, run, {
        ended,
        updated: ended,
        failures: "count",
        note: { lastOutcome: "failed", lastOutput: AutomationCode.boundedOutput(reason) },
      })
    })

    const runShell = Effect.fnUntraced(function* (
      record: Record,
      run: Run,
      action: Extract<AutomationLegacy.Action, { type: "shell" }>,
      now: number,
    ) {
      const number = run.runCount + 1
      const owner = record.sessionID === undefined ? undefined : yield* existing(record.sessionID)
      if (!owner)
        return yield* pauseWith(
          record.id,
          run.runCount,
          now,
          "The session that authorized this command no longer exists",
        )
      // A workspace session's commands belong in its sandbox, which an automation here cannot reach.
      if (owner.location.workspaceID !== undefined)
        return yield* pauseWith(
          record.id,
          run.runCount,
          now,
          "The session that authorized this command runs in a workspace environment",
        )
      const missingDirectory = () =>
        pauseWith(record.id, run.runCount, now, `Directory no longer exists: ${record.directory}`)
      // The saved Location may still be cached after its directory is removed.
      if (!(yield* fs.isDir(record.directory))) return yield* missingDirectory()

      const admitted = yield* Deferred.make<void, FileSystem.DirectoryNotFoundError>()
      yield* Effect.gen(function* () {
        // The timeout counts from the run's start, launch included, and stops the command.
        const fail = (timeout: string) => Effect.fail(new Error(timedOut(timeout)))
        const started = yield* limited(
          record.timeout,
          now,
          AutomationShell.start(owner, action, record.directory),
          fail,
        ).pipe(Effect.result)

        // Advance on launch, so the next timer slot or event can start before this command exits.
        yield* settle(record, run, { ended: now, updated: now, ran: now })
        yield* Deferred.succeed(admitted, undefined)

        const ended = yield* (
          Result.isSuccess(started) ? limited(record.timeout, now, started.success, fail) : Effect.fail(started.failure)
        ).pipe(Effect.result)
        const captured = Result.isSuccess(ended) ? ShellResult.output(ended.success) : undefined
        const output = captured
          ? `Exit code: ${captured.exit ?? "unknown"}\n${captured.output}`
          : Result.isFailure(ended)
            ? ended.failure.message
            : ""
        const at = yield* Clock.currentTimeMillis
        // A late completion must not replace a newer run's result or the reason the automation paused.
        yield* apply(record.id, (current) =>
          current.schedule.lifecycle._tag === "Paused"
            ? undefined
            : AutomationLifecycle.note(
                current,
                number,
                {
                  lastOutcome: captured?.exit === 0 ? "fired" : "failed",
                  lastOutput: AutomationCode.boundedOutput(output),
                },
                at,
              ),
        )
      }).pipe(
        Effect.asVoid,
        (effect) => running(record.id, effect),
        inDirectory(record.directory),
        Effect.onExit((exit) => Deferred.done(admitted, exit)),
        Effect.forkIn(scope),
      )
      return yield* Deferred.await(admitted).pipe(
        Effect.catchTag("FileSystem.DirectoryNotFoundError", missingDirectory),
      )
    })

    const runAction = Effect.fnUntraced(
      function* (record: Record, run: Run, now: number, event?: AutomationEvent.Message) {
        const action = record.action
        if (action.type === "shell") return yield* runShell(record, run, action, now)
        const number = run.runCount + 1
        const dueAt = run.due ?? now
        const late = now - dueAt >= AutomationLifecycle.LATE_AFTER
        const id = `msg_${record.id}_${number}`
        type Completion = {
          readonly note: AutomationLifecycle.Note
          readonly state?: Schema.Json
          readonly failures?: "reset"
        }
        // Commit the action result and advance the cursor or timer together, only after any handoff is durable.
        const complete = Effect.fnUntraced(function* (result: Completion, done = false) {
          const ended = yield* Clock.currentTimeMillis
          yield* settle(record, run, {
            ...result,
            note: { ...result.note, lastOutcome: late ? "late" : "fired" },
            ended,
            updated: action.type === "code" ? ended : now,
            ran: now,
            done,
          })
        })

        const admit = (target: SessionSchema.Info, text: string, result: Completion, done = false) => {
          // A code action's unsuffixed ID identifies its tool calls, not its returned prompt.
          const messageID = SessionMessage.ID.make(action.type === "code" ? `${id}_send` : id)
          const trigger = run.trigger
          return sessions
            .synthetic({
              sessionID: target.id,
              id: messageID,
              text,
              description: AutomationEvent.description(record.name, trigger, event?.event.data),
              delivery: "steer",
              metadata: {
                source: "automation",
                automation: {
                  id: record.id,
                  name: record.name,
                  run: number,
                  dueAt,
                  late,
                  ...(trigger.type === "event"
                    ? { trigger: "event", server: trigger.server, event: trigger.event }
                    : { trigger: run.claim._tag === "Manual" ? "manual" : "schedule" }),
                },
              },
            })
            .pipe(
              // A pause or trigger edit must not interrupt an accepted handoff before its checkpoint.
              Effect.andThen(
                complete(
                  { ...result, note: { ...result.note, lastMessageID: messageID, lastDeliverySessionID: target.id } },
                  done,
                ),
              ),
              Effect.uninterruptible,
              // Check the handoff location before accepting a run, even when the code ran elsewhere.
              instances.provide(target),
            )
        }

        switch (action.type) {
          case "prompt": {
            const text = event ? AutomationEvent.prompt(action.prompt, event) : action.prompt
            // One oversized event is skipped, so the watch moves past it instead of stopping on it.
            if (event && Buffer.byteLength(text) > 32_768)
              return yield* settle(record, run, {
                ended: now,
                updated: now,
                note: { lastOutcome: "skipped", lastOutput: "Event prompt exceeds 32 KiB" },
              })
            const target = yield* promptTarget(record, run, action.to)
            // Only an unchanging timer prompt can be coalesced. Re-wake it in case the first wake was lost.
            const last = record.history.lastMessageID
            if (!event && action.to.session && last) {
              const coalesced = yield* db.transaction(() =>
                Effect.gen(function* () {
                  const row = yield* pending(last)
                  if (!row) return false
                  yield* SessionDoorbell.ring(db, target.id)
                  return true
                }),
              )
              if (coalesced) {
                if (!target.revert) yield* execution.poke(target.id)
                return yield* settle(record, run, {
                  ended: yield* Clock.currentTimeMillis,
                  updated: now,
                  note: {
                    lastOutcome: "skipped",
                    lastOutput: target.revert
                      ? "Session is reverted; previous prompt is still pending"
                      : "Previous prompt is still pending in the session inbox",
                  },
                })
              }
            }
            return yield* admit(target, text, { note: { lastOutput: deliverySummary(target.id, action.to.subagent) } })
          }

          case "code": {
            // The tools were authorized for the creating Session's agent and permissions, so a run needs that Session.
            const owner = record.sessionID === undefined ? undefined : yield* existing(record.sessionID)
            if (!owner)
              return yield* pauseWith(
                record.id,
                run.runCount,
                now,
                `The session that authorized this automation's tools no longer exists`,
              )
            if (owner.projectID !== record.projectID)
              return yield* pauseWith(
                record.id,
                run.runCount,
                now,
                "The session that authorized this automation's tools moved to another project",
              )
            // Tool and code runs need a local session, the same as creating an automation from one.
            if (owner.location.workspaceID !== undefined)
              return yield* pauseWith(
                record.id,
                run.runCount,
                now,
                "The session that authorized this automation's tools runs in a workspace environment",
              )
            const outcome = yield* running(
              record.id,
              AutomationCode.run(owner, action, {
                automationID: record.id,
                messageID: SessionMessage.ID.make(id),
                state: record.state,
                now,
                runs: record.history.runCount,
                ...(record.timeout !== undefined && { timeout: record.timeout }),
                ...(event && { event: AutomationEvent.input(event) }),
              }).pipe(inDirectory(record.directory)),
            )
            if (!outcome.ok && outcome.unavailable)
              return yield* settle(record, run, {
                ended: yield* Clock.currentTimeMillis,
                updated: now,
                note: { lastOutcome: "skipped", lastOutput: `skipped: ${outcome.error}` },
              })
            if (!outcome.ok) return yield* codeFailed(record, run, outcome)

            const result = {
              ...(outcome.state !== undefined && { state: outcome.state }),
              failures: "reset" as const,
              note: { lastOutput: outcome.output },
            }
            const send = outcome.send
            if (!send) return yield* complete(result, outcome.done)
            const sent = yield* promptTarget(record, run, send.to ?? { session: owner.id }).pipe(
              Effect.flatMap((target) =>
                admit(
                  target,
                  send.prompt,
                  {
                    ...result,
                    note: {
                      lastOutput: AutomationCode.handoffOutput(
                        deliverySummary(target.id, send.to?.subagent),
                        outcome.output,
                      ),
                    },
                  },
                  outcome.done,
                ),
              ),
              Effect.result,
            )
            if (Result.isFailure(sent)) {
              const error = sent.failure
              if (error instanceof InvalidError || error instanceof FileSystem.DirectoryNotFoundError)
                return yield* error
              return yield* codeFailed(record, run, { ok: false, output: outcome.output, error: error.message })
            }
            return
          }
          default:
            return absurd<void>(action)
        }
      },
      (effect, record, run, now, _event?: AutomationEvent.Message) =>
        effect.pipe(
          Effect.catchTag("Automation.InvalidError", (error) => pauseWith(record.id, run.runCount, now, error.reason)),
        ),
    )

    /** Runs one due automation after checking leadership, expiry and whether automations are enabled. */
    const runDue = Effect.fnUntraced(function* (record: Record, run: Run, now: number) {
      // Claimed for each run, not once per tick: the lease may have passed to another process since the tick began.
      if (!(yield* lease.claim(now))) return
      // A slot that only comes up late, after the automation expired (downtime, a retry), never runs.
      if (AutomationLifecycle.expire(record, now))
        return yield* apply(record.id, (current) => AutomationLifecycle.expire(current, now))
      if (!(yield* settings(record.directory)).enabled) {
        // Reading config boots the location, so check again in an hour rather than every tick. The row keeps its
        // due time, so once automations are enabled it catches up like any missed slot.
        yield* apply(record.id, (current) =>
          AutomationLifecycle.defer(current, run.runCount, now + DISABLED_RETRY, { lastOutcome: "disabled" }, now),
        )
        return
      }
      return yield* runAction(record, run, now)
    })

    const eligibleAt = (from: number) =>
      and(
        eq(AutomationTable.status, "active"),
        lte(AutomationTable.next_due_at, from),
        or(isNull(AutomationTable.retry_at), lte(AutomationTable.retry_at, from)),
      )

    const runScheduled = Effect.fnUntraced(function* (id: ID, from: number) {
      // A Run now that started first has the automation; its slot stays due for the next tick.
      if (manual.has(id)) return
      // Selection isn't admission: a timer queued behind slow actions can be paused, removed or rescheduled.
      const rows = yield* db
        .select()
        .from(AutomationTable)
        .where(and(eq(AutomationTable.id, id), eligibleAt(from)))
        .all()
        .pipe(Effect.orDie)
      const record = (yield* readable(rows))[0]
      const run = record && AutomationLifecycle.claim(record, AutomationLifecycle.ScheduledRun.make({ now: from }))
      if (!record || !run) return
      const now = yield* Clock.currentTimeMillis
      const due = runDue(record, run, now)
      // Prompt runs only enqueue, so `running` reflects code and shell runs only.
      yield* (record.action.type === "prompt" ? due : running(record.id, due)).pipe(
        Effect.catchCause((cause) => {
          if (Cause.hasInterruptsOnly(cause)) return Effect.interrupt
          const error = Cause.squash(cause)
          // The folder (e.g. a removed worktree) is gone; pause rather than retrying every 5 minutes.
          if (error instanceof FileSystem.DirectoryNotFoundError)
            return pauseWith(record.id, run.runCount, now, `Directory no longer exists: ${error.directory}`)
          // Back off rather than retrying a failing run on every tick.
          return Effect.logWarning("automation failed to run", { automationID: record.id, cause }).pipe(
            Effect.andThen(
              apply(record.id, (current) =>
                AutomationLifecycle.defer(
                  current,
                  run.runCount,
                  now + FAILED_RETRY,
                  { lastOutcome: "failed", lastOutput: error instanceof Error ? error.message : String(error) },
                  now,
                ),
              ),
            ),
          )
        }),
      )
    })

    /**
     * Starts each due automation that isn't already running here, without waiting for it. A run that never ends
     * holds only its own automation and one slot, so the rest keep their schedule.
     */
    const startDue = Effect.fnUntraced(function* (from: number) {
      const due = yield* db
        .select({ id: AutomationTable.id })
        .from(AutomationTable)
        .where(eligibleAt(from))
        .orderBy(asc(AutomationTable.next_due_at))
        .all()
        .pipe(Effect.orDie)
      const started: Array<Fiber.Fiber<void>> = []
      for (const { id } of due) {
        if (manual.has(id) || FiberMap.hasUnsafe(runs, id)) continue
        started.push(
          yield* FiberMap.run(
            runs,
            id,
            slots.withPermit(runScheduled(id, from)).pipe(
              // The next slot may be sooner than the loop's wait, which was set before this run moved it.
              Effect.ensuring(doorbell.open),
            ),
            { onlyIfMissing: true },
          ),
        )
      }
      return started
    }, Effect.withSpan("Automation.tick"))

    // A run interrupted by remove, or by losing leadership, just didn't happen.
    const tick = Clock.currentTimeMillis.pipe(
      Effect.flatMap(startDue),
      Effect.flatMap((started) =>
        Effect.forEach(
          started,
          (fiber) =>
            Fiber.join(fiber).pipe(
              Effect.catchCause((cause) => (Cause.hasInterruptsOnly(cause) ? Effect.void : Effect.failCause(cause))),
            ),
          { discard: true },
        ),
      ),
    )

    // Rows due by `from` that could not run (a failed prompt, a retry_at not yet reached) are rechecked after at most
    // MAX_SLEEP, not in a spin.
    const nextWake = Effect.fnUntraced(function* (from: number) {
      const row = yield* db
        .select({ at: min(AutomationTable.next_due_at) })
        .from(AutomationTable)
        .where(and(eq(AutomationTable.status, "active"), gt(AutomationTable.next_due_at, from)))
        .get()
        .pipe(Effect.orDie)
      if (row?.at == null) return MAX_SLEEP
      return Math.max(0, Math.min(MAX_SLEEP, row.at - (yield* Clock.currentTimeMillis)))
    })

    // A crash between admission and a Session claiming the work can lose the wake. Admission rang the durable doorbell,
    // so a poke hears it, and a user stop that silenced it since stays silent. Each automation records only its
    // last admission, not earlier pending children. Inbox IDs and metadata supplied by callers are not run receipts.
    const rewake = db
      .selectDistinct({ sessionID: SessionInboxTable.session_id })
      .from(AutomationTable)
      .innerJoin(SessionInboxTable, eq(SessionInboxTable.id, AutomationTable.last_message_id))
      .innerJoin(SessionTable, eq(SessionTable.id, SessionInboxTable.session_id))
      .where(and(isNull(SessionTable.revert), isNull(SessionTable.time_suspended)))
      .all()
      .pipe(
        Effect.orDie,
        Effect.flatMap((rows) => Effect.forEach(rows, (row) => execution.poke(row.sessionID), { discard: true })),
      )

    // Only an active timer has a due time.
    const hasActiveTimers = db
      .select({ id: AutomationTable.id })
      .from(AutomationTable)
      .where(and(eq(AutomationTable.status, "active"), isNotNull(AutomationTable.next_due_at)))
      .limit(1)
      .get()
      .pipe(
        Effect.orDie,
        Effect.map((row) => row !== undefined),
      )

    // A process whose config turns automations off for every active directory never takes the lease, so another
    // process sharing the database can run them. A missing directory counts as enabled: the leader pauses it.
    const hasEnabledRows = Effect.gen(function* () {
      const rows = yield* db
        .selectDistinct({ directory: AutomationTable.directory })
        .from(AutomationTable)
        .where(eq(AutomationTable.status, "active"))
        .all()
        .pipe(Effect.orDie)
      for (const row of rows) {
        if (yield* visible(row.directory)) return true
      }
      return false
    })

    // A run still in flight keeps leadership after its automation is paused, so what it did is still recorded.
    const hasWork = FiberMap.size(runs).pipe(
      Effect.flatMap((inflight) => (inflight > 0 ? Effect.succeed(true) : hasEnabledRows)),
    )

    const ownerID = randomUUID()
    // Claim once on startup even with nothing active: a finished automation may have left a prompt pending.
    let leadership: "unchecked" | "leader" | "follower" = "unchecked"

    const lease = yield* LeaderLease.make({ key: LEADER_KEY, owner: ownerID, ttl: LEADER_TTL })

    const demote = Effect.gen(function* () {
      yield* FiberMap.clear(watches)
      yield* FiberMap.clear(runs)
      yield* FiberHandle.clear(beat)
      leadership = "follower"
    })

    const releaseLeader = demote.pipe(Effect.andThen(lease.release))

    const heartbeat = Clock.currentTimeMillis.pipe(
      Effect.flatMap(lease.claim),
      Effect.ignore,
      Effect.schedule(spaced(LEADER_TTL / 3)),
    )

    // Re-check the original placement and the resource-specific grant before opening a stream or running an action.
    const checkWatch = Effect.fnUntraced(function* (record: Record, server: string) {
      const owner = record.sessionID === undefined ? undefined : yield* existing(record.sessionID)
      if (
        !owner ||
        owner.projectID !== record.projectID ||
        owner.location.directory !== record.directory ||
        owner.location.workspaceID !== undefined
      )
        return yield* new InvalidError({
          reason: "The session that authorized this watch moved or was deleted",
        })
      const authorized = record.schedule._tag === "Watch" ? record.schedule.agent : undefined
      const action = "opencode_watch_mcp_event"
      yield* Effect.gen(function* () {
        yield* Plugin.awaitActivation
        const agents = yield* Agent.Service
        const agent = yield* agents.select(owner.agent)
        if (!agent.info || agent.id !== authorized)
          return yield* new InvalidError({
            reason: "The session agent that authorized this watch changed",
          })
        const permission = yield* Permission.Service
        yield* permission
          .assert({
            action,
            resources: [server],
            sessionID: owner.id,
            agent: agent.id,
          })
          .pipe(Effect.provideService(Permission.Unattended, [{ action, resource: server, effect: "allow" }]))
      }).pipe(inDirectory(record.directory))
    })

    // Like a timer, a watch where automations are off stays active and is checked again later. It starts from now
    // when it reopens, so nothing that happened while it was off runs.
    const disableWatch = (record: Record, now: number) =>
      apply(record.id, (current) =>
        AutomationLifecycle.defer(
          current,
          record.history.runCount,
          now + DISABLED_RETRY,
          { lastOutcome: "disabled" },
          now,
        ),
      )

    const expireWatch = (id: ID, now: number) => apply(id, (current) => AutomationLifecycle.expire(current, now))

    // A run cut short by an edit that replaced its trigger is recorded; pause and delete stop it without a record.
    const interrupted = (record: Record, run: Run) =>
      Effect.gen(function* () {
        const now = yield* Clock.currentTimeMillis
        yield* apply(record.id, (current) =>
          isDeepStrictEqual(current.schedule.trigger, run.trigger)
            ? undefined
            : // An edit isn't a failure, so it neither backs off nor counts toward failures.
              AutomationLifecycle.note(
                current,
                run.runCount,
                { lastOutcome: "skipped", lastOutput: "Interrupted by trigger update" },
                now,
              ),
        )
      }).pipe(Effect.ignore)

    const watch = Effect.fnUntraced(function* (id: ID, expires: number | null) {
      // Expiry stops admission, but cannot cut a delivery between its inbox write and cursor commit.
      const delivery = yield* Semaphore.make(1)
      const open = Effect.gen(function* () {
        const record = yield* find(id)
        const schedule = record.schedule
        if (schedule._tag !== "Watch" || schedule.lifecycle._tag !== "Active") return Stream.empty
        const trigger = schedule.trigger
        const now = yield* Clock.currentTimeMillis
        if (record.expiresAt !== undefined && now >= record.expiresAt)
          return Stream.fromEffectDrain(expireWatch(id, now))
        if (!(yield* settings(record.directory)).enabled) return Stream.fromEffectDrain(disableWatch(record, now))
        yield* checkWatch(record, trigger.server)
        const stream = yield* AutomationEvent.follow(trigger, { cursor: schedule.lifecycle.cursor, seen: [] }).pipe(
          inDirectory(record.directory),
        )
        return stream.pipe(
          Stream.takeWhileEffect(
            Effect.fnUntraced(function* (update) {
              if (update.type === "pending") return true
              const current = yield* find(id)
              const at = yield* Clock.currentTimeMillis
              const run = AutomationLifecycle.claim(
                current,
                AutomationLifecycle.EventRun.make({ cursor: update.position.cursor }),
              )
              if (!run || !(yield* lease.claim(at))) return false
              if (current.expiresAt !== undefined && at >= current.expiresAt) {
                yield* expireWatch(id, at)
                return false
              }
              if (!(yield* settings(current.directory)).enabled) {
                yield* disableWatch(current, at)
                return false
              }
              yield* checkWatch(current, trigger.server)
              if (update.type === "position") {
                yield* settle(current, run, { ended: at })
                return true
              }
              yield* runAction(current, run, at, update).pipe(
                Effect.catchIf(
                  (error) => !(error instanceof FileSystem.DirectoryNotFoundError),
                  (error) =>
                    settle(current, run, {
                      ended: at,
                      updated: at,
                      note: { lastOutcome: "failed", lastOutput: AutomationCode.boundedOutput(error.message) },
                    }),
                ),
                Effect.onInterrupt(() => interrupted(current, run)),
              )
              return (yield* find(id)).schedule.lifecycle._tag === "Active"
            }, delivery.withPermit),
          ),
        )
      }).pipe(Stream.unwrap, Stream.runDrain)
      const deadline = yield* SubscriptionRef.make(expires)
      deadlines.set(id, deadline)
      // The deadline may be stale (another process changed the expiry), so the row decides; otherwise wait for its expiry.
      const expire = Effect.gen(function* () {
        const record = yield* find(id)
        const now = yield* Clock.currentTimeMillis
        if (record.expiresAt !== undefined && now >= record.expiresAt) {
          yield* expireWatch(id, now)
          return true
        }
        yield* SubscriptionRef.set(deadline, record.expiresAt ?? null)
        return false
      })
      const run = Effect.raceFirst(
        open,
        SubscriptionRef.changes(deadline).pipe(
          Stream.switchMap((at) =>
            at === null
              ? Stream.never
              : Stream.fromEffect(
                  Clock.currentTimeMillis.pipe(Effect.flatMap((now) => Effect.sleep(Math.max(0, at - now)))),
                ),
          ),
          Stream.mapEffect(() => delivery.withPermit(expire)),
          Stream.takeUntil((expired) => expired),
          Stream.runDrain,
        ),
      )
      yield* run.pipe(
        Effect.catchCause((cause) =>
          Cause.hasInterruptsOnly(cause)
            ? Effect.interrupt
            : Effect.gen(function* () {
                const reason = Cause.squash(cause)
                const record = yield* find(id)
                if (record.schedule.lifecycle._tag === "Active")
                  yield* pauseWith(
                    id,
                    record.history.runCount,
                    yield* Clock.currentTimeMillis,
                    (reason instanceof Error ? reason.message : String(reason)).slice(0, 1024),
                  )
              }),
        ),
        Effect.catchTag("Automation.NotFoundError", () => Effect.void),
        Effect.ensuring(
          Effect.sync(() => {
            if (deadlines.get(id) === deadline) deadlines.delete(id)
          }),
        ),
      )
    })

    // The lease/doorbell loop also sees changes from other processes. It never polls a producer for events.
    const reconcileWatches = Effect.fnUntraced(function* (now: number) {
      const rows = yield* db
        .select()
        .from(AutomationTable)
        .where(
          and(
            eq(AutomationTable.status, "active"),
            or(isNull(AutomationTable.retry_at), lte(AutomationTable.retry_at, now)),
          ),
        )
        .all()
        .pipe(Effect.orDie)
      const active = (yield* readable(rows)).filter((record) => record.schedule._tag === "Watch")
      const ids = new Set(active.map((record) => record.id))
      for (const [id] of Array.from(watches)) if (!ids.has(id)) yield* FiberMap.remove(watches, id)
      for (const record of active) {
        // An open watch whose directory turned automations off closes now, not on its next event. Its directory is
        // already loaded, so reading its config is cheap.
        if (yield* FiberMap.has(watches, record.id)) {
          // A missing directory is left to the watch, which pauses on it.
          const enabled = yield* settings(record.directory).pipe(
            Effect.map((config) => config.enabled),
            Effect.catchTag("FileSystem.DirectoryNotFoundError", () => Effect.succeed(true)),
          )
          if (enabled) continue
          yield* FiberMap.remove(watches, record.id)
          yield* disableWatch(record, now)
          continue
        }
        yield* FiberMap.run(watches, record.id, watch(record.id, record.expiresAt ?? null), { onlyIfMissing: true })
      }
      return active.length
    })

    /** Sleeps until the doorbell rings (an automation was created or resumed) or MAX_SLEEP passes. */
    const idle = doorbell.await.pipe(Effect.timeoutOption(MAX_SLEEP))

    const loop = Effect.gen(function* () {
      yield* doorbell.close
      const active = yield* hasWork
      if (!active && leadership !== "unchecked") {
        if (leadership === "leader") yield* releaseLeader
        return yield* idle
      }
      const now = yield* Clock.currentTimeMillis
      if (!(yield* lease.claim(now))) {
        yield* demote
        return yield* idle
      }
      if (leadership !== "leader") {
        leadership = "leader"
        // Renewed for as long as this process leads, so a long run can't let the lease lapse mid-run.
        yield* FiberHandle.run(beat, heartbeat, { onlyIfMissing: true })
        yield* rewake.pipe(Effect.catchCause((cause) => Effect.logError("automation rewake failed", { cause })))
      }
      if (!active) {
        yield* releaseLeader
        return yield* idle
      }
      // No timer tick or next-slot query for event-only databases; timer-only databases need no extra probe.
      if ((yield* reconcileWatches(now)) > 0 && !(yield* hasActiveTimers)) return yield* idle
      yield* startDue(now).pipe(Effect.catchCause((cause) => Effect.logError("automation tick failed", { cause })))
      if (!(yield* hasWork)) {
        yield* releaseLeader
        return yield* idle
      }
      const wait = yield* nextWake(now)
      if (wait > 0) yield* doorbell.await.pipe(Effect.timeoutOption(wait))
    })

    // A storage failure (a full disk, a lock held past busy_timeout) dies inside the loop's own queries. Log it and try
    // again after MAX_SLEEP instead of ending the scheduler for the life of the process. A failure that races shutdown
    // carries an interrupt too, and still stops the loop.
    const run = Effect.forever(
      loop.pipe(
        Effect.catchCauseIf(
          (cause) => !Cause.hasInterrupts(cause),
          (cause) =>
            Effect.logError("automation scheduler failed", { cause }).pipe(Effect.andThen(Effect.sleep(MAX_SLEEP))),
        ),
      ),
    ).pipe(Effect.ensuring(releaseLeader))

    const resolveZone = (tz: string | undefined) => {
      if (tz === undefined) return Effect.succeed(DateTime.zoneMakeLocal())
      return Option.match(DateTime.zoneMakeNamed(tz), {
        onNone: () => Effect.fail(new InvalidError({ reason: `Unknown time zone: ${tz}` })),
        onSome: Effect.succeed,
      })
    }

    /** The timer trigger as stored, with a relative `at` fixed to an instant, and its first due time. */
    const firstDue = Effect.fnUntraced(function* (
      trigger: AutomationLifecycle.TimerTrigger,
      action: AutomationLegacy.ActionInput,
      zone: DateTime.TimeZone,
      now: number,
    ) {
      switch (trigger.type) {
        case "at": {
          const at = parseTime(trigger.at, zone, now)
          if (Option.isNone(at)) return yield* new InvalidError({ reason: invalidTime(trigger.at) })
          if (at.value <= now) return yield* new InvalidError({ reason: `Time is in the past: ${trigger.at}` })
          const stored = RELATIVE.test(trigger.at.trim())
            ? { ...trigger, at: new Date(at.value).toISOString() }
            : trigger
          return AutomationLifecycle.TimerPlan.make({ trigger: stored, firstDue: at.value })
        }
        case "every": {
          const every = yield* duration(trigger.every)
          const code = action.type === "code"
          if (every < (code ? MIN_CODE_INTERVAL : MIN_PROMPT_INTERVAL)) {
            return yield* new InvalidError({
              reason: code ? "every must be at least 15 seconds" : "every must be at least 1 minute",
            })
          }
          if (Option.isNone(DateTime.make(now + every)))
            return yield* new InvalidError({ reason: `Invalid duration: ${trigger.every}` })
          return AutomationLifecycle.TimerPlan.make({ trigger, firstDue: now + every })
        }
        case "cron": {
          const cron = Cron.parse(trigger.cron, zone)
          if (Result.isFailure(cron)) return yield* new InvalidError({ reason: cron.failure.message })
          if (cron.success.seconds.size !== 1)
            return yield* new InvalidError({ reason: "cron must run at most once a minute" })
          const next = AutomationLifecycle.nextCron(cron.success, now)
          if (next === undefined) return yield* new InvalidError({ reason: `cron never runs: ${trigger.cron}` })
          return AutomationLifecycle.TimerPlan.make({ trigger, firstDue: next })
        }
        default:
          return absurd<AutomationLifecycle.Plan>(trigger)
      }
    })

    /** Resolves an action to its stored form, validating and authorizing it unless `retained` is unchanged. */
    const resolveAction = Effect.fnUntraced(function* (
      input: PrepareInput,
      owner: SessionSchema.Info | undefined,
      trigger: AutomationLegacy.Trigger,
      directory: string,
      projectID: ProjectID,
      invocation?: Invocation,
      retained?: AutomationLegacy.Action,
    ) {
      const action = retained ?? input.action
      switch (action.type) {
        case "prompt": {
          const to = defaultTarget(action.to, owner)
          if (to === undefined)
            return yield* new InvalidError({ reason: "A prompt action needs `to` when there is no session" })
          // Another project's Session is out of reach, as it is for the automation tools.
          if (to.session !== undefined && (yield* sessions.get(to.session)).projectID !== projectID)
            return yield* new InvalidError({ reason: `Session ${to.session} is in another project` })
          if (to.subagent !== undefined) {
            // The child of each run hangs off the creating Session.
            if (owner === undefined)
              return yield* new InvalidError({ reason: "A prompt to a subagent needs a session to be its parent" })
            yield* subagent(owner, to.subagent, invocation, to.model, retained === undefined)
          }
          return { type: "prompt" as const, prompt: action.prompt, to }
        }
        case "shell": {
          if (!owner) return yield* new InvalidError({ reason: "A shell action needs a session" })
          if (retained === undefined) {
            yield* AutomationShell.authorize(owner, input.name, trigger, action, invocation).pipe(
              instances.provide(owner),
              Effect.mapError((error) => (typeof error === "string" ? new InvalidError({ reason: error }) : error)),
            )
          }
          return action
        }
        case "code": {
          // Tool permissions are asked in, and checked against, the creating Session.
          if (owner === undefined) return yield* new InvalidError({ reason: "A code action needs a session" })
          if (retained !== undefined) return action
          const code = { type: "code" as const, code: action.code, args: action.args }
          yield* AutomationCode.authorize(owner, input.name, trigger, code, invocation).pipe(
            inDirectory(directory),
            Effect.mapError((error) => (typeof error === "string" ? new InvalidError({ reason: error }) : error)),
          )
          return code
        }
        default:
          return absurd<AutomationLegacy.Action>(action)
      }
    })

    /** Runs a Run now unless this process is already running the automation. */
    const exclusive = <A, E, R>(effect: Effect.Effect<A, E | InvalidError, R>, id: ID) =>
      Effect.acquireUseRelease(
        Effect.suspend(() => {
          if (manual.has(id) || FiberMap.hasUnsafe(runs, id) || inflight.has(id))
            return Effect.fail(new InvalidError({ reason: "The automation is already running" }))
          manual.add(id)
          return Effect.void
        }),
        () => effect,
        // A scheduled slot skipped meanwhile is still due.
        () => Effect.sync(() => manual.delete(id)).pipe(Effect.andThen(doorbell.open)),
      )

    const assertAuthor = Effect.fnUntraced(function* (
      owner: SessionSchema.Info,
      invocation: Invocation,
      reason: string,
    ) {
      yield* Plugin.awaitActivation
      const agents = yield* Agent.Service
      const agent = yield* agents.select(owner.agent)
      if (!matchesAuthor(owner, agent.info, invocation)) return yield* new InvalidError({ reason })
    })

    /**
     * Validates an automation's definition and authorizes it when it changed as create runs it. An update passes its
     * `previous` record, whose directory, project and, while the trigger and action are unchanged, zone and approval
     * it keeps. The schedule is left to AutomationLifecycle, which applies the definition to the automation as it is
     * when it's written.
     */
    const prepare = Effect.fnUntraced(function* (input: PrepareInput, invocation?: Invocation, previous?: Record) {
      const owner = input.sessionID === undefined ? undefined : yield* sessions.get(input.sessionID)
      // Every action type outlives its creating session and runs against this server, so a session
      // confined to a workspace environment may not create one.
      if (owner?.location.workspaceID !== undefined)
        return yield* new InvalidError({
          reason: "Create or update an automation from a local session, not one in a workspace environment",
        })
      const directory = previous?.directory ?? owner?.location.directory ?? input.directory ?? os.homedir()
      if (!path.isAbsolute(directory))
        return yield* new InvalidError({ reason: `Directory must be an absolute path: ${directory}` })
      const missingDirectory = () => Effect.fail(new InvalidError({ reason: `Directory does not exist: ${directory}` }))
      const kept = previous !== undefined && sameTrigger(input.trigger, previous.schedule.trigger)
      const trigger = kept ? previous.schedule.trigger : input.trigger
      const unchanged = kept && sameAction(input.action, previous.action, owner)
      // A paused automation whose folder is gone stays editable for metadata-only changes, matching `visible`.
      // Changing its trigger or action, or editing an active or finished one, still requires the folder.
      const allowMissing = unchanged && previous.schedule.lifecycle._tag === "Paused"
      const config =
        allowMissing && host.available && !(yield* fs.isDir(directory))
          ? { enabled: true, timezone: undefined }
          : yield* settings(directory).pipe(
              Effect.catchTag("FileSystem.DirectoryNotFoundError", () =>
                allowMissing ? Effect.succeed({ enabled: true, timezone: undefined }) : missingDirectory(),
              ),
            )
      if (!config.enabled) return yield* new DisabledError()
      // A kept approval still requires a tool call to come from the session's current agent. Subagent prompts check
      // this in `subagent`; session prompts never did.
      if (unchanged && owner && invocation && (trigger.type === "event" || previous.action.type !== "prompt"))
        yield* assertAuthor(
          owner,
          invocation,
          `Use the session's current agent for the ${trigger.type === "event" ? "watch" : "automation"}`,
        ).pipe(instances.provide(owner), Effect.catchTag("FileSystem.DirectoryNotFoundError", missingDirectory))
      const zone = yield* resolveZone(
        kept ? previous.tz : ((trigger.type === "event" ? undefined : trigger.tz) ?? config.timezone),
      )
      const authorizeWatch = Effect.fnUntraced(function* (trigger: Extract<AutomationLegacy.Trigger, { type: "event" }>) {
        if (!owner || !invocation)
          return yield* new InvalidError({
            reason: "Create or update an event automation from a tool call in a local session",
          })
        yield* Effect.gen(function* () {
          const agents = yield* Agent.Service
          const agent = yield* agents.select(owner.agent)
          if (!matchesAuthor(owner, agent.info, invocation))
            return yield* new InvalidError({
              reason: "Use the session's current agent for the watch",
            })
          const permission = yield* Permission.Service
          yield* permission.assert({
            ...invocation,
            action: "opencode_watch_mcp_event",
            resources: [trigger.server],
            metadata: { automation: input.name, trigger },
          })
          yield* AutomationEvent.check(trigger).pipe(
            Effect.mapError((error) => new InvalidError({ reason: error.message })),
          )
        }).pipe(inDirectory(directory), Effect.catchTag("FileSystem.DirectoryNotFoundError", missingDirectory))
        return AutomationLifecycle.WatchPlan.make({ trigger, agent: invocation.agent })
      })
      const plan =
        trigger.type === "event"
          ? unchanged && previous.schedule._tag === "Watch"
            ? AutomationLifecycle.WatchPlan.make({ trigger, agent: previous.schedule.agent })
            : yield* authorizeWatch(trigger)
          : // A kept `at` may already be past, so only an interval or cron is checked again.
            kept && previous.schedule._tag === "Timer" && previous.schedule.trigger.type === "at"
            ? AutomationLifecycle.TimerPlan.make({ trigger: previous.schedule.trigger })
            : yield* firstDue(trigger, input.action, zone, yield* Clock.currentTimeMillis)
      const now = yield* Clock.currentTimeMillis
      // An update leaves out what it keeps and passes false for what it removes.
      const expires = input.expires
      const expiresAt =
        expires === undefined
          ? previous?.expiresAt
          : expires === false
            ? undefined
            : yield* Option.match(parseTime(expires, zone, now), {
                onNone: () => Effect.fail(new InvalidError({ reason: invalidTime(expires) })),
                onSome: Effect.succeed,
              })
      if (AutomationLifecycle.expiresFirst(previous, { plan, expiresAt, expires }, now))
        return yield* new InvalidError({
          reason: "The automation expires before it first runs",
        })
      const timeout =
        input.timeout === undefined
          ? previous?.timeout
          : input.timeout === false && previous !== undefined
            ? undefined
            : input.timeout
      if (timeout !== undefined) {
        if (input.action.type === "prompt")
          return yield* new InvalidError({
            reason:
              input.timeout === undefined && previous !== undefined
                ? "timeout is only allowed for code and shell actions; pass timeout: false when switching to prompt"
                : "timeout is only allowed for code and shell actions",
          })
        if (typeof timeout !== "string" || Option.isNone(Option.filter(durationMillis(timeout), (value) => value > 0)))
          return yield* new InvalidError({
            reason: `Invalid timeout: ${timeout}. Use a positive duration like "10 minutes", or omit for no limit.`,
          })
      }
      const projectID =
        previous?.projectID ?? owner?.projectID ?? (yield* projects.resolve(AbsolutePath.make(directory))).id
      const action = yield* resolveAction(
        input,
        owner,
        plan.trigger,
        directory,
        projectID,
        invocation,
        unchanged ? previous.action : undefined,
      ).pipe(Effect.catchTag("FileSystem.DirectoryNotFoundError", missingDirectory))
      const sessionID = previous?.sessionID ?? owner?.id
      const definition: AutomationLifecycle.Definition = {
        ...(sessionID !== undefined && { sessionID }),
        name: input.name,
        tz: DateTime.zoneToString(zone),
        action,
        ...(timeout !== undefined && { timeout }),
        ...(expiresAt !== undefined && { expiresAt }),
        plan,
      }
      return { projectID, directory, definition, now }
    })

    const visibilityCache = () => {
      const checked = new Map<string, boolean>()
      return (dir: string, workspaceID?: Location.Ref["workspaceID"]) => {
        const ref = LocationServiceMap.canonical({ directory: AbsolutePath.make(dir), workspaceID })
        const key = LocationServiceMap.key(ref)
        const cached = checked.get(key)
        if (cached !== undefined) return Effect.succeed(cached)
        return visible(ref.directory, ref.workspaceID).pipe(
          Effect.tap((value) => Effect.sync(() => void checked.set(key, value))),
        )
      }
    }

    const createRecord = Effect.fnUntraced(function* (input: AutomationLegacy.CreateInput, invocation?: Invocation) {
      const prepared = yield* prepare(input, invocation)
      const record = AutomationLifecycle.create(
        {
          ...prepared.definition,
          id: ID.create(),
          projectID: prepared.projectID,
          directory: prepared.directory,
          state: input.state ?? null,
        },
        prepared.now,
      )
      yield* db.insert(AutomationTable).values(AutomationLifecycle.encode(record)).run().pipe(Effect.orDie)
      yield* doorbell.open
      return record
    })

    const applyUpdate = Effect.fnUntraced(function* (
      record: Record,
      input: AutomationLegacy.Update,
      invocation?: Invocation,
    ) {
      if (
        input.name === undefined &&
        input.trigger === undefined &&
        input.action === undefined &&
        input.expires === undefined &&
        input.timeout === undefined &&
        input.state === undefined
      )
        return record
      const owner = record.sessionID === undefined ? undefined : yield* existing(record.sessionID)
      const trigger = input.trigger ?? record.schedule.trigger
      const action = input.action ?? record.action
      // What create approves in the creating session is approved there again, so only that session can change it.
      if (
        owner &&
        invocation &&
        invocation.sessionID !== owner.id &&
        (trigger.type === "event" || action.type !== "prompt" || action.to?.subagent !== undefined)
      )
        return yield* new InvalidError({
          reason: `Update this automation from its owning session (${owner.id}) to approve the action or trigger`,
        })
      const prepared = yield* prepare(
        {
          sessionID: owner?.id,
          name: input.name ?? record.name,
          trigger,
          action,
          expires: input.expires,
          timeout: input.timeout,
        },
        invocation,
        record,
      )
      // prepare may have waited on a permission ask while a run settled or another edit landed, so merge only the
      // supplied fields onto the current row and reject if an authorized field changed underneath it.
      yield* transition<ConflictError | InvalidError>(record.id, (current) => {
        if (
          !isDeepStrictEqual(current.schedule.trigger, record.schedule.trigger) ||
          !isDeepStrictEqual(current.action, record.action)
        )
          return Effect.fail(
            new ConflictError({ reason: "The automation's trigger or action changed concurrently; retry the update" }),
          )
        const timeout = input.timeout === undefined ? current.timeout : prepared.definition.timeout
        if (timeout !== undefined && prepared.definition.action.type === "prompt")
          return Effect.fail(
            new InvalidError({
              reason:
                "timeout is only allowed for code and shell actions; pass timeout: false when switching to prompt",
            }),
          )
        const expiresAt = input.expires === undefined ? current.expiresAt : prepared.definition.expiresAt
        const change = {
          ...(current.sessionID !== undefined && { sessionID: current.sessionID }),
          name: input.name ?? current.name,
          tz: input.trigger === undefined ? current.tz : prepared.definition.tz,
          action: prepared.definition.action,
          ...(timeout !== undefined && { timeout }),
          ...(expiresAt !== undefined && { expiresAt }),
          plan: prepared.definition.plan,
          expires: input.expires,
          state: input.state,
        }
        if (AutomationLifecycle.expiresFirst(current, change, prepared.now))
          return Effect.fail(new InvalidError({ reason: "The automation expires before it first runs" }))
        return Effect.succeed(AutomationLifecycle.edit(current, change, prepared.now))
      })
      // The new row is written before the old watch closes, so the loop reopens it on the new trigger. An open watch
      // on the same trigger only moves its expiry.
      if (!isDeepStrictEqual(record.schedule.trigger, prepared.definition.plan.trigger))
        yield* FiberMap.remove(watches, record.id)
      const deadline = deadlines.get(record.id)
      if (deadline && input.expires !== undefined)
        yield* SubscriptionRef.set(deadline, prepared.definition.expiresAt ?? null)
      yield* doorbell.open
      return yield* find(record.id)
    })

    const runNowRecord = Effect.fnUntraced(function* (id: ID) {
      const record = yield* findVisible(id)
      if (record.schedule.lifecycle._tag !== "Active")
        return yield* new InvalidError({ reason: "Resume the automation before running it" })
      const run = AutomationLifecycle.claim(record, AutomationLifecycle.ManualRun.make({}))
      // An event watch's action expects the event that triggered it.
      if (!run) return yield* new InvalidError({ reason: "An event automation runs only when its event arrives" })
      if (!host.available || (yield* fs.isDir(record.directory))) {
        const enabled = yield* settings(record.directory).pipe(
          Effect.map((value) => value.enabled),
          Effect.catchTag("FileSystem.DirectoryNotFoundError", () => Effect.succeed(true)),
        )
        if (!enabled) return yield* new DisabledError()
      }
      const now = yield* Clock.currentTimeMillis
      yield* runAction(record, run, now).pipe(
        Effect.catchCause((cause) => {
          if (Cause.hasInterruptsOnly(cause)) return Effect.interrupt
          const error = Cause.squash(cause)
          if (error instanceof FileSystem.DirectoryNotFoundError)
            return pauseWith(id, run.runCount, now, `Directory no longer exists: ${error.directory}`)
          return apply(id, (current) =>
            current.schedule.lifecycle._tag === "Active"
              ? AutomationLifecycle.note(
                  current,
                  run.runCount,
                  {
                    lastOutcome: "failed",
                    lastOutput: AutomationCode.boundedOutput(error instanceof Error ? error.message : String(error)),
                  },
                  now,
                )
              : undefined,
          )
        }),
      )
      return yield* find(id)
    }, exclusive)

    const remove = Effect.fn("Automation.remove")(function* (id: ID) {
      yield* findVisibleRow(id)
      yield* db.delete(AutomationTable).where(eq(AutomationTable.id, id)).run().pipe(Effect.orDie)
      yield* FiberMap.remove(watches, id)
      // Frees the slot of a run that never ends.
      yield* FiberMap.remove(runs, id)
    })

    const stable: StableInterface = {
      create: Effect.fn("Automation.stable.create")(function* (input) {
        const mapped = yield* toLegacyAction(input.action)
        const record = yield* createRecord({
          sessionID: input.sessionID,
          name: input.name,
          trigger: toLegacyTrigger(input.trigger),
          action: mapped.action,
          ...(input.expires !== undefined && { expires: DateTime.formatIso(input.expires) }),
          ...(mapped.timeout !== undefined && { timeout: mapped.timeout }),
          ...(mapped.state !== undefined && { state: mapped.state }),
        })
        return stableInfo(record)
      }),
      update: Effect.fn("Automation.stable.update")(function* (id, input) {
        const record = yield* findVisible(id)
        if (input.action !== undefined && input.action.type !== record.action.type)
          return yield* new ConflictError({
            reason: `Cannot change automation action from ${record.action.type} to ${input.action.type}; remove and recreate it instead`,
          })
        if (record.schedule._tag === "Watch" && input.trigger !== undefined)
          return yield* new InvalidError({
            reason: "Create or update an event automation from a tool call in a local session",
          })
        const trigger =
          input.trigger === undefined || sameStableTrigger(input.trigger, record)
            ? undefined
            : toLegacyTrigger(input.trigger)
        const expires =
          input.expires === undefined ? undefined : input.expires === null ? false : DateTime.formatIso(input.expires)
        const patch = input.action
        const prev = record.action
        const action: AutomationLegacy.ActionInput | undefined =
          patch?.type === "prompt" && prev.type === "prompt" && (patch.prompt !== undefined || patch.to !== undefined)
            ? {
                type: "prompt",
                prompt: patch.prompt ?? prev.prompt,
                to: patch.to === undefined ? prev.to : yield* toLegacyTarget(patch.to),
              }
            : patch?.type === "code" && prev.type === "code" && (patch.code !== undefined || patch.args !== undefined)
              ? {
                  type: "code",
                  code: patch.code ?? prev.code,
                  ...((patch.args === undefined ? prev.args : patch.args === null ? undefined : patch.args) !==
                    undefined && {
                    args: patch.args === undefined ? prev.args : patch.args === null ? undefined : patch.args,
                  }),
                }
              : patch?.type === "shell" && patch.command !== undefined
                ? { type: "shell", command: patch.command }
                : undefined
        const timeout =
          (patch?.type === "code" || patch?.type === "shell") && patch.timeout !== undefined
            ? patch.timeout === null
              ? false
              : formatDuration(patch.timeout)
            : undefined
        const state = patch?.type === "code" ? patch.state : undefined
        const updated = yield* applyUpdate(record, {
          name: input.name,
          trigger,
          action,
          expires,
          timeout,
          state,
        })
        return stableInfo(updated)
      }),
      list: Effect.fn("Automation.stable.list")(function* (input) {
        if (
          input?.limit !== undefined &&
          (!Number.isInteger(input.limit) || input.limit < 1 || input.limit > MAX_LIST_LIMIT)
        )
          return yield* new InvalidError({ reason: `limit must be an integer between 1 and ${MAX_LIST_LIMIT}` })
        const limit = input?.limit ?? DEFAULT_LIST_LIMIT
        const anchor =
          input?.cursor === undefined
            ? undefined
            : yield* ListCursor.parse(input.cursor).pipe(
                Effect.mapError(() => new InvalidCursorError({ reason: "Invalid cursor" })),
              )
        const projectID = anchor ? anchor.projectID : input?.projectID
        const sessionID = anchor ? anchor.sessionID : input?.sessionID
        const status = anchor ? anchor.status : input?.status
        const checkVisible = visibilityCache()
        if (sessionID !== undefined) {
          const session = yield* sessions.get(sessionID)
          if (!(yield* checkVisible(session.location.directory, session.location.workspaceID)))
            return yield* new DisabledError()
        }
        // Snapshot `inflight` before reading SQLite and awaiting `visible` (which may stat the host
        // filesystem): `inflight` clears only after `settle` commits, preventing a torn snapshot.
        const active = new Set(inflight.keys())
        const rows = yield* db
          .select()
          .from(AutomationTable)
          .where(
            and(
              sessionID === undefined ? undefined : eq(AutomationTable.session_id, sessionID),
              projectID === undefined ? undefined : eq(AutomationTable.project_id, projectID),
              status === undefined ? undefined : eq(AutomationTable.status, status),
              anchor === undefined
                ? undefined
                : or(
                    gt(AutomationTable.time_created, anchor.created),
                    and(eq(AutomationTable.time_created, anchor.created), gt(AutomationTable.id, anchor.id)),
                  ),
            ),
          )
          .orderBy(asc(AutomationTable.time_created), asc(AutomationTable.id))
          .all()
          .pipe(Effect.orDie)
        // Filter disabled and unreadable rows before counting toward `limit`.
        const collected: Record[] = []
        for (const row of rows) {
          if (collected.length > limit) break
          if (!(yield* checkVisible(row.directory))) continue
          const decodedRow = AutomationLifecycle.decode(row)
          if (Result.isFailure(decodedRow)) {
            yield* Effect.logWarning("automation skipped: stored in an invalid state", {
              automationID: row.id,
              reason: decodedRow.failure,
            })
            continue
          }
          collected.push(decodedRow.success)
        }
        const more = collected.length > limit
        const page = more ? collected.slice(0, limit) : collected
        const last = page.at(-1)
        return {
          data: page.map((record) => stableInfo(record, active.has(record.id))),
          cursor:
            more && last
              ? {
                  next: ListCursor.make({
                    ...(projectID !== undefined && { projectID }),
                    ...(sessionID !== undefined && { sessionID }),
                    ...(status !== undefined && { status }),
                    created: last.created,
                    id: last.id,
                  }),
                }
              : {},
        }
      }),
      get: Effect.fn("Automation.stable.get")(function* (id) {
        const isRunning = inflight.has(id)
        return stableInfo(yield* findVisible(id), isRunning)
      }),
      pause: Effect.fn("Automation.stable.pause")(function* (id) {
        const record = yield* findVisible(id)
        if (record.schedule.lifecycle._tag === "Done")
          return yield* new ConflictError({ reason: "Cannot pause a finished automation" })
        if (record.schedule.lifecycle._tag === "Paused") return stableInfo(record)
        const now = yield* Clock.currentTimeMillis
        yield* transition(id, (current) =>
          current.schedule.lifecycle._tag === "Done"
            ? Effect.fail(new ConflictError({ reason: "Cannot pause a finished automation" }))
            : Effect.succeed(AutomationLifecycle.pause(current, now)),
        )
        if (record.schedule._tag === "Watch") yield* FiberMap.remove(watches, id)
        return stableInfo(yield* find(id))
      }),
      resume: Effect.fn("Automation.stable.resume")(function* (id) {
        const record = yield* findVisible(id)
        if (record.schedule.lifecycle._tag === "Done")
          return yield* new ConflictError({ reason: "Cannot resume a finished automation" })
        if (record.schedule.lifecycle._tag === "Active") return stableInfo(record)
        const now = yield* Clock.currentTimeMillis
        yield* transition(id, (current) =>
          current.schedule.lifecycle._tag === "Done"
            ? Effect.fail(new ConflictError({ reason: "Cannot resume a finished automation" }))
            : Effect.succeed(AutomationLifecycle.resume(current, now)),
        )
        yield* doorbell.open
        return stableInfo(yield* find(id))
      }),
      run: Effect.fn("Automation.stable.run")(function* (id) {
        const record = yield* runNowRecord(id).pipe(
          Effect.catchTag("Automation.InvalidError", (error) => Effect.fail(new ConflictError({ reason: error.reason }))),
        )
        return stableInfo(record)
      }),
      remove,
    }

    return Service.of({
      stable,
      create: Effect.fn("Automation.create")(function* (input, invocation) {
        return info(yield* createRecord(input, invocation))
      }),
      update: Effect.fn("Automation.update")(function* (input, invocation) {
        const record = yield* findVisible(input.id)
        const updated = yield* applyUpdate(record, input, invocation).pipe(
          Effect.catchTag("Automation.ConflictError", (error) =>
            Effect.fail(new InvalidError({ reason: error.reason })),
          ),
        )
        return info(updated)
      }),
      list: Effect.fn("Automation.list")(function* (input) {
        const checkVisible = visibilityCache()
        if (input?.sessionID !== undefined) {
          const session = yield* sessions.get(input.sessionID)
          if (!(yield* checkVisible(session.location.directory, session.location.workspaceID)))
            return yield* new DisabledError()
        }
        const directory = input?.directory
        if (directory !== undefined && !path.isAbsolute(directory))
          return yield* new InvalidError({ reason: `Directory must be an absolute path: ${directory}` })
        if (directory !== undefined && !(yield* checkVisible(directory))) return yield* new DisabledError()
        // Reading ownership must not record a Project for a folder that was only asked about.
        const owner =
          directory === undefined
            ? undefined
            : (yield* projects.resolve(AbsolutePath.make(directory), { persist: false })).id
        // Snapshot `inflight` before reading SQLite and awaiting `visible` (which may stat the host
        // filesystem): `inflight` clears only after `settle` commits, preventing a torn snapshot.
        const active = new Set(inflight.keys())
        const rows = yield* db
          .select()
          .from(AutomationTable)
          .where(
            and(
              input?.sessionID === undefined ? undefined : eq(AutomationTable.session_id, input.sessionID),
              input?.projectID === undefined ? undefined : eq(AutomationTable.project_id, input.projectID),
            ),
          )
          .orderBy(asc(AutomationTable.time_created), asc(AutomationTable.id))
          .all()
          .pipe(Effect.orDie)
        // A deleted folder may no longer resolve to its Project, so also match automations that ran there.
        const matching = rows.filter(
          (row) => directory === undefined || row.project_id === owner || row.directory === directory,
        )
        const shown = yield* Effect.filter(matching, (row) => checkVisible(row.directory))
        return (yield* readable(shown)).map((record) => info(record, active.has(record.id)))
      }),
      get: Effect.fn("Automation.get")(function* (id, options) {
        const isRunning = inflight.has(id)
        return info(yield* findVisible(id, options?.projectID), isRunning)
      }),
      pause: Effect.fn("Automation.pause")(function* (id) {
        const record = yield* findVisible(id)
        if (record.schedule.lifecycle._tag !== "Active") return info(record)
        const now = yield* Clock.currentTimeMillis
        yield* apply(id, (current) => AutomationLifecycle.pause(current, now))
        if (record.schedule._tag === "Watch") yield* FiberMap.remove(watches, id)
        return info(yield* find(id))
      }),
      resume: Effect.fn("Automation.resume")(function* (id) {
        const record = yield* findVisible(id)
        if (record.schedule.lifecycle._tag !== "Paused") return info(record)
        const now = yield* Clock.currentTimeMillis
        yield* apply(id, (current) => AutomationLifecycle.resume(current, now))
        yield* doorbell.open
        return info(yield* find(id))
      }),
      runNow: Effect.fn("Automation.runNow")(function* (id) {
        return info(yield* runNowRecord(id))
      }),
      remove,
      enabled: (directory) => settings(directory).pipe(Effect.map((value) => value.enabled)),
      tick,
      run,
    })
  }),
)
export const node: LayerNode.Provider<Service, never, typeof Node.tags.values.global> = makeGlobalNode({
  service: Service,
  layer,
  deps: [
    Database.node,
    EnvironmentHost.node,
    FSUtil.node,
    Session.node,
    SessionExecution.node,
    Project.node,
    LocationServiceMap.node,
    Instance.node,
  ],
})
