export * as Automation from "./automation.js"

import { randomUUID } from "node:crypto"
import os from "node:os"
import path from "node:path"
import { isDeepStrictEqual } from "node:util"
import { and, asc, eq, gt, isNotNull, isNull, lte, min, ne, or } from "drizzle-orm"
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
  Schedule,
  Schema,
  Semaphore,
  Stream,
  SubscriptionRef,
} from "effect"
import { Node, makeGlobalNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { FSUtil } from "@opencode/util/fs-util"
import {
  Action,
  ActionInput,
  CreateInput,
  durationMillis,
  ID,
  Info,
  Outcome,
  Request,
  runSessionID,
  Status,
  Target,
  Trigger,
  Update,
  UpdateInput,
} from "@opencode/schema/automation"
import type { ProjectID } from "@opencode/schema/project-id"
import { AbsolutePath } from "@opencode/schema/schema"
import { Agent } from "./agent.js"
import { type Invocation, matchesAuthor } from "./automation/author.js"
import { AutomationCode } from "./automation/code.js"
import { AutomationEvent } from "./automation/event.js"
import { AutomationShell } from "./automation/shell.js"
import { AutomationTable } from "./automation/sql.js"
import { Config } from "./config.js"
import { Database } from "./database/database.js"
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
import { SessionExecution } from "./session/execution.js"
import { SessionMessage } from "./session/message.js"
import { SessionSchema } from "./session/schema.js"
import { SessionInboxTable } from "./session/sql.js"
import { SubagentDepth } from "./session/subagent-depth.js"
import { ShellResult } from "./shell/result.js"

export { Action, ActionInput, CreateInput, ID, Info, Outcome, Request, Status, Target, Trigger, Update, UpdateInput }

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

export interface Interface {
  readonly create: (
    input: CreateInput,
    invocation?: Invocation,
  ) => Effect.Effect<Info, InvalidError | DisabledError | Session.NotFoundError | Permission.Error>
  /**
   * Changes an automation in place, keeping its id, owning session, run count and state, and authorizes the result
   * as create does. A run already in progress finishes as it was.
   */
  readonly update: (
    input: UpdateInput,
    invocation?: Invocation,
  ) => Effect.Effect<Info, NotFoundError | InvalidError | DisabledError | Session.NotFoundError | Permission.Error>
  /** Oldest first, leaving out automations whose directory has automations off. */
  readonly list: (input?: ListInput) => Effect.Effect<Info[], InvalidError | DisabledError | Session.NotFoundError>
  /**
   * These fail with DisabledError when the automation's directory has automations off. `get` with a `projectID`
   * treats an automation in another project as missing, whatever its directory's config.
   */
  readonly get: (
    id: ID,
    options?: { readonly projectID?: ProjectID },
  ) => Effect.Effect<Info, NotFoundError | DisabledError>
  readonly pause: (id: ID) => Effect.Effect<Info, NotFoundError | DisabledError>
  readonly resume: (id: ID) => Effect.Effect<Info, NotFoundError | DisabledError>
  /** Runs an active timer automation once now, leaving its schedule as it was. Event watches can't run now. */
  readonly runNow: (id: ID) => Effect.Effect<Info, NotFoundError | DisabledError | InvalidError>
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

const MINUTE = 60_000
const HOUR = 60 * MINUTE
const MIN_PROMPT_INTERVAL = MINUTE
const MIN_CODE_INTERVAL = 15_000
/** A run this far past its due time is marked late. */
const LATE_AFTER = MINUTE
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

/** Stored durations were validated on create. */
const millis = (value: string) =>
  Option.getOrThrowWith(durationMillis(value), () => new Error(`Invalid duration: ${value}`))

const RELATIVE = /^in\s+(.+)$/i
const OFFSET = /\d(?:z|[+-]\d{2}:?\d{2})$/i

/** Parses "in 10 minutes", an instant with an offset, or a wall-clock time in `zone`. */
const parseTime = (raw: string, zone: DateTime.TimeZone, now: number) => {
  const input = raw.trim()
  const relative = RELATIVE.exec(input)
  if (relative) {
    return Option.flatMap(durationMillis(relative[1]), (delay) =>
      delay > 0 ? Option.some(now + delay) : Option.none(),
    )
  }
  return Option.map(
    OFFSET.test(input) ? DateTime.make(input) : DateTime.makeZoned(input, { timeZone: zone, adjustForTimeZone: true }),
    DateTime.toEpochMillis,
  )
}

const cronNext = Option.liftThrowable(Cron.next)

/**
 * The first slot strictly after `now`, or undefined if the expression never matches a date. When clocks fall back,
 * Cron.next maps a repeated wall-clock time to its first occurrence, which is already past during the repeated hour,
 * so no slot runs twice: step past each such slot until one lands after `now`.
 */
const nextCron = (cron: Cron.Cron, now: number, from = now): number | undefined => {
  const next = cronNext(cron, new Date(from))
  if (Option.isNone(next)) return undefined
  const at = next.value.getTime()
  return at > now ? at : nextCron(cron, now, at + HOUR)
}

/** The first slot strictly after `now`, or undefined for `at` and `event`. Missed slots are skipped, so downtime runs once. */
const following = (row: Pick<Row, "trigger" | "tz" | "next_due_at">, now: number) => {
  const trigger = row.trigger
  switch (trigger.type) {
    case "at":
    case "event":
      return undefined
    case "every": {
      // Keep the phase: skip every missed slot rather than running them in a burst.
      const every = millis(trigger.every)
      const due = row.next_due_at ?? now
      return due + (Math.floor((now - due) / every) + 1) * every
    }
    case "cron":
      return nextCron(Cron.parseUnsafe(trigger.cron, row.tz), now)
    default:
      return absurd<number | undefined>(trigger)
  }
}

const finished = (row: Pick<Row, "expires_at">, next: number | undefined) =>
  next === undefined || (row.expires_at !== null && next > row.expires_at)

const expired = (row: Pick<Row, "expires_at">, now: number) => row.expires_at !== null && now > row.expires_at

/** Whether a finished repeating automation given a new expiry starts again at its next slot. */
const restarts = (row: Pick<Row, "status" | "next_due_at" | "trigger">, expires: string | false | undefined) =>
  row.status === "done" && row.next_due_at === null && expires !== undefined && row.trigger.type !== "at"

const expiresFirst = (expiresAt: number | null, due: number | null, now: number) =>
  expiresAt !== null && (due ?? now) > expiresAt
    ? Effect.fail(new InvalidError({ reason: "The automation expires before it first runs" }))
    : Effect.void

const timedOut = (timeout: string) => `Timed out after ${timeout}`

/** Runs `effect`, switching to `orElse` once the row's timeout has passed since the run started at `now`. */
const limited = <A, E, R, A2, E2, R2>(
  row: Pick<Row, "timeout">,
  now: number,
  effect: Effect.Effect<A, E, R>,
  orElse: (timeout: string) => Effect.Effect<A2, E2, R2>,
) => {
  const timeout = row.timeout
  if (timeout === null) return effect
  return Clock.currentTimeMillis.pipe(
    Effect.flatMap((at) =>
      Effect.timeoutOrElse(effect, {
        duration: Math.max(0, now + millis(timeout) - at),
        orElse: () => orElse(timeout),
      }),
    ),
  )
}

/**
 * What a run that read `row` writes once an update landed meanwhile (`current`). The run still counts, but what the
 * update changed wins: a new trigger keeps its own schedule and cursor, new state is kept, and a new trigger or expiry
 * decides whether the automation is done. Anything else the run advances as usual, so its slot never runs again.
 */
const afterUpdate = (row: Row, current: Row, values: Partial<Row>, now: number) => {
  const moved = !isDeepStrictEqual(current.trigger, row.trigger)
  const write = {
    ...values,
    ...(moved && { next_due_at: undefined, event_position: undefined }),
    ...(!isDeepStrictEqual(current.state, row.state) && { state: undefined }),
  }
  const reexpired = current.expires_at !== row.expires_at
  if (moved || current.trigger.type === "event")
    return values.status === "done" && (moved || reexpired) ? { ...write, status: undefined } : write
  if (!reexpired) return write
  // Only the expiry changed: the run used its slot, and the new expiry decides whether another follows.
  if (values.status === "done") {
    const next = following(current, now)
    return finished(current, next) ? write : { ...write, status: undefined, next_due_at: next }
  }
  const next = values.next_due_at ?? undefined
  return next !== undefined && finished(current, next)
    ? { ...write, status: "done" as const, next_due_at: null }
    : write
}

/** What create and update validate: create's input, where an update may also pass false to remove an expiry or timeout. */
type PrepareInput = Omit<CreateInput, "expires" | "timeout"> & {
  readonly expires?: string | false
  readonly timeout?: string | false
}

const optionalTime = (value: number | null) => (value === null ? undefined : DateTime.makeUnsafe(value))

const deliverySummary = (sessionID: SessionSchema.ID, subagent?: Agent.ID) =>
  `${subagent === undefined ? "Prompted" : "Started subagent"} ${sessionID}`

const toInfo = (row: Row, running: boolean): Info => ({
  id: row.id,
  name: row.name,
  projectID: row.project_id,
  sessionID: row.session_id ?? undefined,
  directory: row.directory,
  trigger: row.trigger,
  tz: row.tz,
  action: row.action,
  expires: optionalTime(row.expires_at),
  status: row.status,
  nextDueAt: optionalTime(row.next_due_at),
  runCount: row.run_count,
  lastRunAt: optionalTime(row.last_run_at),
  lastOutcome: row.last_outcome ?? undefined,
  lastOutput: row.last_output ?? undefined,
  timeout: row.timeout ?? undefined,
  ...(running && { running }),
  state: row.state ?? undefined,
  time: { created: DateTime.makeUnsafe(row.time_created), updated: DateTime.makeUnsafe(row.time_updated) },
})

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const database = yield* Database.Service
    const db = database.db
    const fs = yield* FSUtil.Service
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
    // Runs in progress in this process, counted because a timer slot can start before the previous command exits.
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
    const info = (row: Row) => toInfo(row, inflight.has(row.id))

    /**
     * The agent a run's child Session starts with, if `owner` could start it with the subagent tool: not hidden, not
     * primary-only, within the depth limit and already allowed in the owner's current Location. The code/tools
     * authorized when the automation was created do not grant permission to start a child. A `model` the target
     * names is resolved here too, in the same Location as the agent.
     */
    const subagent = (owner: SessionSchema.Info, id: Agent.ID, invocation?: Invocation, model?: string) =>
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
            Effect.catchTag(
              "Permission.BlockedError",
              (error) => new InvalidError({ reason: `Cannot start subagent ${id}: ${error.message}` }),
            ),
          )
        return { agent, model: resolved }
      }).pipe(instances.provide(owner))

    /** Runs `effect` in the Location of `directory`; fails with DirectoryNotFoundError when the folder is gone. */
    const inDirectory =
      (directory: string) =>
      <A, E, R>(effect: Effect.Effect<A, E, R>) =>
        Effect.provide(effect, locations.get(LocationServiceMap.canonical({ directory: AbsolutePath.make(directory) })))

    // Config is per location, so an automation follows the config of the directory it runs in.
    const settings = (directory: string) =>
      Effect.gen(function* () {
        const config = yield* Config.Service
        const entries = yield* config.entries()
        return {
          enabled: Config.latest(entries, "automations") ?? true,
          timezone: Config.latest(entries, "timezone"),
        }
      }).pipe(inDirectory(directory))

    // An automation whose folder is gone stays manageable, so it can be inspected and deleted.
    const visible = (directory: string) =>
      settings(directory).pipe(
        Effect.map((value) => value.enabled),
        Effect.catchTag("FileSystem.DirectoryNotFoundError", () => Effect.succeed(true)),
      )

    /**
     * The row of an automation callers may manage: it exists, is in `projectID` when given, and its directory has
     * automations on. Ownership is checked first so another project's config is never read.
     */
    const findVisible = (id: ID, projectID?: ProjectID) =>
      Effect.gen(function* () {
        const row = yield* find(id)
        if (projectID !== undefined && row.project_id !== projectID)
          return yield* new NotFoundError({ automationID: id })
        if (!(yield* visible(row.directory))) return yield* new DisabledError()
        return row
      })

    const find = (id: ID) =>
      db
        .select()
        .from(AutomationTable)
        .where(eq(AutomationTable.id, id))
        .get()
        .pipe(
          Effect.orDie,
          Effect.flatMap((row) => (row ? Effect.succeed(row) : Effect.fail(new NotFoundError({ automationID: id })))),
        )

    /**
     * Writes what came of running `row`, but only while its run_count is the one that was read: if another process
     * has recorded a run since, as after a leader handoff mid-run, this write would clobber its state or count the
     * run twice. A pause that landed meanwhile wins too, except with `evenIfPaused`, for a run that already happened:
     * that is still counted, and the automation stays paused unless the run was its last.
     */
    const settle = Effect.fnUntraced(function* (
      row: Row,
      values: Partial<Row>,
      options?: { readonly evenIfPaused: boolean },
    ) {
      const current = yield* find(row.id).pipe(Effect.catchTag("Automation.NotFoundError", () => Effect.undefined))
      const write =
        current === undefined
          ? values
          : afterUpdate(row, current, values, values.time_updated ?? (yield* Clock.currentTimeMillis))
      return yield* db
        .update(AutomationTable)
        .set(write)
        .where(
          and(
            eq(AutomationTable.id, row.id),
            eq(AutomationTable.run_count, row.run_count),
            options?.evenIfPaused ? ne(AutomationTable.status, "done") : eq(AutomationTable.status, "active"),
          ),
        )
        .run()
        .pipe(Effect.orDie)
    })

    const pauseWith = (row: Row, now: number, reason: string) =>
      settle(
        row,
        { status: "paused", last_outcome: "failed", last_output: reason, retry_at: null, time_updated: now },
        { evenIfPaused: true },
      )

    const pending = (id: SessionMessage.ID) =>
      db
        .select({ id: SessionInboxTable.id })
        .from(SessionInboxTable)
        .where(eq(SessionInboxTable.id, id))
        .get()
        .pipe(
          Effect.orDie,
          Effect.map((row) => row !== undefined),
        )

    const existing = (sessionID: SessionSchema.ID) =>
      sessions.get(sessionID).pipe(Effect.catchTag("Session.NotFoundError", () => Effect.undefined))

    /**
     * Advance a successful run's cursor or timer. A slow timer skips slots it missed while running. A manual run
     * leaves the schedule alone.
     */
    const advance = (row: Row, ended: number, done = false, event?: AutomationEvent.Message, manual = false) => {
      if (manual) return done ? { status: "done" as const, next_due_at: null } : {}
      if (event && row.event_position)
        return {
          ...(done ? { status: "done" as const } : {}),
          event_position: { ...row.event_position, cursor: event.position.cursor },
        }
      const next = following(row, ended)
      return done || finished(row, next) ? { status: "done" as const, next_due_at: null } : { next_due_at: next }
    }

    const promptTarget = Effect.fnUntraced(function* (row: Row, to: Target) {
      if (to.session !== undefined) {
        const target = yield* existing(to.session)
        if (!target) return yield* new InvalidError({ reason: `Target session ${to.session} no longer exists` })
        if (target.projectID !== row.project_id)
          return yield* new InvalidError({ reason: `Target session ${to.session} moved to another project` })
        return target.id
      }

      // The child hangs off the creating Session, so a run needs that Session.
      const owner = row.session_id === null ? undefined : yield* existing(row.session_id)
      if (!owner)
        return yield* new InvalidError({ reason: "The session that created this automation no longer exists" })
      if (owner.projectID !== row.project_id)
        return yield* new InvalidError({ reason: "The session that created this automation moved to another project" })
      const target = yield* subagent(owner, to.subagent, undefined, to.model)
      // The id is derived from the run too, so a retry adopts the child it already started instead of leaking one.
      // Like the subagent tool's children it inherits the parent's location and permissions, but it reports to no one.
      const child = yield* sessions.create({
        id: runSessionID(row.id, row.run_count + 1),
        parentID: owner.id,
        agent: target.agent.id,
        model: target.model ?? target.agent.model ?? owner.model,
        title: row.name,
      })
      // Session.create adopts an existing ID, even if its caller requested a different parent, agent or model.
      if (
        child.parentID !== owner.id ||
        child.agent !== target.agent.id ||
        child.projectID !== row.project_id ||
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
      return child.id
    })

    const codeFailed = Effect.fnUntraced(function* (
      row: Row,
      now: number,
      outcome: Extract<AutomationCode.Outcome, { ok: false }>,
      event?: AutomationEvent.Message,
      manual = false,
    ) {
      const ended = yield* Clock.currentTimeMillis
      // Preserve the diagnostic even when logs alone would fill the budget.
      const reason = outcome.output === undefined ? outcome.error : `${outcome.error}\n${outcome.output}`
      return yield* settle(row, {
        failures: row.failures + 1,
        last_outcome: "failed",
        last_output: AutomationCode.boundedOutput(reason),
        retry_at: null,
        ...advance(row, ended, false, event, manual),
        time_updated: ended,
      })
    })

    const runShell = Effect.fnUntraced(function* (
      row: Row,
      action: Extract<Action, { type: "shell" }>,
      now: number,
      event?: AutomationEvent.Message,
      manual = false,
    ) {
      const run = row.run_count + 1
      const owner = row.session_id === null ? undefined : yield* existing(row.session_id)
      if (!owner) return yield* pauseWith(row, now, "The session that authorized this command no longer exists")
      // A workspace session's commands belong in its sandbox, which an automation here cannot reach.
      if (owner.location.workspaceID !== undefined)
        return yield* pauseWith(row, now, "The session that authorized this command runs in a workspace environment")
      const missingDirectory = () => pauseWith(row, now, `Directory no longer exists: ${row.directory}`)
      // The saved Location may still be cached after its directory is removed.
      if (!(yield* fs.isDir(row.directory))) return yield* missingDirectory()

      const admitted = yield* Deferred.make<void, FileSystem.DirectoryNotFoundError>()
      yield* Effect.gen(function* () {
        // The timeout counts from the run's start, launch included, and stops the command.
        const fail = (timeout: string) => Effect.fail(new Error(timedOut(timeout)))
        const started = yield* limited(row, now, AutomationShell.start(owner, action, row.directory), fail).pipe(
          Effect.result,
        )

        // Advance on launch, so the next timer slot or event can start before this command exits.
        yield* settle(
          row,
          {
            run_count: run,
            last_run_at: now,
            retry_at: null,
            ...advance(row, now, false, event, manual),
            time_updated: now,
          },
          { evenIfPaused: true },
        )
        yield* Deferred.succeed(admitted, undefined)

        const ended = yield* (
          Result.isSuccess(started) ? limited(row, now, started.success, fail) : Effect.fail(started.failure)
        ).pipe(Effect.result)
        const captured = Result.isSuccess(ended) ? ShellResult.output(ended.success) : undefined
        const output = captured
          ? `Exit code: ${captured.exit ?? "unknown"}\n${captured.output}`
          : Result.isFailure(ended)
            ? ended.failure.message
            : ""
        // A late completion must not replace a newer run's result or the reason the automation paused.
        yield* db
          .update(AutomationTable)
          .set({
            last_outcome: captured?.exit === 0 ? "fired" : "failed",
            last_output: AutomationCode.boundedOutput(output),
            time_updated: yield* Clock.currentTimeMillis,
          })
          .where(
            and(
              eq(AutomationTable.id, row.id),
              eq(AutomationTable.run_count, run),
              ne(AutomationTable.status, "paused"),
            ),
          )
          .run()
          .pipe(Effect.orDie)
      }).pipe(
        Effect.asVoid,
        (effect) => running(row.id, effect),
        inDirectory(row.directory),
        Effect.onExit((exit) => Deferred.done(admitted, exit)),
        Effect.forkIn(scope),
      )
      return yield* Deferred.await(admitted).pipe(
        Effect.catchTag("FileSystem.DirectoryNotFoundError", missingDirectory),
      )
    })

    const runAction = Effect.fnUntraced(
      function* (row: Row, now: number, event?: AutomationEvent.Message, manual = false) {
        const action = row.action
        if (action.type === "shell") return yield* runShell(row, action, now, event, manual)
        const run = row.run_count + 1
        const dueAt = manual ? now : (row.next_due_at ?? now)
        const late = now - dueAt >= LATE_AFTER
        const id = `msg_${row.id}_${run}`
        // Commit the action result and advance the cursor or timer together, only after any handoff is durable.
        const complete = Effect.fnUntraced(function* (
          values: Pick<Row, "last_output"> & Partial<Pick<Row, "state" | "failures" | "last_message_id">>,
          done = false,
        ) {
          const ended = yield* Clock.currentTimeMillis
          yield* settle(
            row,
            {
              ...values,
              run_count: run,
              last_run_at: now,
              last_outcome: late ? "late" : "fired",
              retry_at: null,
              ...advance(row, ended, done, event, manual),
              time_updated: action.type === "code" ? ended : now,
            },
            { evenIfPaused: true },
          )
        })

        const admit = (
          sessionID: SessionSchema.ID,
          text: string,
          values: Parameters<typeof complete>[0],
          done = false,
        ) => {
          // A code action's unsuffixed ID identifies its tool calls, not its returned prompt.
          const messageID = SessionMessage.ID.make(action.type === "code" ? `${id}_send` : id)
          return sessions.prompt(
            {
              sessionID,
              id: messageID,
              text,
              delivery: "steer",
              metadata: { automation: { id: row.id, name: row.name, run, dueAt, late } },
            },
            complete({ ...values, last_message_id: messageID }, done),
          )
        }

        switch (action.type) {
          case "prompt": {
            const text = event ? AutomationEvent.prompt(action.prompt, event) : action.prompt
            // One oversized event is skipped, so the watch moves past it instead of stopping on it.
            if (event && Buffer.byteLength(text) > 32_768)
              return yield* settle(row, {
                last_outcome: "skipped",
                last_output: "Event prompt exceeds 32 KiB",
                retry_at: null,
                ...advance(row, now, false, event, manual),
                time_updated: now,
              })
            const target = yield* promptTarget(row, action.to)
            // Only an unchanging timer prompt can be coalesced. Re-wake it in case the first wake was lost.
            if (!event && action.to.session && row.last_message_id && (yield* pending(row.last_message_id))) {
              yield* execution.wake(target)
              return yield* settle(row, {
                last_outcome: "skipped",
                retry_at: null,
                ...advance(row, yield* Clock.currentTimeMillis, false, undefined, manual),
                time_updated: now,
              })
            }
            return yield* admit(target, text, { last_output: deliverySummary(target, action.to.subagent) })
          }

          case "code": {
            // The tools were authorized for the creating Session's agent and permissions, so a run needs that Session.
            const owner = row.session_id === null ? undefined : yield* existing(row.session_id)
            if (!owner)
              return yield* pauseWith(row, now, `The session that authorized this automation's tools no longer exists`)
            if (owner.projectID !== row.project_id)
              return yield* pauseWith(
                row,
                now,
                "The session that authorized this automation's tools moved to another project",
              )
            // Tool and code runs need a local session, the same as creating an automation from one.
            if (owner.location.workspaceID !== undefined)
              return yield* pauseWith(
                row,
                now,
                "The session that authorized this automation's tools runs in a workspace environment",
              )
            const outcome = yield* running(
              row.id,
              AutomationCode.run(owner, action, {
                automationID: row.id,
                messageID: SessionMessage.ID.make(id),
                state: row.state,
                now,
                runs: row.run_count,
                ...(row.timeout !== null && { timeout: row.timeout }),
                ...(event && { event: AutomationEvent.input(event) }),
              }).pipe(inDirectory(row.directory)),
            )
            if (!outcome.ok && outcome.unavailable)
              return yield* settle(row, {
                last_outcome: "skipped",
                last_output: `skipped: ${outcome.error}`,
                retry_at: null,
                ...advance(row, yield* Clock.currentTimeMillis, false, event, manual),
                time_updated: now,
              })
            if (!outcome.ok) return yield* codeFailed(row, now, outcome, event, manual)

            const values = {
              ...(outcome.state !== undefined && { state: outcome.state }),
              failures: 0,
              last_output: outcome.output ?? null,
            }
            const send = outcome.send
            if (!send) return yield* complete(values, outcome.done)
            const sent = yield* promptTarget(row, send.to ?? { session: owner.id }).pipe(
              Effect.flatMap((target) =>
                admit(
                  target,
                  send.prompt,
                  {
                    ...values,
                    last_output: AutomationCode.handoffOutput(
                      deliverySummary(target, send.to?.subagent),
                      outcome.output,
                    ),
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
              return yield* codeFailed(
                row,
                now,
                { ok: false, output: outcome.output, error: error.message },
                event,
                manual,
              )
            }
            return
          }
          default:
            return absurd<void>(action)
        }
      },
      (effect, row, now, _event?: AutomationEvent.Message, _manual?: boolean) =>
        effect.pipe(Effect.catchTag("Automation.InvalidError", (error) => pauseWith(row, now, error.reason))),
    )

    /** Runs one due automation after checking leadership, expiry and whether automations are enabled. */
    const runDue = Effect.fnUntraced(function* (row: Row, now: number) {
      const due = row.next_due_at
      if (due === null) return
      // Claimed for each run, not once per tick: the lease may have passed to another process since the tick began.
      if (!(yield* lease.claim(now))) return
      // A slot that only comes up late, after the automation expired (downtime, a retry), never runs.
      if (expired(row, now) && now - due >= LATE_AFTER) {
        return yield* settle(row, {
          status: "done",
          next_due_at: null,
          last_outcome: "expired",
          retry_at: null,
          time_updated: now,
        })
      }
      if (!(yield* settings(row.directory)).enabled) {
        // Reading config boots the location, so check again in an hour rather than every tick. The row keeps its
        // due time, so once automations are enabled it catches up like any missed slot.
        yield* settle(row, { last_outcome: "disabled", retry_at: now + DISABLED_RETRY, time_updated: now })
        return
      }
      return yield* runAction(row, now)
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
      const row = yield* db
        .select()
        .from(AutomationTable)
        .where(and(eq(AutomationTable.id, id), eligibleAt(from)))
        .get()
        .pipe(Effect.orDie)
      if (!row) return
      const now = yield* Clock.currentTimeMillis
      yield* running(row.id, runDue(row, now)).pipe(
        Effect.catchCause((cause) => {
          if (Cause.hasInterruptsOnly(cause)) return Effect.interrupt
          const error = Cause.squash(cause)
          // The folder (e.g. a removed worktree) is gone; pause rather than retrying every 5 minutes.
          if (error instanceof FileSystem.DirectoryNotFoundError)
            return pauseWith(row, now, `Directory no longer exists: ${error.directory}`)
          // Back off rather than retrying a failing run on every tick.
          return Effect.logWarning("automation failed to run", { automationID: row.id, cause }).pipe(
            Effect.andThen(
              settle(row, {
                last_outcome: "failed",
                last_output: error instanceof Error ? error.message : String(error),
                retry_at: now + FAILED_RETRY,
                time_updated: now,
              }),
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

    // A crash between admission and a Session claiming the work can lose the wake. Each automation records only its
    // last admission, not earlier pending children. Inbox IDs and metadata supplied by callers are not run receipts.
    const rewake = db
      .selectDistinct({ sessionID: SessionInboxTable.session_id })
      .from(AutomationTable)
      .innerJoin(SessionInboxTable, eq(SessionInboxTable.id, AutomationTable.last_message_id))
      .all()
      .pipe(
        Effect.orDie,
        Effect.flatMap((rows) => Effect.forEach(rows, (row) => execution.wake(row.sessionID), { discard: true })),
      )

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
        const enabled = yield* settings(row.directory).pipe(
          Effect.map((config) => config.enabled),
          Effect.catchTag("FileSystem.DirectoryNotFoundError", () => Effect.succeed(true)),
        )
        if (enabled) return true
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
      Effect.schedule(Schedule.spaced(LEADER_TTL / 3)),
    )

    // Re-check the original placement and the resource-specific grant before opening a stream or running an action.
    const checkWatch = Effect.fnUntraced(function* (row: Row, server: string) {
      const owner = row.session_id === null ? undefined : yield* existing(row.session_id)
      if (
        !owner ||
        owner.projectID !== row.project_id ||
        owner.location.directory !== row.directory ||
        owner.location.workspaceID !== undefined
      )
        return yield* new InvalidError({
          reason: "The session that authorized this watch moved or was deleted",
        })
      const action = "opencode_watch_mcp_event"
      yield* Effect.gen(function* () {
        yield* Plugin.awaitActivation
        const agents = yield* Agent.Service
        const agent = yield* agents.select(owner.agent)
        if (!agent.info || agent.id !== row.event_position?.agent)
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
      }).pipe(inDirectory(row.directory))
    })

    // Like a timer, a watch where automations are off stays active and is checked again later. It starts from now
    // when it reopens, so nothing that happened while it was off runs.
    const disableWatch = (row: Row, now: number) =>
      settle(row, {
        last_outcome: "disabled",
        retry_at: now + DISABLED_RETRY,
        event_position: row.event_position && { ...row.event_position, cursor: null },
        time_updated: now,
      })

    const expireWatch = (row: Row, now: number) =>
      settle(row, {
        status: "done",
        last_outcome: "expired",
        time_updated: now,
      })

    const interrupted = (row: Row, trigger: Trigger) =>
      Effect.gen(function* () {
        const current = yield* find(row.id)
        if (current.run_count !== row.run_count || isDeepStrictEqual(current.trigger, trigger)) return
        yield* db
          .update(AutomationTable)
          // An edit isn't a failure, so it neither backs off nor counts toward failures.
          .set({
            last_outcome: "skipped",
            last_output: "Interrupted by trigger update",
            time_updated: yield* Clock.currentTimeMillis,
          })
          .where(and(eq(AutomationTable.id, row.id), eq(AutomationTable.run_count, row.run_count)))
          .run()
          .pipe(Effect.orDie)
      }).pipe(Effect.ignore)

    const watch = Effect.fnUntraced(function* (id: ID, expires: number | null) {
      // Expiry stops admission, but cannot cut a delivery between its inbox write and cursor commit.
      const delivery = yield* Semaphore.make(1)
      const open = Effect.gen(function* () {
        const row = yield* find(id)
        const trigger = row.trigger
        if (row.status !== "active" || trigger.type !== "event") return Stream.empty
        const now = yield* Clock.currentTimeMillis
        if (row.expires_at !== null && now >= row.expires_at) return Stream.fromEffectDrain(expireWatch(row, now))
        if (!(yield* settings(row.directory)).enabled) return Stream.fromEffectDrain(disableWatch(row, now))
        yield* checkWatch(row, trigger.server)
        const position = row.event_position
        if (!position)
          return yield* new InvalidError({
            reason: "No authorized event watch",
          })
        const stream = yield* AutomationEvent.follow(trigger, { cursor: position.cursor ?? null, seen: [] }).pipe(
          inDirectory(row.directory),
        )
        return stream.pipe(
          Stream.takeWhileEffect(
            Effect.fnUntraced(function* (update) {
              if (update.type === "pending") return true
              const current = yield* find(id)
              const at = yield* Clock.currentTimeMillis
              if (current.status !== "active" || !(yield* lease.claim(at))) return false
              if (current.expires_at !== null && at >= current.expires_at) {
                yield* expireWatch(current, at)
                return false
              }
              if (!(yield* settings(current.directory)).enabled) {
                yield* disableWatch(current, at)
                return false
              }
              yield* checkWatch(current, trigger.server)
              if (update.type === "position") {
                yield* settle(current, {
                  event_position: { ...position, ...current.event_position, cursor: update.position.cursor },
                })
                return true
              }
              yield* runAction(current, at, update).pipe(
                Effect.catchIf(
                  (error) => !(error instanceof FileSystem.DirectoryNotFoundError),
                  (error) =>
                    settle(current, {
                      last_outcome: "failed",
                      last_output: AutomationCode.boundedOutput(error.message),
                      retry_at: null,
                      ...advance(current, at, false, update),
                      time_updated: at,
                    }),
                ),
                // A run cut short by an update to its trigger is recorded; pause and delete stop it without a record.
                Effect.onInterrupt(() => interrupted(current, trigger)),
              )
              return (yield* find(id)).status === "active"
            }, delivery.withPermit),
          ),
        )
      }).pipe(Stream.unwrap, Stream.runDrain)
      const deadline = yield* SubscriptionRef.make(expires)
      deadlines.set(id, deadline)
      // The deadline may be stale (another process changed the expiry), so the row decides; otherwise wait for its expiry.
      const expire = Effect.gen(function* () {
        const row = yield* find(id)
        const now = yield* Clock.currentTimeMillis
        if (row.expires_at !== null && now >= row.expires_at) {
          yield* expireWatch(row, now)
          return true
        }
        yield* SubscriptionRef.set(deadline, row.expires_at)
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
                const row = yield* find(id)
                if (row.status === "active")
                  yield* pauseWith(
                    row,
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
      const active = yield* db
        .select()
        .from(AutomationTable)
        .where(
          and(
            eq(AutomationTable.status, "active"),
            isNull(AutomationTable.next_due_at),
            or(isNull(AutomationTable.retry_at), lte(AutomationTable.retry_at, now)),
          ),
        )
        .all()
        .pipe(Effect.orDie)
      const ids = new Set(active.map((row) => row.id))
      for (const [id] of Array.from(watches)) if (!ids.has(id)) yield* FiberMap.remove(watches, id)
      for (const row of active) {
        // An open watch whose directory turned automations off closes now, not on its next event. Its directory is
        // already loaded, so reading its config is cheap.
        if (yield* FiberMap.has(watches, row.id)) {
          // A missing directory is left to the watch, which pauses on it.
          const enabled = yield* settings(row.directory).pipe(
            Effect.map((config) => config.enabled),
            Effect.catchTag("FileSystem.DirectoryNotFoundError", () => Effect.succeed(true)),
          )
          if (enabled) continue
          yield* FiberMap.remove(watches, row.id)
          yield* disableWatch(row, now)
          continue
        }
        yield* FiberMap.run(watches, row.id, watch(row.id, row.expires_at), { onlyIfMissing: true })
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

    /** The trigger as stored, with a relative `at` fixed to an instant, and its first due time. */
    const firstDue = Effect.fnUntraced(function* (
      trigger: Trigger,
      action: ActionInput,
      zone: DateTime.TimeZone,
      now: number,
    ) {
      switch (trigger.type) {
        case "event":
          return { trigger, due: null }
        case "at": {
          const at = parseTime(trigger.at, zone, now)
          if (Option.isNone(at)) return yield* new InvalidError({ reason: `Invalid time: ${trigger.at}` })
          if (at.value <= now) return yield* new InvalidError({ reason: `Time is in the past: ${trigger.at}` })
          const stored: Trigger = RELATIVE.test(trigger.at.trim())
            ? { ...trigger, at: new Date(at.value).toISOString() }
            : trigger
          return { trigger: stored, due: at.value }
        }
        case "every": {
          const every = yield* duration(trigger.every)
          const code = action.type === "code"
          if (every < (code ? MIN_CODE_INTERVAL : MIN_PROMPT_INTERVAL)) {
            return yield* new InvalidError({
              reason: code ? "every must be at least 15 seconds" : "every must be at least 1 minute",
            })
          }
          return { trigger, due: now + every }
        }
        case "cron": {
          const cron = Cron.parse(trigger.cron, zone)
          if (Result.isFailure(cron)) return yield* new InvalidError({ reason: cron.failure.message })
          if (cron.success.seconds.size !== 1)
            return yield* new InvalidError({ reason: "cron must run at most once a minute" })
          const next = nextCron(cron.success, now)
          if (next === undefined) return yield* new InvalidError({ reason: `cron never runs: ${trigger.cron}` })
          return { trigger, due: next }
        }
        default:
          return absurd<{ trigger: Trigger; due: number | null }>(trigger)
      }
    })

    /** Resolves a prompt target or authorizes an unattended action. */
    const resolveAction = Effect.fnUntraced(function* (
      input: PrepareInput,
      owner: SessionSchema.Info | undefined,
      trigger: Trigger,
      directory: string,
      projectID: ProjectID,
      invocation?: Invocation,
    ) {
      const action = input.action
      switch (action.type) {
        case "prompt": {
          const to = action.to ?? (owner === undefined ? undefined : { session: owner.id })
          if (to === undefined)
            return yield* new InvalidError({ reason: "A prompt action needs `to` when there is no session" })
          // Another project's Session is out of reach, as it is for the automation tools.
          if (to.session !== undefined && (yield* sessions.get(to.session)).projectID !== projectID)
            return yield* new InvalidError({ reason: `Session ${to.session} is in another project` })
          if (to.subagent !== undefined) {
            // The child of each run hangs off the creating Session.
            if (owner === undefined)
              return yield* new InvalidError({ reason: "A prompt to a subagent needs a session to be its parent" })
            yield* subagent(owner, to.subagent, invocation, to.model)
          }
          return { type: "prompt" as const, prompt: action.prompt, to }
        }
        case "shell": {
          if (!owner) return yield* new InvalidError({ reason: "A shell action needs a session" })
          yield* AutomationShell.authorize(owner, input.name, trigger, action, invocation).pipe(
            instances.provide(owner),
            Effect.mapError((error) => (typeof error === "string" ? new InvalidError({ reason: error }) : error)),
          )
          return action
        }
        case "code": {
          // Tool permissions are asked in, and checked against, the creating Session.
          if (owner === undefined) return yield* new InvalidError({ reason: "A code action needs a session" })
          const code = { type: "code" as const, code: action.code, args: action.args }
          yield* AutomationCode.authorize(owner, input.name, trigger, code, invocation).pipe(
            inDirectory(directory),
            Effect.mapError((error) => (typeof error === "string" ? new InvalidError({ reason: error }) : error)),
          )
          return code
        }
        default:
          return absurd<Action>(action)
      }
    })

    /** Runs a Run now unless this process is already running the automation. */
    const exclusive = <A, E, R>(effect: Effect.Effect<A, E | InvalidError, R>, id: ID) =>
      Effect.acquireUseRelease(
        Effect.suspend(() => {
          if (manual.has(id) || FiberMap.hasUnsafe(runs, id))
            return Effect.fail(new InvalidError({ reason: "The automation is already running" }))
          manual.add(id)
          return Effect.void
        }),
        () => effect,
        // A scheduled slot skipped meanwhile is still due.
        () => Effect.sync(() => manual.delete(id)).pipe(Effect.andThen(doorbell.open)),
      )

    /**
     * Validates and authorizes an automation as create runs it. An update passes its `previous` row, whose directory,
     * project and, while the trigger is unchanged, zone it keeps. The due time and event position it returns are the
     * new trigger's; update keeps the stored ones while the trigger is unchanged.
     */
    const prepare = Effect.fnUntraced(function* (input: PrepareInput, invocation?: Invocation, previous?: Row) {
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
      const config = yield* settings(directory).pipe(
        Effect.catchTag("FileSystem.DirectoryNotFoundError", missingDirectory),
      )
      if (!config.enabled) return yield* new DisabledError()
      if (input.trigger.type === "event") {
        const trigger = input.trigger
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
      }
      const kept = previous !== undefined && isDeepStrictEqual(previous.trigger, input.trigger)
      const zone = yield* resolveZone(
        kept ? previous.tz : ((input.trigger.type === "event" ? undefined : input.trigger.tz) ?? config.timezone),
      )
      const now = yield* Clock.currentTimeMillis
      // A kept `at` may already be past, so only its interval or cron is checked again.
      const first =
        kept && previous.trigger.type === "at"
          ? { trigger: previous.trigger, due: previous.next_due_at }
          : yield* firstDue(input.trigger, input.action, zone, now)
      const due = kept && !restarts(previous, input.expires) ? previous.next_due_at : first.due
      // An update leaves out what it keeps and passes false for what it removes.
      const expires = input.expires
      const expiresAt =
        expires === undefined
          ? (previous?.expires_at ?? null)
          : expires === false
            ? null
            : yield* Option.match(parseTime(expires, zone, now), {
                onNone: () => Effect.fail(new InvalidError({ reason: `Invalid time: ${expires}` })),
                onSome: Effect.succeed,
              })
      if (!kept || typeof expires === "string") yield* expiresFirst(expiresAt, due, now)
      const timeout =
        input.timeout === undefined
          ? (previous?.timeout ?? null)
          : input.timeout === false && previous !== undefined
            ? null
            : input.timeout
      if (timeout !== null) {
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
        previous?.project_id ?? owner?.projectID ?? (yield* projects.resolve(AbsolutePath.make(directory))).id
      const action = yield* resolveAction(input, owner, first.trigger, directory, projectID, invocation).pipe(
        Effect.catchTag("FileSystem.DirectoryNotFoundError", missingDirectory),
      )
      return {
        project_id: projectID,
        session_id: owner?.id ?? null,
        directory,
        name: input.name,
        trigger: first.trigger,
        event_position: first.trigger.type === "event" && invocation ? { agent: invocation.agent } : null,
        tz: DateTime.zoneToString(zone),
        action,
        next_due_at: first.due,
        expires_at: expiresAt,
        timeout,
        now,
      }
    })

    return Service.of({
      create: Effect.fn("Automation.create")(function* (input, invocation) {
        const { now, ...values } = yield* prepare(input, invocation)
        const row = yield* db
          .insert(AutomationTable)
          .values({
            ...values,
            id: ID.create(),
            state: input.state ?? null,
            time_created: now,
            time_updated: now,
          })
          .returning()
          .get()
          .pipe(Effect.orDie)
        yield* doorbell.open
        return info(row)
      }),
      update: Effect.fn("Automation.update")(function* (input, invocation) {
        const row = yield* findVisible(input.id)
        const owner = row.session_id === null ? undefined : yield* existing(row.session_id)
        const trigger = input.trigger ?? row.trigger
        const action = input.action ?? row.action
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
        const { now, ...values } = yield* prepare(
          {
            sessionID: owner?.id,
            name: input.name ?? row.name,
            trigger,
            action,
            expires: input.expires,
            timeout: input.timeout,
          },
          invocation,
          row,
        )
        const moved = !isDeepStrictEqual(row.trigger, values.trigger)
        // prepare may have waited on a permission ask while a run settled, so the schedule, cursor and status come from
        // the row as it is now.
        yield* db
          .transaction((tx) =>
            Effect.gen(function* () {
              const current = yield* tx
                .select()
                .from(AutomationTable)
                .where(eq(AutomationTable.id, row.id))
                .get()
                .pipe(Effect.orDie)
              if (!current) return yield* new NotFoundError({ automationID: row.id })
              const due = moved || restarts(current, input.expires) ? values.next_due_at : current.next_due_at
              if (typeof input.expires === "string") yield* expiresFirst(values.expires_at, due, now)
              // A finished automation given a new trigger or expiry runs again.
              const retriggered = current.status === "done" && (moved || input.expires !== undefined)
              yield* tx
                .update(AutomationTable)
                .set({
                  ...values,
                  next_due_at: due,
                  event_position: values.event_position && {
                    ...(!moved && current.event_position),
                    agent: values.event_position.agent,
                  },
                  ...(input.state !== undefined && { state: input.state }),
                  status: retriggered && (values.trigger.type === "event" || due !== null) ? "active" : current.status,
                  failures: 0,
                  retry_at: null,
                  time_updated: now,
                })
                .where(eq(AutomationTable.id, row.id))
                .run()
                .pipe(Effect.orDie)
            }),
          )
          .pipe(Effect.catchTag("SqlError", Effect.die))
        // The new row is written before the old watch closes, so the loop reopens it on the new trigger. An open watch
        // on the same trigger only moves its expiry.
        if (moved) yield* FiberMap.remove(watches, row.id)
        const deadline = deadlines.get(row.id)
        if (deadline && input.expires !== undefined) yield* SubscriptionRef.set(deadline, values.expires_at)
        yield* doorbell.open
        return info(yield* find(row.id))
      }),
      list: Effect.fn("Automation.list")(function* (input) {
        if (input?.sessionID !== undefined) {
          const session = yield* sessions.get(input.sessionID)
          if (!(yield* visible(session.location.directory))) return yield* new DisabledError()
        }
        const directory = input?.directory
        if (directory !== undefined && !path.isAbsolute(directory))
          return yield* new InvalidError({ reason: `Directory must be an absolute path: ${directory}` })
        if (directory !== undefined && !(yield* visible(directory))) return yield* new DisabledError()
        // Reading ownership must not record a Project for a folder that was only asked about.
        const owner =
          directory === undefined
            ? undefined
            : (yield* projects.resolve(AbsolutePath.make(directory), { persist: false })).id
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
        const shown = new Set(
          yield* Effect.filter(new Set(matching.map((row) => row.directory)), (item) => visible(item)),
        )
        return matching.filter((row) => shown.has(row.directory)).map(info)
      }),
      get: Effect.fn("Automation.get")(function* (id, options) {
        return info(yield* findVisible(id, options?.projectID))
      }),
      pause: Effect.fn("Automation.pause")(function* (id) {
        const row = yield* findVisible(id)
        if (row.status !== "active") return info(row)
        yield* db
          .update(AutomationTable)
          .set({ status: "paused", time_updated: yield* Clock.currentTimeMillis })
          .where(and(eq(AutomationTable.id, id), eq(AutomationTable.status, "active")))
          .run()
          .pipe(Effect.orDie)
        if (row.trigger.type === "event") yield* FiberMap.remove(watches, id)
        return info(yield* find(id))
      }),
      resume: Effect.fn("Automation.resume")(function* (id) {
        const row = yield* findVisible(id)
        if (row.status !== "paused") return info(row)
        const now = yield* Clock.currentTimeMillis
        // An `at` that fell due while paused runs once, late, unless it has expired; a repeating automation resumes at
        // its next slot.
        const next =
          row.next_due_at === null || row.next_due_at > now ? row.next_due_at : (following(row, now) ?? row.next_due_at)
        const done = (row.trigger.type !== "event" && (next === null || finished(row, next))) || expired(row, now)
        yield* db
          .update(AutomationTable)
          .set({
            status: done ? "done" : "active",
            next_due_at: done ? null : next,
            failures: 0,
            retry_at: null,
            time_updated: now,
          })
          .where(and(eq(AutomationTable.id, id), eq(AutomationTable.status, "paused")))
          .run()
          .pipe(Effect.orDie)
        yield* doorbell.open
        return info(yield* find(id))
      }),
      runNow: Effect.fn("Automation.runNow")(function* (id) {
        const row = yield* findVisible(id)
        if (row.status !== "active")
          return yield* new InvalidError({ reason: "Resume the automation before running it" })
        // An event watch's action expects the event that triggered it.
        if (row.trigger.type === "event")
          return yield* new InvalidError({ reason: "An event automation runs only when its event arrives" })
        const now = yield* Clock.currentTimeMillis
        yield* runAction(row, now, undefined, true).pipe(
          Effect.catchCause((cause) => {
            if (Cause.hasInterruptsOnly(cause)) return Effect.interrupt
            const error = Cause.squash(cause)
            if (error instanceof FileSystem.DirectoryNotFoundError)
              return pauseWith(row, now, `Directory no longer exists: ${error.directory}`)
            return settle(row, {
              last_outcome: "failed",
              last_output: AutomationCode.boundedOutput(error instanceof Error ? error.message : String(error)),
              time_updated: now,
            })
          }),
        )
        return info(yield* find(id))
      }, exclusive),
      remove: Effect.fn("Automation.remove")(function* (id) {
        yield* findVisible(id)
        yield* db.delete(AutomationTable).where(eq(AutomationTable.id, id)).run().pipe(Effect.orDie)
        yield* FiberMap.remove(watches, id)
        // Frees the slot of a run that never ends.
        yield* FiberMap.remove(runs, id)
      }),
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
    FSUtil.node,
    Session.node,
    SessionExecution.node,
    Project.node,
    LocationServiceMap.node,
    Instance.node,
  ],
})
