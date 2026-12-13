export * as Automation from "./automation.js"

import { randomUUID } from "node:crypto"
import os from "node:os"
import path from "node:path"
import { isDeepStrictEqual } from "node:util"
import { and, asc, eq, gt, isNotNull, isNull, lte, min, or, sql } from "drizzle-orm"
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
  MaxFailures,
  OnExpire,
  Outcome,
  Request,
  RunRecord,
  runSessionID,
  Status,
  Target,
  Trigger,
  Update,
  UpdateInput,
} from "@opencode/schema/automation"
import type { ProjectID } from "@opencode/schema/project-id"
import { AbsolutePath } from "@opencode/schema/schema"
import type { SessionInbox } from "@opencode/schema/session-inbox"
import { Agent } from "./agent.js"
import { type Invocation, matchesAuthor } from "./automation/author.js"
import { AutomationCode } from "./automation/code.js"
import { AutomationEvent } from "./automation/event.js"
import { AutomationLifecycle } from "./automation/lifecycle.js"
import { AutomationShell } from "./automation/shell.js"
import { AutomationTable } from "./automation/sql.js"
import { CodeModeApi } from "./codemode/api.js"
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

export {
  Action,
  ActionInput,
  CreateInput,
  ID,
  Info,
  MaxFailures,
  OnExpire,
  Outcome,
  Request,
  RunRecord,
  Status,
  Target,
  Trigger,
  Update,
  UpdateInput,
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
   * as create does. A run already in progress finishes, and is recorded against the automation as edited.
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
/** How many prompt runs this process works on at once. */
const PROMPT_RUN_CONCURRENCY = 8
/** How many bounded fast code/shell runs (timeout <= 1 minute) this process works on at once. */
const FAST_RUN_CONCURRENCY = 8
/** How many unbounded or long-timeout code/shell runs (no timeout or timeout > 1 minute) this process works on at once. */
const LONG_RUN_CONCURRENCY = 16
const LONG_RUN_THRESHOLD = MINUTE

const duration = (value: string) =>
  Option.match(durationMillis(value), {
    onNone: () => Effect.fail(new InvalidError({ reason: `Invalid duration: ${value}` })),
    onSome: (millis) =>
      millis > 0
        ? Effect.succeed(millis)
        : Effect.fail(new InvalidError({ reason: `Duration must be positive: ${value}` })),
  })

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

/** What create and update validate: create's input, where an update may also pass false to remove an expiry, timeout, or maxFailures. */
type PrepareInput = Omit<CreateInput, "expires" | "timeout" | "maxFailures"> & {
  readonly expires?: string | false
  readonly timeout?: string | false
  readonly maxFailures?: MaxFailures | false
}

const optionalTime = (value: number | undefined) => (value === undefined ? undefined : DateTime.makeUnsafe(value))

const deliverySummary = (sessionID: SessionSchema.ID, subagent?: Agent.ID) =>
  `${subagent === undefined ? "Prompted" : "Started subagent"} ${sessionID}`

const toInfo = (record: Record, running: boolean): Info => ({
  id: record.id,
  name: record.name,
  projectID: record.projectID,
  sessionID: record.sessionID,
  directory: record.directory,
  trigger: record.schedule.trigger,
  tz: record.tz,
  action: record.action,
  expires: optionalTime(record.expiresAt),
  ...(record.onExpire !== undefined && { onExpire: record.onExpire }),
  ...(record.maxFailures !== undefined && { maxFailures: record.maxFailures }),
  status: AutomationLifecycle.status(record.schedule),
  nextDueAt: optionalTime(AutomationLifecycle.nextDue(record.schedule)),
  runCount: record.history.runCount,
  lastRunAt: optionalTime(record.history.lastRunAt),
  lastOutcome: record.history.lastOutcome,
  lastOutput: record.history.lastOutput,
  ...(record.history.recentRuns.length > 0 && {
    recentRuns: record.history.recentRuns.map((entry) => ({
      at: DateTime.makeUnsafe(entry.at),
      outcome: entry.outcome,
      durationMs: entry.durationMs,
      ...(entry.output !== undefined && { output: entry.output }),
    })),
  }),
  timeout: record.timeout,
  ...(running && { running }),
  state: record.state ?? undefined,
  time: { created: DateTime.makeUnsafe(record.created), updated: DateTime.makeUnsafe(record.updated) },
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
    const codeModeApi = yield* CodeModeApi.Service
    const scope = yield* Effect.scope
    const doorbell = yield* Latch.make()
    const watches = yield* FiberMap.make<ID>()
    // The expiry each open watch waits for, so an update can move it without reopening the stream.
    const deadlines = new Map<ID, SubscriptionRef.SubscriptionRef<number | null>>()
    // Scheduled runs, one per automation, owned by leadership like watches.
    const runs = yield* FiberMap.make<ID>()
    const promptSlots = yield* Semaphore.make(PROMPT_RUN_CONCURRENCY)
    const fastSlots = yield* Semaphore.make(FAST_RUN_CONCURRENCY)
    const longSlots = yield* Semaphore.make(LONG_RUN_CONCURRENCY)
    const poolFor = (actionType: string | null, timeout: string | null) => {
      if (actionType === "prompt") return promptSlots
      if (timeout === null) return longSlots
      return Option.getOrElse(durationMillis(timeout), () => LONG_RUN_THRESHOLD + 1) <= LONG_RUN_THRESHOLD
        ? fastSlots
        : longSlots
    }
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
    const info = (record: Record) => toInfo(record, inflight.has(record.id))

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

    const notifySession = (record: Record) =>
      record.sessionID ?? (record.action.type === "prompt" ? record.action.to.session : undefined)

    const notifySynthetic = Effect.fnUntraced(function* (
      record: Record,
      input: { readonly text: string; readonly description: string; readonly reason?: string },
    ) {
      const target = notifySession(record)
      if (!target) return
      const delivery = record.action.type === "prompt" ? record.action.delivery : undefined
      yield* sessions
        .synthetic({
          sessionID: target,
          text: input.text,
          description: input.description,
          delivery,
          metadata: {
            automation: {
              id: record.id,
              name: record.name,
              ...(input.reason !== undefined && { reason: input.reason }),
            },
          },
        })
        .pipe(
          Effect.catchTag("Session.NotFoundError", () => Effect.void),
          Effect.catchCause((cause) =>
            Cause.hasInterruptsOnly(cause)
              ? Effect.interrupt
              : Effect.logWarning("automation notice failed", {
                  automationID: record.id,
                  sessionID: target,
                  cause,
                }),
          ),
        )
    })

    const expireNotice = (record: Record) => {
      const runs = record.history.runCount
      const failed = record.history.failures
      const suffix = failed > 0 ? ` (${failed} consecutive failed)` : ""
      const parts = [
        `Automation "${record.name}" (${record.id}) expired after ${runs} ${runs === 1 ? "run" : "runs"}${suffix}.`,
      ]
      if (record.history.lastOutcome !== undefined) parts.push(`Last outcome: ${record.history.lastOutcome}.`)
      if (record.history.lastOutput !== undefined) parts.push(`Last output:\n${record.history.lastOutput}`)
      if (record.state !== null) parts.push(`Last state: ${JSON.stringify(record.state)}`)
      return AutomationCode.boundedOutput(parts.join("\n"))
    }

    const notifyExpired = Effect.fnUntraced(function* (record: Record) {
      if (record.onExpire !== "notify") return
      yield* notifySynthetic(record, {
        text: expireNotice(record),
        description: `Automation "${record.name}" expired`,
        reason: "expired",
      })
    })

    const notifyMaxFailures = Effect.fnUntraced(function* (record: Record) {
      const reason = `Reached maxFailures (${record.maxFailures ?? record.history.failures})${
        record.history.lastOutput ? `: ${record.history.lastOutput}` : ""
      }`
      yield* notifySynthetic(record, {
        text: AutomationCode.boundedOutput(pauseNotice(record, reason)),
        description: `Automation "${record.name}" paused`,
        reason: "maxFailures",
      })
    })

    const expireAndNotify = Effect.fnUntraced(function* (id: ID, now: number) {
      let expired = false
      const next = yield* apply(id, (current) => {
        const result = AutomationLifecycle.expire(current, now)
        expired = result !== undefined && current.schedule.lifecycle._tag === "Active"
        return result
      })
      if (expired && next) yield* notifyExpired(next)
      return next
    })

    const settleWith = Effect.fnUntraced(function* (
      record: Record,
      run: Run,
      outcome: AutomationLifecycle.Outcome,
      options?: { readonly deferExpireNotice?: boolean },
    ) {
      let expired = false
      let pausedForFailures = false
      const settled = yield* apply(record.id, (current) => {
        const next = AutomationLifecycle.settle(current, run, outcome)
        expired = next !== undefined && AutomationLifecycle.expiredBy(current, next, outcome.done === true)
        pausedForFailures =
          next !== undefined &&
          current.schedule.lifecycle._tag === "Active" &&
          next.schedule.lifecycle._tag === "Paused" &&
          outcome.failures === "count"
        return next
      })
      if (pausedForFailures && settled) yield* notifyMaxFailures(settled)
      if (expired && settled && !options?.deferExpireNotice) yield* notifyExpired(settled)
      return { record: settled, expired }
    })

    const settle = (record: Record, run: Run, outcome: AutomationLifecycle.Outcome) =>
      settleWith(record, run, outcome).pipe(Effect.map((result) => result.record))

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
      if (!notify || !paused) return paused
      yield* notifySynthetic(paused, {
        text: pauseNotice(paused, reason),
        description: `Automation "${paused.name}" paused`,
      })
      return paused
    })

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

    const promptTarget = Effect.fnUntraced(function* (record: Record, run: Run, to: Target) {
      if (to.session !== undefined) {
        const target = yield* existing(to.session)
        if (!target) return yield* new InvalidError({ reason: `Target session ${to.session} no longer exists` })
        if (target.projectID !== record.projectID)
          return yield* new InvalidError({ reason: `Target session ${to.session} moved to another project` })
        return target.id
      }

      // The child hangs off the creating Session, so a run needs that Session.
      const owner = record.sessionID === undefined ? undefined : yield* existing(record.sessionID)
      if (!owner)
        return yield* new InvalidError({ reason: "The session that created this automation no longer exists" })
      if (owner.projectID !== record.projectID)
        return yield* new InvalidError({ reason: "The session that created this automation moved to another project" })
      const target = yield* subagent(owner, to.subagent, undefined, to.model)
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
      return child.id
    })

    const codeFailed = Effect.fnUntraced(function* (
      record: Record,
      run: Run,
      now: number,
      outcome: Extract<AutomationCode.Outcome, { ok: false }>,
    ) {
      const ended = yield* Clock.currentTimeMillis
      // Preserve the diagnostic even when logs alone would fill the budget.
      const reason = outcome.output === undefined ? outcome.error : `${outcome.error}\n${outcome.output}`
      return yield* settle(record, run, {
        startedAt: now,
        ended,
        updated: ended,
        failures: "count",
        note: { lastOutcome: "failed", lastOutput: AutomationCode.boundedOutput(reason) },
      })
    })

    const runShell = Effect.fnUntraced(function* (
      record: Record,
      run: Run,
      action: Extract<Action, { type: "shell" }>,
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
        const launched = yield* settleWith(
          record,
          run,
          { ended: now, updated: now, ran: now },
          { deferExpireNotice: true },
        )
        yield* Deferred.succeed(admitted, undefined)
        let expiredNotified = false
        yield* Effect.gen(function* () {
          const ended = yield* (
            Result.isSuccess(started)
              ? limited(record.timeout, now, started.success, fail)
              : Effect.fail(started.failure)
          ).pipe(Effect.result)
          const captured = Result.isSuccess(ended) ? ShellResult.output(ended.success) : undefined
          const output = captured
            ? `Exit code: ${captured.exit ?? "unknown"}\n${captured.output}`
            : Result.isFailure(ended)
              ? ended.failure.message
              : ""
          const ok = captured?.exit === 0
          const at = yield* Clock.currentTimeMillis
          let pausedForFailures = false
          // A late completion must not replace a newer run's result or the reason the automation paused.
          const recorded = yield* apply(record.id, (current) => {
            if (current.schedule.lifecycle._tag === "Paused") return undefined
            const next = AutomationLifecycle.note(
              current,
              number,
              {
                lastOutcome: ok ? "fired" : "failed",
                lastOutput: AutomationCode.boundedOutput(output),
              },
              at,
              { failures: ok ? "reset" : "count", startedAt: now },
            )
            pausedForFailures =
              next !== undefined &&
              current.schedule.lifecycle._tag === "Active" &&
              next.schedule.lifecycle._tag === "Paused"
            return next
          })
          if (pausedForFailures && recorded) yield* notifyMaxFailures(recorded)
          if (launched.expired) {
            expiredNotified = true
            const finalRecord = recorded ?? launched.record
            if (finalRecord) yield* notifyExpired(finalRecord)
          }
        }).pipe(
          Effect.onInterrupt(() =>
            Effect.gen(function* () {
              if (!launched.expired || expiredNotified) return
              // Only notify if the row still exists (skip when interrupted by delete).
              const current = yield* find(record.id).pipe(
                Effect.catchTag("Automation.NotFoundError", () => Effect.undefined),
              )
              if (current) yield* notifyExpired(current)
            }),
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
        const complete = Effect.fnUntraced(function* (
          result: Completion,
          done = false,
          options?: { readonly deferExpireNotice?: boolean },
        ) {
          const ended = yield* Clock.currentTimeMillis
          return yield* settleWith(
            record,
            run,
            {
              ...result,
              note: { ...result.note, lastOutcome: late ? "late" : "fired" },
              startedAt: now,
              ended,
              updated: action.type === "code" ? ended : now,
              ran: now,
              done,
            },
            options,
          )
        })

        const admit = (
          sessionID: SessionSchema.ID,
          text: string,
          result: Completion,
          done = false,
          delivery?: SessionInbox.Delivery,
        ) => {
          // A code action's unsuffixed ID identifies its tool calls, not its returned prompt.
          const messageID = SessionMessage.ID.make(action.type === "code" ? `${id}_send` : id)
          let expiredRecord: Record | undefined
          return sessions
            .prompt(
              {
                sessionID,
                id: messageID,
                text,
                delivery: delivery ?? "steer",
                metadata: { automation: { id: record.id, name: record.name, run: number, dueAt, late } },
              },
              complete({ ...result, note: { ...result.note, lastMessageID: messageID } }, done, {
                deferExpireNotice: true,
              }).pipe(
                Effect.tap((settled) =>
                  Effect.sync(() => {
                    if (settled.expired) expiredRecord = settled.record
                  }),
                ),
                Effect.asVoid,
              ),
            )
            .pipe(
              // Deliver expiry notices outside sessions.prompt's uninterruptible durability mask.
              Effect.tap(() => (expiredRecord ? notifyExpired(expiredRecord) : Effect.void)),
            )
        }

        switch (action.type) {
          case "prompt": {
            const text = event ? AutomationEvent.prompt(action.prompt, event) : action.prompt
            // One oversized event is skipped, so the watch moves past it instead of stopping on it.
            if (event && Buffer.byteLength(text) > 32_768)
              return yield* settle(record, run, {
                startedAt: now,
                ended: now,
                updated: now,
                note: { lastOutcome: "skipped", lastOutput: "Event prompt exceeds 32 KiB" },
              })
            const target = yield* promptTarget(record, run, action.to)
            // Only an unchanging timer prompt can be coalesced. Re-wake it in case the first wake was lost.
            const last = record.history.lastMessageID
            if (!event && action.to.session && last && (yield* pending(last))) {
              yield* execution.wake(target)
              return yield* settle(record, run, {
                startedAt: now,
                ended: yield* Clock.currentTimeMillis,
                updated: now,
                note: { lastOutcome: "skipped" },
              })
            }
            return yield* admit(
              target,
              text,
              { failures: "reset", note: { lastOutput: deliverySummary(target, action.to.subagent) } },
              false,
              action.delivery,
            )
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
                api: codeModeApi,
                ...(record.timeout !== undefined && { timeout: record.timeout }),
                ...(event && { event: AutomationEvent.input(event) }),
              }).pipe(inDirectory(record.directory)),
            )
            if (!outcome.ok && outcome.unavailable)
              return yield* settle(record, run, {
                startedAt: now,
                ended: yield* Clock.currentTimeMillis,
                updated: now,
                note: { lastOutcome: "skipped", lastOutput: `skipped: ${outcome.error}` },
              })
            if (!outcome.ok) return yield* codeFailed(record, run, now, outcome)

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
                        deliverySummary(target, send.to?.subagent),
                        outcome.output,
                      ),
                    },
                  },
                  outcome.done,
                  send.delivery,
                ),
              ),
              Effect.result,
            )
            if (Result.isFailure(sent)) {
              const error = sent.failure
              if (error instanceof InvalidError || error instanceof FileSystem.DirectoryNotFoundError)
                return yield* error
              return yield* codeFailed(record, run, now, { ok: false, output: outcome.output, error: error.message })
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
      if (AutomationLifecycle.expire(record, now)) return yield* expireAndNotify(record.id, now)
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
      yield* running(record.id, runDue(record, run, now)).pipe(
        Effect.catchCause((cause) => {
          if (Cause.hasInterruptsOnly(cause)) return Effect.interrupt
          const error = Cause.squash(cause)
          // The folder (e.g. a removed worktree) is gone; pause rather than retrying every 5 minutes.
          if (error instanceof FileSystem.DirectoryNotFoundError)
            return pauseWith(record.id, run.runCount, now, `Directory no longer exists: ${error.directory}`)
          // Back off rather than retrying a failing run on every tick.
          return Effect.logWarning("automation failed to run", { automationID: record.id, cause }).pipe(
            Effect.andThen(
              Effect.gen(function* () {
                let pausedForFailures = false
                const deferred = yield* apply(record.id, (current) => {
                  const next = AutomationLifecycle.defer(
                    current,
                    run.runCount,
                    now + FAILED_RETRY,
                    { lastOutcome: "failed", lastOutput: error instanceof Error ? error.message : String(error) },
                    now,
                  )
                  pausedForFailures =
                    next !== undefined &&
                    current.schedule.lifecycle._tag === "Active" &&
                    next.schedule.lifecycle._tag === "Paused"
                  return next
                })
                if (pausedForFailures && deferred) yield* notifyMaxFailures(deferred)
              }),
            ),
          )
        }),
      )
    })

    /**
     * Starts each due automation that isn't already running here, without waiting for it. A run that never ends
     * holds only its own automation and one slot in its pool, so fast watches and prompts keep their schedule.
     */
    const startDue = Effect.fnUntraced(function* (from: number) {
      const due = yield* db
        .select({
          id: AutomationTable.id,
          actionType: sql<string | null>`json_extract(${AutomationTable.action}, '$.type')`,
          timeout: AutomationTable.timeout,
        })
        .from(AutomationTable)
        .where(eligibleAt(from))
        .orderBy(asc(AutomationTable.next_due_at))
        .all()
        .pipe(Effect.orDie)
      const started: Array<Fiber.Fiber<void>> = []
      for (const item of due) {
        if (manual.has(item.id) || FiberMap.hasUnsafe(runs, item.id)) continue
        started.push(
          yield* FiberMap.run(
            runs,
            item.id,
            poolFor(item.actionType, item.timeout).withPermit(runScheduled(item.id, from)).pipe(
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

    const expireWatch = (id: ID, now: number) => expireAndNotify(id, now)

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
                      startedAt: at,
                      ended: at,
                      updated: at,
                      failures: "count",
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
      action: ActionInput,
      zone: DateTime.TimeZone,
      now: number,
    ) {
      switch (trigger.type) {
        case "at": {
          const at = parseTime(trigger.at, zone, now)
          if (Option.isNone(at)) return yield* new InvalidError({ reason: `Invalid time: ${trigger.at}` })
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
          return {
            type: "prompt" as const,
            prompt: action.prompt,
            to,
            ...(action.delivery !== undefined && { delivery: action.delivery }),
          }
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
     * Validates and authorizes an automation's definition as create runs it. An update passes its `previous` record,
     * whose directory, project and, while the trigger is unchanged, zone it keeps. The schedule is left to
     * AutomationLifecycle, which applies the definition to the automation as it is when it's written.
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
      const config = yield* settings(directory).pipe(
        Effect.catchTag("FileSystem.DirectoryNotFoundError", missingDirectory),
      )
      if (!config.enabled) return yield* new DisabledError()
      const trigger = input.trigger
      const kept = previous !== undefined && isDeepStrictEqual(previous.schedule.trigger, trigger)
      const zone = yield* resolveZone(
        kept ? previous.tz : ((trigger.type === "event" ? undefined : trigger.tz) ?? config.timezone),
      )
      const authorizeWatch = Effect.fnUntraced(function* (trigger: Extract<Trigger, { type: "event" }>) {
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
          ? yield* authorizeWatch(trigger)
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
                onNone: () => Effect.fail(new InvalidError({ reason: `Invalid time: ${expires}` })),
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
      const onExpire = input.onExpire === undefined ? previous?.onExpire : input.onExpire
      const maxFailures =
        input.maxFailures === undefined
          ? previous?.maxFailures
          : input.maxFailures === false && previous !== undefined
            ? undefined
            : input.maxFailures
      if (
        maxFailures !== undefined &&
        (typeof maxFailures !== "number" || !Number.isInteger(maxFailures) || maxFailures < 1 || maxFailures > 100)
      )
        return yield* new InvalidError({
          reason: `Invalid maxFailures: ${maxFailures}. Use an integer from 1 to 100, or omit for no limit.`,
        })
      const projectID =
        previous?.projectID ?? owner?.projectID ?? (yield* projects.resolve(AbsolutePath.make(directory))).id
      const action = yield* resolveAction(input, owner, plan.trigger, directory, projectID, invocation).pipe(
        Effect.catchTag("FileSystem.DirectoryNotFoundError", missingDirectory),
      )
      const definition: AutomationLifecycle.Definition = {
        ...(owner !== undefined && { sessionID: owner.id }),
        name: input.name,
        tz: DateTime.zoneToString(zone),
        action,
        ...(timeout !== undefined && { timeout }),
        ...(expiresAt !== undefined && { expiresAt }),
        ...(onExpire !== undefined && { onExpire }),
        ...(maxFailures !== undefined && { maxFailures }),
        plan,
      }
      return { projectID, directory, definition, now }
    })

    return Service.of({
      create: Effect.fn("Automation.create")(function* (input, invocation) {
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
        return info(record)
      }),
      update: Effect.fn("Automation.update")(function* (input, invocation) {
        const record = yield* findVisible(input.id)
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
            onExpire: input.onExpire,
            maxFailures: input.maxFailures,
            timeout: input.timeout,
          },
          invocation,
          record,
        )
        const change = { ...prepared.definition, expires: input.expires, state: input.state }
        // prepare may have waited on a permission ask while a run settled, so the edit applies to the automation as
        // it is now.
        yield* transition(record.id, (current) =>
          AutomationLifecycle.expiresFirst(current, change, prepared.now)
            ? Effect.fail(new InvalidError({ reason: "The automation expires before it first runs" }))
            : Effect.succeed(AutomationLifecycle.edit(current, change, prepared.now)),
        )
        // The new row is written before the old watch closes, so the loop reopens it on the new trigger. An open watch
        // on the same trigger only moves its expiry.
        if (!isDeepStrictEqual(record.schedule.trigger, change.plan.trigger)) yield* FiberMap.remove(watches, record.id)
        const deadline = deadlines.get(record.id)
        if (deadline && input.expires !== undefined) yield* SubscriptionRef.set(deadline, change.expiresAt ?? null)
        yield* doorbell.open
        return info(yield* find(record.id))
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
        return (yield* readable(matching.filter((row) => shown.has(row.directory)))).map(info)
      }),
      get: Effect.fn("Automation.get")(function* (id, options) {
        return info(yield* findVisible(id, options?.projectID))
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
        const record = yield* findVisible(id)
        if (record.schedule.lifecycle._tag !== "Active")
          return yield* new InvalidError({ reason: "Resume the automation before running it" })
        const run = AutomationLifecycle.claim(record, AutomationLifecycle.ManualRun.make({}))
        // An event watch's action expects the event that triggered it.
        if (!run) return yield* new InvalidError({ reason: "An event automation runs only when its event arrives" })
        const now = yield* Clock.currentTimeMillis
        yield* runAction(record, run, now).pipe(
          Effect.catchCause((cause) => {
            if (Cause.hasInterruptsOnly(cause)) return Effect.interrupt
            const error = Cause.squash(cause)
            if (error instanceof FileSystem.DirectoryNotFoundError)
              return pauseWith(id, run.runCount, now, `Directory no longer exists: ${error.directory}`)
            return Effect.gen(function* () {
              let pausedForFailures = false
              const recorded = yield* apply(id, (current) => {
                if (current.schedule.lifecycle._tag !== "Active") return undefined
                const next = AutomationLifecycle.note(
                  current,
                  run.runCount,
                  {
                    lastOutcome: "failed",
                    lastOutput: AutomationCode.boundedOutput(error instanceof Error ? error.message : String(error)),
                  },
                  now,
                  { failures: "count", startedAt: now },
                )
                pausedForFailures = next !== undefined && next.schedule.lifecycle._tag === "Paused"
                return next
              })
              if (pausedForFailures && recorded) yield* notifyMaxFailures(recorded)
            })
          }),
        )
        return info(yield* find(id))
      }, exclusive),
      remove: Effect.fn("Automation.remove")(function* (id) {
        yield* findVisibleRow(id)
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
    CodeModeApi.node,
    Project.node,
    LocationServiceMap.node,
    Instance.node,
  ],
})
