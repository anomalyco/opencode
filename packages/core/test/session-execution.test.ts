import type { FileSystem } from "@opencode/core/filesystem"
import { describe, expect, test } from "bun:test"
import { AIError } from "@opencode/ai/effect"
import { Money } from "@opencode/schema/money"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Bus } from "@opencode/core/bus"
import { CodeModeAgents } from "@opencode/core/codemode/agents"
import { Instance } from "@opencode/core/instance/service"
import { Job } from "@opencode/core/job"
import { JobTable } from "@opencode/core/job/sql"
import { KV } from "@opencode/core/kv"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { makeLocationServiceMap } from "./fixture/location-service-map"
import type { LocationServices } from "@opencode/core/location-services"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionExecution } from "@opencode/core/session/execution"
import { CodeModeRepl } from "@opencode/core/codemode/repl"
import { CodeModeSnapshotFile } from "@opencode/core/codemode/snapshot-file"
import { CodeModeSnapshots } from "@opencode/core/codemode/snapshots"
import { SessionRestart } from "@opencode/core/session/execution/restart"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SessionDoorbell } from "@opencode/core/session/doorbell"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionRunner } from "@opencode/core/session/runner/index"
import { SessionInboxTable, SessionTable } from "@opencode/core/session/sql"
import { SessionStore } from "@opencode/core/session/store"
import { Shell } from "@opencode/core/shell"
import path from "node:path"
import { BlobStore } from "@opencode/core/blob-store"
import { Environments } from "@opencode/core/environments"
import { Environment } from "@opencode/core/environment/index"
import { FileAccess } from "@opencode/core/file-access"
import { Flag } from "@opencode/core/flag"
import { Location } from "@opencode/core/location"
import { Machines } from "@opencode/core/machine/machines"
import { Permission } from "@opencode/core/permission"
import { Tool } from "@opencode/core/tool"
import { VideoGeneration } from "@opencode/core/video-generation"
import { VideoID } from "@opencode/schema/generate"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { location } from "./fixture/location"
import { tmpdirScoped } from "./fixture/tmpdir"
import { Agent } from "@opencode/core/agent"
import { ID } from "@opencode/core/model"
import { Provider } from "@opencode/core/provider"
import { daemonShells } from "./fixture/shell-daemon"
import {
  Cause,
  Context,
  Deferred,
  Effect,
  Exit,
  Fiber,
  Layer,
  Logger,
  Option,
  Schedule,
  Schema,
  Scope,
  Stream,
} from "effect"
import { eq } from "drizzle-orm"
import { testEffect } from "./lib/effect"

const it = testEffect(
  AppNodeBuilder.build(
    LayerNode.group([
      Database.node,
      Bus.node,
      SessionStore.node,
      SessionInbox.node,
      Job.node,
      KV.node,
      CodeModeRepl.node,
      CodeModeSnapshotFile.node,
      Session.node,
    ]),
  ),
)

describe("SessionExecution lifecycle", () => {
  test("classifies success and typed failure terminals", () => {
    expect(SessionExecution.terminal(Exit.succeed(undefined))).toEqual({ type: "succeeded" })
    expect(
      SessionExecution.terminal(
        Exit.fail(
          new AIError({
            reason: new AIError.Network({ message: "Disconnected", transport: "http", operation: "request" }),
          }),
        ),
      ),
    ).toEqual({ type: "failed", error: { type: "provider.transport", message: "Disconnected" } })
  })

  test("defaults owner-scope interruption to shutdown and preserves explicit reasons", () => {
    const interrupted = Effect.runSyncExit(Effect.interrupt)
    expect(SessionExecution.terminal(interrupted)).toEqual({ type: "interrupted", reason: "shutdown" })
    expect(SessionExecution.terminal(interrupted, "user")).toEqual({ type: "interrupted", reason: "user" })
  })

  it.effect("resumes a directly driven child after execution teardown", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const store = yield* SessionStore.Service
      const parent = Session.ID.make("ses_recover_parent")
      const child = Session.ID.make("ses_recover_child")
      const idle = Session.ID.make("ses_recover_idle")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child, idle], { parent_id: parent })
      const scope = yield* Scope.fork(yield* Effect.scope)
      const running = yield* Deferred.make<void>()
      const before = yield* buildExecution(scope, () =>
        Deferred.succeed(running, undefined).pipe(Effect.andThen(Effect.never)),
      )
      yield* Context.get(before, SessionExecution.Service).resume(child).pipe(Effect.forkIn(scope))
      yield* Deferred.await(running)
      yield* Scope.close(scope, Exit.void)
      expect((yield* claims(database))[child]).toBe(true)

      const drained: Session.ID[] = []
      const resumed = yield* Deferred.make<void>()
      const after = yield* buildExecution(yield* Scope.fork(yield* Effect.scope), ({ sessionID }) =>
        Effect.sync(() => void drained.push(sessionID)).pipe(Effect.andThen(Deferred.succeed(resumed, undefined))),
      )
      const restart = Context.get(after, SessionRestart.Service)
      yield* restart.resumeSuspendedSessions
      expect((yield* store.context(child)).filter((message) => message.type === "synthetic")).toMatchObject([
        { metadata: { notice: "restart" } },
      ])
      yield* Deferred.await(resumed)
      yield* Context.get(after, SessionExecution.Service).awaitIdle(child)
      yield* restart.resumeSuspendedSessions
      expect(drained).toEqual([child])
      expect(yield* claims(database)).toEqual({ [parent]: false, [child]: false, [idle]: false })
    }),
  )

  it.effect("leaves a child parked when its parent is gone or its restart budget is exhausted", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const parent = Session.ID.make("ses_child_budget_parent")
      const exhausted = Session.ID.make("ses_child_budget_exhausted")
      const orphan = Session.ID.make("ses_child_budget_orphan")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [exhausted], { parent_id: parent, time_suspended: Date.now(), resume_attempts: 2 })
      yield* seedSessions(database, [orphan], { parent_id: Session.ID.make("ses_deleted"), time_suspended: Date.now() })
      const drained: Session.ID[] = []
      const context = yield* buildExecution(
        yield* Scope.fork(yield* Effect.scope),
        ({ sessionID }) => Effect.sync(() => void drained.push(sessionID)),
        { maxAttempts: 2 },
      )
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions
      yield* Effect.forEach([exhausted, orphan], Context.get(context, SessionExecution.Service).awaitIdle)
      expect(drained).toEqual([])
      expect(yield* claims(database)).toEqual({ [parent]: false, [exhausted]: false, [orphan]: false })
      expect(yield* attempts(database, exhausted)).toBe(0)
    }),
  )

  it.effect("claims at execution start, releases on completion, and preserves through teardown", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const interrupted = Session.ID.make("ses_claim_interrupted")
      const completed = Session.ID.make("ses_claim_completed")
      yield* seedSessions(database, [interrupted, completed])

      // Each drain signals once it runs; the claim commits before the drain starts.
      const interruptedRunning = yield* Deferred.make<void>()
      const completedRunning = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, ({ sessionID }) =>
        sessionID === completed
          ? Deferred.succeed(completedRunning, undefined).pipe(Effect.andThen(Deferred.await(release)))
          : Deferred.succeed(interruptedRunning, undefined).pipe(Effect.andThen(Effect.never)),
      )
      const execution = Context.get(context, SessionExecution.Service)
      const completedActive = execution.isActive(completed)
      expect(yield* completedActive).toBe(false)
      yield* execution.resume(interrupted).pipe(Effect.forkScoped)
      const completing = yield* execution.resume(completed).pipe(Effect.forkIn(scope))
      yield* Deferred.await(interruptedRunning)
      yield* Deferred.await(completedRunning)

      // The write-ahead claim exists WHILE the turns run — no shutdown hook involved.
      expect(yield* claims(database)).toEqual({ [interrupted]: true, [completed]: true })
      expect(yield* completedActive).toBe(true)
      expect(yield* execution.isActive(interrupted)).toBe(true)

      // A drain that finishes on its own releases its claim.
      yield* Deferred.succeed(release, undefined)
      yield* Fiber.join(completing)
      yield* execution.awaitIdle(completed)
      expect((yield* claims(database))[completed]).toBe(false)
      expect(yield* completedActive).toBe(false)
      expect(yield* execution.isActive(interrupted)).toBe(true)

      // Teardown interruption (graceful twin of an unclean death) preserves the claim
      // for the next server start.
      yield* Scope.close(scope, Exit.void)
      expect((yield* claims(database))[interrupted]).toBe(true)
      expect(yield* execution.isActive(interrupted)).toBe(false)
    }),
  )

  it.effect("a user interrupt releases the claim so the turn never resurrects", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const sessionID = Session.ID.make("ses_claim_user_cancel")
      yield* seedSessions(database, [sessionID])

      const draining = yield* Deferred.make<void>()
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, () =>
        Deferred.succeed(draining, undefined).pipe(Effect.andThen(Effect.never)),
      )
      const execution = Context.get(context, SessionExecution.Service)
      yield* execution.resume(sessionID).pipe(Effect.forkScoped)
      yield* Deferred.await(draining)
      expect((yield* claims(database))[sessionID]).toBe(true)

      expect(yield* execution.interrupt(sessionID)).toBeTrue()
      yield* execution.awaitIdle(sessionID)
      expect((yield* claims(database))[sessionID]).toBe(false)
    }),
  )

  it.effect("a drain that stops itself for the user (a declined tool call) releases the claim", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const sessionID = Session.ID.make("ses_claim_declined")
      yield* seedSessions(database, [sessionID])

      const drained: Session.ID[] = []
      const context = yield* buildExecution(yield* Scope.fork(yield* Effect.scope), (input) =>
        Effect.sync(() => void drained.push(input.sessionID)).pipe(
          Effect.andThen(input.stopReason?.("user") ?? Effect.void),
          Effect.andThen(Effect.interrupt),
        ),
      )
      const execution = Context.get(context, SessionExecution.Service)
      yield* execution.resume(sessionID).pipe(Effect.exit)
      yield* execution.awaitIdle(sessionID)
      expect((yield* claims(database))[sessionID]).toBe(false)

      // Nothing is left for the next server start to resume.
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions
      yield* execution.awaitIdle(sessionID)
      expect(drained).toEqual([sessionID])
    }),
  )

  it.effect("tells the drain once the user stopped it", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const sessionID = Session.ID.make("ses_interruption_user")
      yield* seedSessions(database, [sessionID])
      const draining = yield* Deferred.make<(() => string | undefined) | undefined>()
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, (input) =>
        Deferred.succeed(draining, input.interruption).pipe(Effect.andThen(Effect.never)),
      )
      const execution = Context.get(context, SessionExecution.Service)
      yield* execution.resume(sessionID).pipe(Effect.forkScoped)
      const reason = yield* Deferred.await(draining)
      // Teardown interrupts without a reason, so only a user's stop reads as one.
      expect(reason?.()).toBeUndefined()
      yield* execution.interrupt(sessionID)
      expect(reason?.()).toBe("user")
      yield* execution.awaitIdle(sessionID)
    }),
  )

  it.effect("reports an idle interrupt as a no-op", () =>
    Effect.gen(function* () {
      const sessionID = Session.ID.make("ses_idle_cancel")
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, () => Effect.never)
      const execution = Context.get(context, SessionExecution.Service)

      expect(yield* execution.interrupt(sessionID)).toBeFalse()
      expect(yield* execution.active).not.toContain(sessionID)
      expect(yield* execution.isActive(sessionID)).toBe(false)
    }),
  )

  it.effect("does not resume a user-cancelled background child whose notification was not admitted", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const parent = Session.ID.make("ses_cancelled_background_parent")
      const child = Session.ID.make("ses_cancelled_background_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent })

      const running = yield* Deferred.make<void>()
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const jobs = yield* Job.make.pipe(Scope.provide(scope))
      const context = yield* buildExecution(
        scope,
        () => Deferred.succeed(running, undefined).pipe(Effect.andThen(Effect.never)),
        undefined,
        jobs,
      )
      const execution = Context.get(context, SessionExecution.Service)
      yield* jobs.start({
        id: child,
        type: "subagent",
        recovery: {
          kind: "subagent",
          parentSessionID: parent,
          childSessionID: child,
          agent: "general",
          description: "Cancelled inspection",
        },
        run: execution.resume(child).pipe(Effect.as("unused")),
      })
      yield* jobs.background(child)
      yield* Deferred.await(running)
      expect(yield* execution.interrupt(child)).toBeTrue()
      yield* execution.awaitIdle(child)
      expect(yield* claims(database)).toEqual({ [parent]: false, [child]: false })
      // Wave 2 reports a user cancel as soon as the busy period settles and acknowledges it.
      const immediate = (yield* SessionInbox.list(database.db, parent)).find((item) => item.type === "synthetic")
      expect(immediate).toMatchObject({
        payload: { text: expect.stringContaining("Subagent cancelled"), metadata: { state: "cancelled" } },
      })
      expect(yield* jobs.pendingBackground).toEqual([])
      yield* Scope.close(scope, Exit.void)

      // Reproduce a crash after the terminal commit but before admission: the child is idle,
      // the admitted notice is gone, and only the durable marker remains.
      if (!immediate) return yield* Effect.die("cancelled report missing")
      yield* database.db
        .delete(SessionInboxTable)
        .where(eq(SessionInboxTable.id, immediate.id))
        .run()
        .pipe(Effect.orDie)
      yield* database.db
        .insert(JobTable)
        .values({
          notification_id: immediate.id,
          id: child,
          session_id: parent,
          child_session_id: child,
          kind: "subagent",
          title: "Cancelled inspection",
          status: "cancelled",
          recovery: {
            kind: "subagent",
            parentSessionID: parent,
            childSessionID: child,
            agent: "general",
            description: "Cancelled inspection",
          },
        })
        .run()
        .pipe(Effect.orDie)

      const restartedScope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(restartedScope, Exit.void))
      const restartedJobs = yield* Job.make.pipe(Scope.provide(restartedScope))
      const drained: Session.ID[] = []
      const restarted = yield* buildExecution(
        restartedScope,
        ({ sessionID }) => Effect.sync(() => void drained.push(sessionID)),
        undefined,
        restartedJobs,
      )
      yield* Context.get(restarted, SessionRestart.Service).resumeSuspendedSessions
      yield* Context.get(restarted, SessionExecution.Service).awaitIdle(parent)
      expect(drained).toEqual([parent])
      expect(yield* SessionInbox.list(database.db, parent)).toMatchObject([
        { payload: { text: expect.stringContaining("Subagent cancelled"), metadata: { state: "cancelled" } } },
      ])
      expect(yield* restartedJobs.pendingBackground).toEqual([])
    }),
  )

  it.effect("settles a subagent a declined permission interrupted instead of treating it as a shutdown", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const parent = Session.ID.make("ses_declined_child_parent")
      const child = Session.ID.make("ses_declined_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent })

      const started = yield* Deferred.make<void>()
      const declined = yield* Deferred.make<void>()
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const jobs = yield* Job.make.pipe(Scope.provide(scope))
      const context = yield* buildExecution(
        scope,
        (input) =>
          // SessionStep records the stop a decline causes before it interrupts the step.
          Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Deferred.await(declined)),
            Effect.andThen(input.stopReason?.("user") ?? Effect.void),
            Effect.andThen(Effect.interrupt),
          ),
        undefined,
        jobs,
      )
      const execution = Context.get(context, SessionExecution.Service)
      yield* jobs.start({
        id: child,
        type: "subagent",
        recovery: {
          kind: "subagent",
          parentSessionID: parent,
          childSessionID: child,
          agent: "general",
          description: "Declined inspection",
        },
        run: execution.resume(child).pipe(Effect.as("unused")),
      })
      yield* Deferred.await(started)
      yield* jobs.background(child)
      expect((yield* claims(database))[child]).toBe(true)

      yield* Deferred.succeed(declined, undefined)
      yield* execution.awaitIdle(child)
      yield* jobs.wait({ id: child })

      // The parent must still learn the child stopped, and no durable row may stay running.
      expect(yield* SessionInbox.list(database.db, parent)).toMatchObject([
        { payload: { text: expect.stringContaining("Subagent cancelled"), metadata: { state: "cancelled" } } },
      ])
      expect(yield* jobs.pendingBackground).toEqual([])
      expect((yield* claims(database))[child]).toBe(false)
    }),
  )

  it.effect("honors a job cancellation persisted before its child could release the claim", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const parent = Session.ID.make("ses_cancel_parent")
      const child = Session.ID.make("ses_cancel_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, time_suspended: Date.now(), resume_attempts: 1 })
      yield* jobs.start({
        id: child,
        type: "subagent",
        recovery: {
          kind: "subagent",
          childSessionID: child,
          parentSessionID: parent,
          agent: "general",
          description: "Inspect",
        },
        background: true,
        run: Effect.never,
      })
      yield* jobs.cancel(child)
      const scope = yield* Scope.fork(yield* Effect.scope)
      const restarted = yield* Job.make.pipe(Scope.provide(scope))
      const drained: Session.ID[] = []
      const context = yield* buildExecution(
        scope,
        ({ sessionID }) => Effect.sync(() => void drained.push(sessionID)),
        undefined,
        restarted,
      )
      const restart = Context.get(context, SessionRestart.Service)
      yield* restart.resumeSuspendedSessions
      yield* Context.get(context, SessionExecution.Service).awaitIdle(parent)
      yield* restart.resumeSuspendedSessions
      expect(drained).toEqual([parent])
      expect(yield* SessionInbox.list(database.db, parent)).toMatchObject([
        { payload: { metadata: { state: "cancelled" } } },
      ])
      expect((yield* claims(database))[child]).toBe(false)
      expect(yield* attempts(database, child)).toBe(0)
    }),
  )

  it.effect("starts every claimed execution without waiting for earlier drains to finish", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const sessionIDs = Array.from({ length: 5 }, (_, index) => Session.ID.make(`ses_resume_concurrent_${index}`))
      yield* seedSessions(database, sessionIDs, { time_suspended: Date.now() })

      const fourStarted = yield* Deferred.make<void>()
      const started: Session.ID[] = []
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, ({ sessionID }) =>
        Effect.sync(() => {
          started.push(sessionID)
          if (started.length === 4) Deferred.doneUnsafe(fourStarted, Effect.void)
        }).pipe(Effect.andThen(Effect.never)),
      )
      const execution = Context.get(context, SessionExecution.Service)
      const restart = Context.get(context, SessionRestart.Service)
      yield* restart.resumeSuspendedSessions.pipe(Effect.forkIn(scope))
      yield* Deferred.await(fourStarted)

      expect([...(yield* execution.active)].toSorted()).toEqual(sessionIDs.toSorted())
    }),
  )

  it.effect("resumes each claimed Session at most once", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const bus = yield* Bus.Service
      const first = Session.ID.make("ses_resume_first")
      const second = Session.ID.make("ses_resume_second")
      yield* seedSessions(database, [first, second], { time_suspended: Date.now() })

      const drained: string[] = []
      const bothDraining = yield* Deferred.make<void>()
      const continued: SessionEvent.Synthetic[] = []
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, ({ sessionID }) =>
        Effect.sync(() => {
          drained.push(sessionID)
          if (drained.length === 2) Deferred.doneUnsafe(bothDraining, Effect.void)
        }),
      )
      const execution = Context.get(context, SessionExecution.Service)
      const restart = Context.get(context, SessionRestart.Service)
      yield* bus.project(SessionEvent.Synthetic, (event) => Effect.sync(() => void continued.push(event)))

      // The sweep forks resumed drains, so completion is observed through the executions.
      yield* restart.resumeSuspendedSessions
      yield* Deferred.await(bothDraining)
      yield* Effect.forEach([first, second], execution.awaitIdle, { discard: true })
      expect(drained.toSorted()).toEqual([first, second])
      expect(continued.map((event) => event.data).toSorted((a, b) => a.sessionID.localeCompare(b.sessionID))).toEqual(
        [first, second].map((sessionID) => ({
          sessionID,
          text: "The server restarted while you were working. Continue from where you left off without repeating completed work.",
          description: "Continuing after restart",
          metadata: { notice: "restart" },
        })),
      )
      // Drains completed naturally, so claims are released and counters reset.
      expect(yield* claims(database)).toEqual({ [first]: false, [second]: false })
      expect(yield* attempts(database, first)).toBe(0)

      yield* restart.resumeSuspendedSessions
      expect(drained.length).toBe(2)
      expect(continued.length).toBe(2)
      yield* Scope.close(scope, Exit.void)
    }),
  )

  it.effect("keeps a queued prompt parked while restart continues the interrupted turn", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const sessionID = Session.ID.make("ses_resume_queued")
      yield* seedSessions(database, [sessionID], { time_suspended: Date.now() })
      yield* seedInbox(database, sessionID, ["queue"])

      const drains: Array<{ at?: SessionRunner.Position; promotable?: SessionInbox.Promotable }> = []
      const drained = yield* Deferred.make<void>()
      const context = yield* buildExecution(yield* Scope.fork(yield* Effect.scope), (input) =>
        Effect.sync(() => void drains.push({ at: input.at, promotable: input.promotable })).pipe(
          Effect.andThen(Deferred.succeed(drained, undefined)),
        ),
      )
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions
      yield* Deferred.await(drained)
      yield* Context.get(context, SessionExecution.Service).awaitIdle(sessionID)

      // Entering mid-turn reaches only steers and a queued control, so the queued prompt waits
      // for the turn's idle boundary instead of joining the continuation.
      expect(drains).toEqual([{ at: { _tag: "Continue", step: 1 }, promotable: "input" }])
    }),
  )

  it.effect("terminalizes a turn that exhausts its resume budget instead of crash-looping", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const bus = yield* Bus.Service
      const sessionID = Session.ID.make("ses_resume_exhausted")
      // A claim from a dead process, already resumed twice without completing.
      yield* seedSessions(database, [sessionID], { time_suspended: Date.now(), resume_attempts: 2 })

      const drained: string[] = []
      const failures: SessionEvent.Execution.Failed[] = []
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, ({ sessionID: id }) => Effect.sync(() => void drained.push(id)), {
        maxAttempts: 2,
      })
      const restart = Context.get(context, SessionRestart.Service)
      yield* bus.project(SessionEvent.Execution.Failed, (event) => Effect.sync(() => void failures.push(event)))

      yield* restart.resumeSuspendedSessions
      expect(drained).toEqual([])
      expect(failures.map((event) => event.data.error.type)).toEqual(["aborted"])
      // The terminal released the claim and reset the counter atomically.
      expect(yield* claims(database)).toEqual({ [sessionID]: false })
      expect(yield* attempts(database, sessionID)).toBe(0)
    }),
  )

  it.effect("counts every resume durably and never consumes the claim it recovers", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const sessionID = Session.ID.make("ses_resume_counted")
      yield* seedSessions(database, [sessionID], { time_suspended: Date.now() })

      const draining = yield* Deferred.make<void>()
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      // The drain never terminalizes (mirrors a process that will die mid-turn).
      const context = yield* buildExecution(scope, () =>
        Deferred.succeed(draining, undefined).pipe(Effect.andThen(Effect.never)),
      )
      const restart = Context.get(context, SessionRestart.Service)
      yield* restart.resumeSuspendedSessions.pipe(Effect.forkIn(scope))
      yield* Deferred.await(draining)

      // The attempt is durable before the drain runs, and the claim is held
      // throughout: a crash anywhere in the resume path leaves both intact.
      expect(yield* attempts(database, sessionID)).toBe(1)
      expect((yield* claims(database))[sessionID]).toBe(true)

      // Teardown (a graceful shutdown's interrupt) preserves both, so the next
      // boot counts attempt 2 against the same turn.
      yield* Scope.close(scope, Exit.void)
      expect((yield* claims(database))[sessionID]).toBe(true)
      expect(yield* attempts(database, sessionID)).toBe(1)
    }),
  )

  it.effect("the sweep leaves Sessions already draining in this process untouched", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const bus = yield* Bus.Service
      const sessionID = Session.ID.make("ses_resume_local_active")
      yield* seedSessions(database, [sessionID])

      const draining = yield* Deferred.make<void>()
      const continued: SessionEvent.Synthetic[] = []
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, () =>
        Deferred.succeed(draining, undefined).pipe(Effect.andThen(Effect.never)),
      )
      const execution = Context.get(context, SessionExecution.Service)
      const restart = Context.get(context, SessionRestart.Service)
      yield* bus.project(SessionEvent.Synthetic, (event) => Effect.sync(() => void continued.push(event)))

      // A live local turn holds a claim; the sweep must not count, continue, or terminalize it.
      yield* execution.resume(sessionID).pipe(Effect.forkScoped)
      yield* Deferred.await(draining)
      yield* restart.resumeSuspendedSessions

      expect(continued).toEqual([])
      expect(yield* attempts(database, sessionID)).toBe(0)
      expect((yield* claims(database))[sessionID]).toBe(true)
    }),
  )
})

describe("SessionRestart background recovery", () => {
  it.effect("keeps shell owners idle until a user prompt delivers recovered notices exactly once", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const store = yield* SessionStore.Service
      const jobs = yield* Job.Service
      const bus = yield* Bus.Service
      const parent = Session.ID.make("ses_background_recovery_parent")
      const child = Session.ID.make("ses_background_recovery_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent })
      yield* seedBackground(jobs, parent, [
        { id: "sh_background_orphan", shellID: "sh_background_orphan", command: "sleep 60" },
      ])
      yield* seedBackground(jobs, child, [{ id: "call-child-shell", shellID: "sh_child_orphan", command: "sleep 30" }])

      expect(yield* store.listSuspended()).toEqual([])
      expect(yield* jobs.pendingBackground).toHaveLength(2)

      const drained: Session.ID[] = []
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const restarted = yield* Job.make.pipe(Effect.provideService(Scope.Scope, scope))
      const context = yield* buildExecution(
        scope,
        ({ sessionID }) =>
          Effect.sync(() => void drained.push(sessionID)).pipe(
            Effect.andThen(SessionInbox.promote(database.db, bus, sessionID, "steer")),
            Effect.asVoid,
          ),
        undefined,
        restarted,
      )
      const restart = Context.get(context, SessionRestart.Service)
      const execution = Context.get(context, SessionExecution.Service)
      yield* restart.resumeSuspendedSessions
      yield* Effect.forEach([parent, child], execution.awaitIdle, { discard: true })

      expect(drained).toEqual([])
      expect(yield* SessionInbox.list(database.db, parent)).toHaveLength(1)
      expect(yield* SessionInbox.list(database.db, child)).toHaveLength(1)
      expect(yield* restarted.pendingBackground).toEqual([])
      yield* restart.resumeSuspendedSessions
      expect(drained).toEqual([])
      expect(yield* SessionInbox.list(database.db, parent)).toHaveLength(1)
      expect(yield* SessionInbox.list(database.db, child)).toHaveLength(1)

      yield* seedInbox(database, parent, ["steer"])
      yield* seedInbox(database, child, ["steer"])
      yield* execution.wake(parent)
      yield* execution.wake(child)
      yield* Effect.forEach([parent, child], execution.awaitIdle, { discard: true })
      expect(drained.toSorted()).toEqual([parent, child].toSorted())
      expect((yield* store.context(parent)).filter((message) => message.type === "synthetic")).toMatchObject([
        {
          type: "synthetic",
          description: "sleep 60",
          text: expect.stringContaining("server restarted"),
          metadata: {
            source: "shell",
            jobID: "sh_background_orphan",
            shellID: "sh_background_orphan",
            state: "cancelled",
          },
        },
      ])
      expect((yield* store.context(child)).filter((message) => message.type === "synthetic")).toMatchObject([
        {
          type: "synthetic",
          metadata: {
            source: "shell",
            jobID: "call-child-shell",
            shellID: "sh_child_orphan",
            state: "cancelled",
          },
        },
      ])
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])
      expect(yield* SessionInbox.list(database.db, child)).toEqual([])
      expect(yield* claims(database)).toEqual({ [parent]: false, [child]: false })
      expect(yield* restarted.pendingBackground).toEqual([])

      yield* restart.resumeSuspendedSessions
      expect(drained).toHaveLength(2)
      expect((yield* store.context(parent)).filter((message) => message.type === "synthetic")).toHaveLength(1)
      expect((yield* store.context(child)).filter((message) => message.type === "synthetic")).toHaveLength(1)
    }),
  )

  it.live("counts a suspended parent's restart attempt before its shell-woken child can wake it", () =>
    Effect.gen(function* () {
      const db = yield* Database.Service
      const jobs = yield* Job.Service
      const parent = Session.ID.make("ses_shell_wake_budget_parent")
      const child = Session.ID.make("ses_shell_wake_budget_child")
      yield* seedSessions(db, [parent], { time_suspended: Date.now(), resume_attempts: 1 })
      yield* seedSessions(db, [child], { parent_id: parent })
      const daemon = yield* daemonShells()
      const [finished, other] = yield* daemon.withShell("/project", (shell) =>
        Effect.all([
          shell.create({ shell: "/bin/sh", command: "finished", cwd: "/tmp" }),
          shell.create({ shell: "/bin/sh", command: "still running", cwd: "/tmp" }),
        ]),
      )
      yield* seedBackground(jobs, child, [{ id: finished.id, shellID: finished.id, command: "finished" }])
      yield* seedBackground(jobs, parent, [{ id: other.id, shellID: other.id, command: "still running" }])
      daemon.daemon.exit(1, 0)
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const restarted = yield* Job.make.pipe(Scope.provide(scope))
      const shell = yield* daemon.openShell("/project").pipe(Scope.provide(scope))
      const store = yield* SessionStore.Service
      const firstRootDrain = yield* Deferred.make<number | undefined>()
      const bus = yield* Bus.Service
      const context = yield* buildExecution(
        scope,
        ({ sessionID }) =>
          Effect.gen(function* () {
            yield* SessionInbox.promote(db.db, bus, sessionID, "steer")
            if (sessionID === parent) {
              yield* Deferred.succeed(firstRootDrain, yield* attempts(db, parent))
              return
            }
            const assistantMessageID = SessionMessage.ID.create()
            yield* bus.publish(SessionEvent.Step.Started, {
              sessionID,
              assistantMessageID,
              agent: Agent.ID.make("build"),
              model: { id: ID.make("fake-model"), providerID: Provider.ID.make("fake") },
              started: 0,
            })
            yield* bus.publish(SessionEvent.Text.Started, { sessionID, assistantMessageID, ordinal: 1 })
            yield* bus.publish(SessionEvent.Text.Ended, {
              sessionID,
              assistantMessageID,
              ordinal: 1,
              text: "Shell done",
            })
            yield* bus.publish(SessionEvent.Step.Ended, {
              sessionID,
              assistantMessageID,
              finish: "stop",
              cost: Money.USD.make(0),
              tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
            })
          }),
        { maxAttempts: 2 },
        restarted,
        {
          ...shell,
          // If the finished shell already woke its child, let that drain settle mid-sweep.
          get: (id) =>
            id === other.id ? execution.awaitIdle(child).pipe(Effect.andThen(shell.get(id))) : shell.get(id),
        },
      )
      const execution: SessionExecution.Interface = Context.get(context, SessionExecution.Service)
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions
      expect(yield* Deferred.await(firstRootDrain)).toBe(2)
      yield* execution.awaitIdle(child)
      yield* execution.awaitIdle(parent)
      expect((yield* store.context(parent)).filter((message) => message.type === "synthetic")).toMatchObject([
        { metadata: { notice: "restart" } },
        { metadata: { source: "subagent", childID: child } },
      ])
    }),
  )

  it.live("watches shell jobs whose commands survived the restart", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const store = yield* SessionStore.Service
      const jobs = yield* Job.Service
      const bus = yield* Bus.Service
      const parent = Session.ID.make("ses_background_shell_survived")
      yield* seedSessions(database, [parent])
      const daemon = yield* daemonShells()
      const before = yield* daemon.withShell("/project", (shell) =>
        Effect.gen(function* () {
          const running = yield* shell.create({ shell: "/bin/sh", command: "running", cwd: "/tmp" })
          const finished = yield* shell.create({ shell: "/bin/sh", command: "finished", cwd: "/tmp" })
          return { running, finished }
        }),
      )
      yield* seedBackground(jobs, parent, [
        { id: before.running.id, shellID: before.running.id, command: "running" },
        { id: before.finished.id, shellID: before.finished.id, command: "finished" },
      ])
      // The finished command ended while no server watched it.
      daemon.daemon.output(2, "done\n")
      daemon.daemon.exit(2, 0)

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const restarted = yield* Job.make.pipe(Effect.provideService(Scope.Scope, scope))
      const shell = yield* daemon.openShell("/project").pipe(Effect.provideService(Scope.Scope, scope))
      const context = yield* buildExecution(
        scope,
        ({ sessionID }) => SessionInbox.promote(database.db, bus, sessionID, "steer").pipe(Effect.asVoid),
        undefined,
        restarted,
        shell,
      )
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions

      const notices = Effect.gen(function* () {
        return (yield* store.context(parent)).filter(
          (message) => message.type === "synthetic" && message.metadata?.source === "shell",
        )
      })
      while ((yield* notices).length < 1) yield* Effect.sleep(5)
      expect(yield* notices).toMatchObject([
        {
          text: expect.stringContaining("done"),
          metadata: { source: "shell", shellID: before.finished.id, state: "completed", exit: 0 },
        },
      ])
      expect((yield* restarted.get(before.running.id))?.status).toBe("running")
      expect((yield* restarted.pendingBackground).map((item) => item.id)).toEqual([before.running.id])

      daemon.daemon.exit(1, 2)
      while ((yield* notices).length < 2) yield* Effect.sleep(5)
      expect((yield* notices)[1]).toMatchObject({
        text: expect.stringContaining("Exit code: 2"),
        metadata: { source: "shell", shellID: before.running.id, state: "completed", exit: 2 },
      })
      expect(yield* restarted.pendingBackground).toEqual([])
    }),
  )

  it.live("settles a shell call a killed server left running as moved to the background", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const store = yield* SessionStore.Service
      const bus = yield* Bus.Service
      const parent = Session.ID.make("ses_background_shell_killed")
      yield* seedSessions(database, [parent], { time_suspended: Date.now() })
      const assistantMessageID = SessionMessage.ID.create()
      yield* bus.publish(SessionEvent.Step.Started, {
        sessionID: parent,
        assistantMessageID,
        agent: Agent.ID.make("build"),
        model: { id: ID.make("fake-model"), providerID: Provider.ID.make("fake") },
        started: 0,
      })
      yield* bus.publish(SessionEvent.Tool.Input.Started, {
        sessionID: parent,
        assistantMessageID,
        id: "call-shell",
        name: "shell",
      })
      yield* bus.publish(SessionEvent.Tool.Called, {
        sessionID: parent,
        assistantMessageID,
        id: "call-shell",
        input: { command: "sleep 60" },
        executed: false,
      })
      const daemon = yield* daemonShells()
      const info = yield* daemon.withShell("/project", (shell) =>
        shell.create({
          shell: "/bin/sh",
          command: "sleep 60",
          cwd: "/tmp",
          timeout: 120_000,
          waited: true,
          toolCall: { sessionID: parent, assistantMessageID, callID: "call-shell" },
        }),
      )
      // A call waits on it, so its deadline is not kept: taking it over never times it out.
      expect(daemon.daemon.processes[0]?.pipe?.metadata).not.toHaveProperty("timeoutDeadline")

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const restarted = yield* Job.make.pipe(Effect.provideService(Scope.Scope, scope))
      const shell = yield* daemon.openShell("/project").pipe(Effect.provideService(Scope.Scope, scope))
      const context = yield* buildExecution(
        scope,
        ({ sessionID }) => SessionInbox.promote(database.db, bus, sessionID, "steer").pipe(Effect.asVoid),
        undefined,
        restarted,
        shell,
      )
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions

      const [assistant] = (yield* store.context(parent)).filter((message) => message.type === "assistant")
      expect(assistant?.type === "assistant" ? assistant.content : []).toMatchObject([
        {
          type: "tool",
          id: "call-shell",
          state: {
            status: "completed",
            content: [
              {
                type: "text",
                text: `Command moved to the background (shell ID: ${info.id}).\nPID: ${info.pid}\nOutput is streaming to: ${info.file}`,
              },
              { type: "text" },
            ],
          },
        },
      ])
      expect((yield* restarted.get(info.id))?.status).toBe("running")
      expect(daemon.signals(1)).toEqual([])

      daemon.daemon.exit(1, 0)
      const notices = Effect.gen(function* () {
        return (yield* store.context(parent)).filter(
          (message) => message.type === "synthetic" && message.metadata?.source === "shell",
        )
      })
      while ((yield* notices).length < 1) yield* Effect.sleep(5)
      expect((yield* notices)[0]).toMatchObject({ metadata: { source: "shell", shellID: info.id, state: "completed" } })
    }),
  )

  for (const exited of [false, true])
    it.live(
      `reattaches once a ${exited ? "finished" : "running"} shell a killed server backgrounded without settling its call`,
      () =>
        Effect.gen(function* () {
          const database = yield* Database.Service
          const store = yield* SessionStore.Service
          const bus = yield* Bus.Service
          const jobs = yield* Job.Service
          const parent = Session.ID.make(`ses_background_shell_unsettled_${exited}`)
          yield* seedSessions(database, [parent], { time_suspended: Date.now() })
          const assistantMessageID = yield* seedShellCall(bus, parent, "call-shell")
          const daemon = yield* daemonShells()
          const info = yield* daemon.withShell("/project", (shell) =>
            shell.create({
              shell: "/bin/sh",
              command: "work",
              cwd: "/tmp",
              waited: true,
              toolCall: { sessionID: parent, assistantMessageID, callID: "call-shell" },
            }),
          )
          // The old server persisted the background job, then died before the step recorded the call's result.
          yield* seedBackground(jobs, parent, [{ id: info.id, shellID: info.id, command: "work" }])
          const [row] = yield* jobs.pendingBackground
          if (exited) {
            daemon.daemon.output(1, "finished output\n")
            daemon.daemon.exit(1, 0)
          }

          const scope = yield* Scope.make()
          yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
          const restarted = yield* Job.make.pipe(Effect.provideService(Scope.Scope, scope))
          const shell = yield* daemon.openShell("/project").pipe(Effect.provideService(Scope.Scope, scope))
          const context = yield* buildExecution(
            scope,
            ({ sessionID }) => SessionInbox.promote(database.db, bus, sessionID, "steer").pipe(Effect.asVoid),
            undefined,
            restarted,
            shell,
          )
          yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions

          expect(yield* shellCallState(store, parent)).toMatchObject({ status: "completed" })
          const notices = shellNotices(store, parent)
          // A finished command's result is admitted during recovery, before any session resumes.
          if (exited)
            expect((yield* SessionInbox.list(database.db, parent)).length + (yield* notices).length).toBeGreaterThan(0)
          if (!exited) {
            expect((yield* restarted.pendingBackground).map((item) => item.notificationID)).toEqual([
              row?.notificationID,
            ])
            daemon.daemon.exit(1, 0)
          }
          while ((yield* notices).length < 1) yield* Effect.sleep(5)
          yield* Effect.sleep(50)
          expect(yield* notices).toMatchObject([{ id: row?.notificationID, metadata: { shellID: info.id } }])
          if (exited) expect(yield* notices).toMatchObject([{ text: expect.stringContaining("finished output") }])
          expect(yield* restarted.pendingBackground).toEqual([])
        }),
    )

  it.live("settles a recovered child's unsettled shell call before the child resumes", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const store = yield* SessionStore.Service
      const bus = yield* Bus.Service
      const jobs = yield* Job.Service
      const parent = Session.ID.make("ses_background_shell_child_parent")
      const child = Session.ID.make("ses_background_shell_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, time_suspended: Date.now() })
      yield* jobs.start({
        id: child,
        type: "subagent",
        recovery: {
          kind: "subagent",
          parentSessionID: parent,
          childSessionID: child,
          agent: "explore",
          description: "Inspect recovery",
        },
        run: Effect.never,
      })
      yield* jobs.background(child)
      const assistantMessageID = yield* seedShellCall(bus, child, "call-child-shell")
      const daemon = yield* daemonShells()
      const info = yield* daemon.withShell("/project", (shell) =>
        shell.create({
          shell: "/bin/sh",
          command: "child work",
          cwd: "/tmp",
          waited: true,
          toolCall: { sessionID: child, assistantMessageID, callID: "call-child-shell" },
        }),
      )

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const restarted = yield* Job.make.pipe(Effect.provideService(Scope.Scope, scope))
      const shell = yield* daemon.openShell("/project").pipe(Effect.provideService(Scope.Scope, scope))
      const seen = yield* Deferred.make<unknown>()
      const context = yield* buildExecution(
        scope,
        ({ sessionID }) =>
          sessionID === child
            ? shellCallState(store, child).pipe(Effect.flatMap((state) => Deferred.succeed(seen, state)))
            : Effect.void,
        undefined,
        restarted,
        shell,
      )
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions
      expect(yield* Deferred.await(seen).pipe(Effect.timeout("2 seconds"))).toMatchObject({ status: "completed" })
      expect((yield* restarted.get(info.id))?.status).toBe("running")
      // Cancelling a reattached job stops its command.
      yield* restarted.cancel(info.id)
      while (daemon.signals(1).length === 0) yield* Effect.sleep(5)
      expect(daemon.signals(1)).toEqual(["SIGTERM"])
    }),
  )

  it.live("stops and releases a dead worker's Code Mode shells", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const store = yield* SessionStore.Service
      const jobs = yield* Job.Service
      const bus = yield* Bus.Service
      const worker = Session.ID.make("ses_dead_worker_shells")
      yield* seedSessions(database, [worker], {
        time_suspended: Date.now(),
        metadata: { [CodeModeAgents.METADATA_KEY]: { childID: worker, structured: false, closed: true } },
      })
      const execute = yield* seedToolCall(bus, worker, "call-execute", "execute")

      const daemon = yield* daemonShells()
      const [command, backgrounded] = yield* daemon.withShell("/project", (shell) =>
        Effect.all([
          shell.create({
            shell: "/bin/sh",
            command: "sleep 60",
            cwd: "/tmp",
            retain: true,
            metadata: { sessionID: worker, callID: execute.callID },
            toolCall: { sessionID: worker, assistantMessageID: execute.assistantMessageID, callID: "call-inner" },
          }),
          shell.create({
            shell: "/bin/sh",
            command: "sleep 60",
            cwd: "/tmp",
            retain: true,
            metadata: { sessionID: worker },
          }),
        ]),
      )
      // Only the background job knows this command: the shell job sweep alone must stop and release it.
      yield* seedBackground(jobs, worker, [{ id: "call-background", shellID: backgrounded.id, command: "sleep 60" }])

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const shell = yield* daemon.openShell("/project")
      const context = yield* buildExecution(
        scope,
        ({ sessionID }) => SessionInbox.promote(database.db, bus, sessionID, "steer").pipe(Effect.asVoid),
        undefined,
        undefined,
        shell,
      )
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions

      const processOf = (id: string) => daemon.daemon.processes.find((item) => item.pipe?.metadata.id === id)
      for (const shell of [command, backgrounded]) {
        const process = processOf(shell.id)
        expect(process && daemon.signals(process.id)).toContain("SIGTERM")
        expect(process?.pipe?.metadata).not.toHaveProperty("retain")
      }
      expect(yield* store.listSuspended()).toEqual([])
      expect((yield* jobs.pendingBackground).map((item) => item.id)).toEqual([])
    }),
  )

  // A dead worker's script is discarded and its running part failed, but no notice is admitted: one would wake the
  // worker for a turn nobody waits on.
  it.live("does not wake a dead worker for its interrupted Code Mode call", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const store = yield* SessionStore.Service
      const jobs = yield* Job.Service
      const bus = yield* Bus.Service
      const snapshots = yield* CodeModeSnapshots.Service
      const worker = Session.ID.make("ses_dead_worker_silent")
      yield* seedSessions(database, [worker], {
        time_suspended: Date.now(),
        metadata: { [CodeModeAgents.METADATA_KEY]: { childID: worker, structured: false, closed: true } },
      })
      const runID = "cm_dead_worker_silent"
      yield* seedToolCall(bus, worker, "call-execute", "execute", { runID })
      yield* jobs.start({
        id: runID,
        type: "codemode",
        recovery: { kind: "codemode", sessionID: worker, jobID: runID },
        run: Effect.never,
      })
      yield* jobs.background(runID)
      yield* snapshots.write(runID, { fingerprint: "test", runID, sessionID: worker, state: {} }, new Uint8Array())

      const drained: Session.ID[] = []
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, ({ sessionID }) => Effect.sync(() => void drained.push(sessionID)))
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions

      // The worker stays asleep even though its script was interrupted: no notice sits in its inbox to wake it.
      expect(yield* SessionInbox.list(database.db, worker)).toEqual([])
      yield* Effect.sleep(50)
      expect(drained).toEqual([])
      expect(yield* shellCallState(store, worker)).toMatchObject({
        status: "error",
        error: { type: "aborted", message: "Interrupted by server restart." },
      })
      expect(Option.isNone(yield* snapshots.read(runID))).toBe(true)
      expect(yield* store.listSuspended()).toEqual([])
      expect((yield* jobs.pendingBackground).map((item) => item.id)).toEqual([])
    }),
  )

  it.live("keeps Code Mode shells with full_codemode off", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const store = yield* SessionStore.Service
      const bus = yield* Bus.Service
      const worker = Session.ID.make("ses_codemode_flag_off")
      yield* seedSessions(database, [worker], {
        time_suspended: Date.now(),
        metadata: { [CodeModeAgents.METADATA_KEY]: { childID: worker, structured: false, closed: true } },
      })
      const execute = yield* seedToolCall(bus, worker, "call-execute", "execute")
      yield* bus.publish(SessionEvent.Tool.Success, {
        sessionID: worker,
        assistantMessageID: execute.assistantMessageID,
        id: execute.callID,
        content: [{ type: "text", text: "done" }],
        executed: false,
      })

      const daemon = yield* daemonShells()
      const command = yield* daemon.withShell("/project", (shell) =>
        shell.create({
          shell: "/bin/sh",
          command: "sleep 60",
          cwd: "/tmp",
          retain: true,
          metadata: { sessionID: worker, callID: execute.callID },
        }),
      )

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const shell = yield* daemon.openShell("/project")
      const context = yield* buildExecution(
        scope,
        ({ sessionID }) => SessionInbox.promote(database.db, bus, sessionID, "steer").pipe(Effect.asVoid),
        undefined,
        undefined,
        shell,
        undefined,
        { flagOverrides: "-full_codemode" },
      )
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions

      const process = daemon.daemon.processes.find((item) => item.pipe?.metadata.id === command.id)
      expect(process?.lifecycle.status).toBe("running")
      expect(process && daemon.signals(process.id)).toEqual([])
      expect(process?.pipe?.metadata).toHaveProperty("retain", true)
      expect(yield* store.listSuspended()).toEqual([])
    }),
  )

  it.live("settles a Code Mode shell for a finished script job in a session that is not suspended", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const bus = yield* Bus.Service
      const jobs = yield* Job.Service
      const sessionID = Session.ID.make("ses_codemode_finished_job")
      yield* seedSessions(database, [sessionID])
      const execute = yield* seedToolCall(bus, sessionID, "call-execute", "execute")
      yield* bus.publish(SessionEvent.Tool.Success, {
        sessionID,
        assistantMessageID: execute.assistantMessageID,
        id: execute.callID,
        content: [{ type: "text", text: "done" }],
        executed: false,
      })
      yield* jobs.start({
        id: "cm_finished",
        type: "codemode",
        recovery: { kind: "codemode", sessionID, jobID: "cm_finished" },
        run: Effect.succeed("done"),
      })
      yield* jobs.background("cm_finished")
      yield* jobs.wait({ id: "cm_finished" })

      const daemon = yield* daemonShells()
      const command = yield* daemon.withShell("/project", (shell) =>
        shell.create({
          shell: "/bin/sh",
          command: "sleep 60",
          cwd: "/tmp",
          retain: true,
          metadata: { sessionID, callID: execute.callID },
        }),
      )
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const shell = yield* daemon.openShell("/project")
      const context = yield* buildExecution(
        scope,
        ({ sessionID }) => SessionInbox.promote(database.db, bus, sessionID, "steer").pipe(Effect.asVoid),
        undefined,
        undefined,
        shell,
      )
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions

      const process = daemon.daemon.processes.find((item) => item.pipe?.metadata.id === command.id)
      expect(process && daemon.signals(process.id)).toContain("SIGTERM")
      expect(process?.pipe?.metadata).not.toHaveProperty("retain")
    }),
  )

  it.effect("preserves locally running background work", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const store = yield* SessionStore.Service
      const jobs = yield* Job.Service
      const parent = Session.ID.make("ses_background_existing_parent")
      yield* seedSessions(database, [parent])
      yield* seedBackground(jobs, parent, [{ id: "call-running-shell", shellID: "sh_running", command: "sleep 60" }])

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, () => Effect.void)
      const restart = Context.get(context, SessionRestart.Service)
      yield* restart.resumeSuspendedSessions

      expect((yield* store.context(parent)).filter((message) => message.type === "synthetic")).toEqual([])
      expect(yield* jobs.get("call-running-shell")).toMatchObject({ status: "running" })
      expect(yield* jobs.pendingBackground).toHaveLength(1)
    }),
  )

  it.effect("wakes the owner for a silent shell failure persisted before its completion notification", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const sessionID = Session.ID.make("ses_background_completed_shell")
      yield* seedSessions(database, [sessionID])
      const complete = yield* Deferred.make<string>()
      yield* jobs.start({
        id: "call-completed-shell",
        type: "shell",
        recovery: {
          kind: "shell",
          sessionID,
          shellID: "sh_completed",
          command: "exit 7",
        },
        run: Deferred.await(complete),
      })
      yield* jobs.background("call-completed-shell")
      yield* Deferred.succeed(complete, "Exited with code 7")
      yield* jobs.wait({ id: "call-completed-shell" })

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const restarted = yield* Job.make.pipe(Effect.provideService(Scope.Scope, scope))
      const drained: Session.ID[] = []
      const context = yield* buildExecution(
        scope,
        ({ sessionID }) => Effect.sync(() => void drained.push(sessionID)),
        undefined,
        restarted,
      )
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions
      yield* Context.get(context, SessionExecution.Service).awaitIdle(sessionID)

      expect(drained).toEqual([])
      const inbox = yield* SessionInbox.list(database.db, sessionID)
      expect(inbox).toMatchObject([
        {
          type: "synthetic",
          payload: {
            text: '<background-result kind="shell" id="call-completed-shell" state="completed" command="exit 7">\nExited with code 7\n</background-result>',
          },
        },
      ])
      expect(inbox[0]).toHaveProperty("payload.metadata", {
        source: "shell",
        jobID: "call-completed-shell",
        shellID: "sh_completed",
        state: "completed",
      })
      expect(yield* restarted.pendingBackground).toEqual([])
    }),
  )

  it.effect("delivers an image outcome persisted before its notification, and cancels one still running", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const sessionID = Session.ID.make("ses_background_image")
      yield* seedSessions(database, [sessionID])
      const recovery = (path: string) => ({ kind: "image" as const, sessionID, path, model: "test/painter" })
      yield* jobs.start({
        id: "image_done",
        type: "generate_image",
        recovery: recovery("/tmp/done.png"),
        run: Effect.succeed("Image request finished. Saved image: /tmp/done.png (test/painter)."),
      })
      yield* jobs.background("image_done")
      yield* jobs.wait({ id: "image_done" })
      yield* jobs.start({
        id: "image_running",
        type: "generate_image",
        recovery: recovery("/tmp/running.png"),
        run: Effect.never,
      })
      yield* jobs.background("image_running")

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const restarted = yield* Job.make.pipe(Effect.provideService(Scope.Scope, scope))
      const context = yield* buildExecution(scope, () => Effect.void, undefined, restarted)
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions

      const inbox = yield* SessionInbox.list(database.db, sessionID)
      expect(inbox.map((item) => (item.type === "synthetic" ? item.payload.text : undefined)).toSorted()).toEqual([
        '<background-result kind="image" id="image_done" state="completed">\nImage request finished. Saved image: /tmp/done.png (test/painter).\n</background-result>',
        '<background-result kind="image" id="image_running" state="cancelled">\nImage request for /tmp/running.png was cancelled because the server restarted.\n</background-result>',
      ])
      expect(yield* restarted.pendingBackground).toEqual([])
    }),
  )

  it.live("waits again for a running video after a restart, then saves it and delivers the notice", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const sessionID = Session.ID.make("ses_background_video")
      yield* seedSessions(database, [sessionID])
      const videoID = VideoID.create()
      yield* jobs.start({
        id: videoID,
        type: "generate_video",
        recovery: { kind: "video", sessionID, path: "/tmp/running.mp4", videoID },
        run: Effect.never,
      })
      yield* jobs.background(videoID)

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const restarted = yield* Job.make.pipe(Effect.provideService(Scope.Scope, scope))
      const directory = (yield* tmpdirScoped("opencode-video-restart-")).path
      const storage = yield* Layer.buildWithScope(
        AppNodeBuilder.build(LayerNode.group([BlobStore.node, FSUtil.node]), [
          Global.node.replace(Global.layerWith({ data: directory, config: directory })),
        ]),
        scope,
      )
      const blob = yield* Context.get(storage, BlobStore.Service).write(Stream.make(Uint8Array.of(1, 2, 3)))
      // The video service resumed polling on its own; the tool's recovery only waits on the video ID.
      const waited: VideoID[] = []
      const videos = VideoGeneration.Service.of({
        start: () => Effect.die("a recovered video must not be submitted again"),
        get: () => Effect.die("unused"),
        wait: (id) => Effect.sync(() => waited.push(id)).pipe(Effect.as({ id, status: "completed", blobs: [blob] })),
        cancel: () => Effect.die("unused"),
      })
      const driver = Environment.makeMemoryDriver()
      const files = Environment.makeFiles(driver)
      const location = Layer.mergeAll(
        Layer.succeed(Environment.Service, Environment.make(Environment.localID, driver)),
        Layer.succeed(VideoGeneration.Service, videos),
        Layer.succeedContext(storage),
      )
      const context = yield* buildExecution(scope, () => Effect.void, undefined, restarted, undefined, location)
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions

      yield* restarted.wait({ id: videoID })
      const texts = yield* SessionInbox.list(database.db, sessionID).pipe(
        Effect.map((inbox) => inbox.map((item) => (item.type === "synthetic" ? item.payload.text : ""))),
        Effect.repeat({ until: (texts) => texts.length === 1, schedule: Schedule.spaced("5 millis") }),
        Effect.timeout("10 seconds"),
      )
      expect(texts).toEqual([
        `<background-result kind="video" id="${videoID}" state="completed">\nVideo request finished. Saved video: /tmp/running.mp4.\n</background-result>`,
      ])
      expect(waited).toEqual([videoID])
      expect((yield* files.read("/tmp/running.mp4")).bytes).toEqual(Uint8Array.of(1, 2, 3))
    }),
  )

  it.effect("reports an unexpected recovery error for a running video when its services are unavailable", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const sessionID = Session.ID.make("ses_background_video_unavailable")
      yield* seedSessions(database, [sessionID])
      const videoID = VideoID.create()
      yield* jobs.start({
        id: videoID,
        type: "generate_video",
        recovery: { kind: "video", sessionID, path: "/tmp/unavailable.mp4", videoID },
        run: Effect.never,
      })
      yield* jobs.background(videoID)

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const restarted = yield* Job.make.pipe(Effect.provideService(Scope.Scope, scope))
      const context = yield* buildExecution(scope, () => Effect.void, undefined, restarted)
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions

      const texts = yield* SessionInbox.list(database.db, sessionID).pipe(
        Effect.map((inbox) => inbox.flatMap((item) => (item.type === "synthetic" ? [item.payload.text] : []))),
      )
      expect(texts).toEqual([
        `<background-result kind="video" id="${videoID}" state="cancelled">\nVideo request for /tmp/unavailable.mp4 couldn't be saved after the server restarted: an unexpected recovery error.\n</background-result>`,
      ])
      expect(yield* restarted.pendingBackground).toEqual([])
    }),
  )

  it.live("recovers remote video jobs onto their recorded target environment with restored cwd and permissions", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const bus = yield* Bus.Service
      const store = yield* SessionStore.Service
      const jobs = yield* Job.Service
      const directory = (yield* tmpdirScoped("opencode-video-remote-restart-")).path
      const hostEnvironment = Environment.make(Environment.localID, Environment.makeMemoryDriver(), { local: true })
      const remoteID = Environment.ID.make("gpu")
      const remoteEnvironment = Environment.make(remoteID, Environment.makeMemoryDriver(), { path: path.posix })
      const environments = Environments.Service.of({
        get: (id) => Effect.succeed(id === remoteID ? remoteEnvironment : hostEnvironment),
        lookup: (id) =>
          id === remoteID ? Effect.succeed(remoteEnvironment) : Effect.fail(new Machines.NotFound({ machine: id })),
        has: (id) => Effect.succeed(id === Environment.localID || id === remoteID),
        availability: () => Effect.succeed({ _tag: "Ready" }),
      })

      // Deny external_directory so /work/out.mp4 and /work/out-1.mp4 only pass when restored cwd (/work on gpu) is provided.
      const sessionID = Session.ID.make("ses_video_remote_ok")
      yield* seedSessions(database, [sessionID], {
        permission: [
          { action: "*", resource: "*", effect: "allow" },
          { action: "external_directory", resource: "*", effect: "deny" },
        ],
      })
      const videoID = VideoID.create()
      const remoteWork = { absolute: AbsolutePath.make("/work"), environment: { id: remoteID } }
      yield* jobs.start({
        id: videoID,
        type: "generate_video",
        recovery: {
          kind: "video",
          sessionID,
          path: "/work/out.mp4",
          videoID,
          target: {
            base: remoteWork,
            cwd: remoteWork,
            agent: Agent.defaultID,
            messageID: SessionMessage.ID.create(),
            callID: Tool.CallID.make(`call_${videoID}`),
            authorizedExternal: [],
          },
        },
        run: Effect.never,
      })
      yield* jobs.background(videoID)

      const scope = yield* Scope.fork(yield* Effect.scope)
      const services = yield* Layer.buildWithScope(
        AppNodeBuilder.build(
          LayerNode.group([BlobStore.node, Environment.node, Environments.node, FileAccess.node, Permission.node]),
          [
            Global.node.replace(Global.layerWith({ data: directory, config: directory })),
            Database.node.replace(Layer.succeed(Database.Service, database)),
            Bus.node.replace(Layer.succeed(Bus.Service, bus)),
            SessionStore.node.replace(Layer.succeed(SessionStore.Service, store)),
            Environment.node.replace(Layer.succeed(Environment.Service, hostEnvironment)),
            Environments.node.replace(Layer.succeed(Environments.Service, environments)),
            Location.node.replace(
              Layer.succeed(
                Location.Service,
                Location.Service.of(location({ directory: AbsolutePath.make("/project") })),
              ),
            ),
            Flag.node.replace(Flag.testLayer([], { overrides: "machines" })),
          ],
        ),
        scope,
      )
      const blobs = Context.get(services, BlobStore.Service)
      const [b0, b1] = yield* Effect.all([0, 1].map((n) => blobs.write(Stream.make(Uint8Array.of(1, n)))))
      const restarted = yield* Job.make.pipe(Effect.provideService(Scope.Scope, scope))
      const videos = VideoGeneration.Service.of({
        start: () => Effect.die("a recovered video must not be submitted again"),
        get: () => Effect.die("unused"),
        wait: (id) => Effect.succeed({ id, status: "completed" as const, blobs: [b0, b1] }),
        cancel: () => Effect.die("unused"),
      })
      const context = yield* buildExecution(
        scope,
        () => Effect.void,
        undefined,
        restarted,
        undefined,
        Layer.mergeAll(Layer.succeedContext(services), Layer.succeed(VideoGeneration.Service, videos)),
      )
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions
      yield* restarted.wait({ id: videoID })

      const texts = yield* SessionInbox.list(database.db, sessionID).pipe(
        Effect.map((inbox) => inbox.flatMap((item) => (item.type === "synthetic" ? [item.payload.text] : []))),
        Effect.repeat({ until: (texts) => texts.length === 1, schedule: Schedule.spaced("5 millis") }),
        Effect.timeout("10 seconds"),
      )
      expect(texts).toEqual([
        `<background-result kind="video" id="${videoID}" state="completed">\nVideo request finished. Saved 2 videos: /work/out.mp4, /work/out-1.mp4.\n</background-result>`,
      ])
      expect((yield* remoteEnvironment.files.read("/work/out.mp4")).bytes).toEqual(Uint8Array.of(1, 0))
      expect((yield* remoteEnvironment.files.read("/work/out-1.mp4")).bytes).toEqual(Uint8Array.of(1, 1))
      expect(yield* Environment.exists(hostEnvironment.files, "/work/out.mp4")).toBe(false)
    }),
  )

  for (const delivered of [false, true]) {
    it.effect(`does not duplicate a shell notification already ${delivered ? "delivered" : "admitted"}`, () =>
      Effect.gen(function* () {
        const database = yield* Database.Service
        const bus = yield* Bus.Service
        const jobs = yield* Job.Service
        const sessions = yield* Session.Service
        const inbox = yield* SessionInbox.Service
        const sessionID = Session.ID.make("ses_shell_notification_retry")
        yield* seedSessions(database, [sessionID])
        yield* seedBackground(jobs, sessionID, [
          { id: "call-shell-notified", shellID: "sh_notified", command: "echo done" },
        ])
        const background = (yield* jobs.pendingBackground)[0]
        if (!background) return yield* Effect.die("background record missing")
        // The notice was admitted and rang the doorbell, but the server stopped before its poke ran.
        yield* inbox.admit({
          id: background.notificationID,
          sessionID,
          item: {
            type: "synthetic",
            delivery: "steer",
            payload: SessionInbox.SyntheticPayload.make({
              text: "Command already completed",
              metadata: { source: "shell", shellID: "sh_notified", state: "completed" },
            }),
          },
          wake: "steer",
        })
        if (delivered) {
          // A real drain took the doorbell when it started and then promoted the notice.
          yield* SessionDoorbell.take(database.db, sessionID)
          yield* SessionInbox.promote(database.db, bus, sessionID, "steer")
        }

        const scope = yield* Scope.make()
        yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
        const restarted = yield* Job.make.pipe(Effect.provideService(Scope.Scope, scope))
        const drained: Session.ID[] = []
        const context = yield* buildExecution(
          scope,
          ({ sessionID }) => Effect.sync(() => void drained.push(sessionID)),
          undefined,
          restarted,
        )
        yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions
        yield* Context.get(context, SessionExecution.Service).awaitIdle(sessionID)

        // The next boot replays the lost wake for an undelivered notice.
        expect(drained).toEqual(delivered ? [] : [sessionID])
        expect(yield* restarted.pendingBackground).toEqual([])
        expect(yield* SessionInbox.list(database.db, sessionID)).toHaveLength(delivered ? 0 : 1)
        yield* SessionInbox.promote(database.db, bus, sessionID, "steer")
        const messages = (yield* sessions.messages({ sessionID })).filter((message) => message.type !== "idle")
        expect(messages).toMatchObject([
          {
            id: background.notificationID,
            type: "synthetic",
            text: "Command already completed",
            metadata: { state: "completed" },
          },
        ])
      }),
    )
  }

  it.effect("acknowledges recovery markers when their owning session is deleted", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const sessionID = Session.ID.make("ses_background_deleted")
      yield* seedSessions(database, [sessionID])
      yield* seedBackground(jobs, sessionID, [{ id: "call-deleted-shell", shellID: "sh_deleted", command: "sleep 60" }])
      yield* database.db.delete(SessionTable).where(eq(SessionTable.id, sessionID)).run().pipe(Effect.orDie)

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const restarted = yield* Job.make.pipe(Effect.provideService(Scope.Scope, scope))
      const context = yield* buildExecution(scope, () => Effect.void, undefined, restarted)
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions

      expect(yield* restarted.pendingBackground).toEqual([])
    }),
  )

  it.effect("delivers cancellation at the resumed parent's next step", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const store = yield* SessionStore.Service
      const bus = yield* Bus.Service
      const parent = Session.ID.make("ses_background_claimed_parent")
      yield* seedSessions(database, [parent], { time_suspended: Date.now() })
      yield* seedBackground(jobs, parent, [{ id: "call-claimed-shell", shellID: "sh_claimed", command: "sleep 60" }])

      const observed = yield* Deferred.make<string[]>()
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const restarted = yield* Job.make.pipe(Effect.provideService(Scope.Scope, scope))
      const context = yield* buildExecution(
        scope,
        ({ sessionID }) =>
          SessionInbox.promote(database.db, bus, sessionID, "steer").pipe(
            Effect.andThen(store.context(sessionID)),
            Effect.orDie,
            Effect.flatMap((messages) =>
              Deferred.succeed(
                observed,
                messages.filter((message) => message.type === "synthetic").map((message) => message.text),
              ),
            ),
            Effect.asVoid,
          ),
        undefined,
        restarted,
      )
      const execution = Context.get(context, SessionExecution.Service)
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions
      expect(yield* Deferred.await(observed)).toEqual([
        "The server restarted while you were working. Continue from where you left off without repeating completed work.",
        expect.stringContaining("Command cancelled because the server restarted"),
      ])
      yield* execution.awaitIdle(parent)
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])
      expect((yield* claims(database))[parent]).toBe(false)
    }),
  )

  it.effect("does not bypass a claimed owner's restart budget for a shell notice", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const sessionID = Session.ID.make("ses_shell_recovery_exhausted")
      yield* seedSessions(database, [sessionID], { time_suspended: Date.now(), resume_attempts: 2 })
      yield* seedBackground(jobs, sessionID, [
        { id: "call-exhausted-shell", shellID: "sh_exhausted", command: "sleep 60" },
      ])

      const drained: Session.ID[] = []
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const restarted = yield* Job.make.pipe(Scope.provide(scope))
      const context = yield* buildExecution(
        scope,
        ({ sessionID }) => Effect.sync(() => void drained.push(sessionID)),
        { maxAttempts: 2 },
        restarted,
      )
      const restart = Context.get(context, SessionRestart.Service)
      const execution = Context.get(context, SessionExecution.Service)
      yield* restart.resumeSuspendedSessions
      yield* execution.awaitIdle(sessionID)

      expect(drained).toEqual([])
      expect(yield* claims(database)).toEqual({ [sessionID]: false })
      expect(yield* attempts(database, sessionID)).toBe(0)
      expect(yield* SessionInbox.list(database.db, sessionID)).toMatchObject([
        { payload: { metadata: { source: "shell", state: "cancelled" } } },
      ])
      expect(yield* restarted.pendingBackground).toEqual([])
      yield* restart.resumeSuspendedSessions
      expect(drained).toEqual([])
    }),
  )

  for (const shellFirst of [false, true]) {
    for (const resumeAttempts of [1, 2]) {
      it.effect(
        `recovers a child's shell ${shellFirst ? "before" : "after"} its job record without bypassing attempt ${resumeAttempts + 1}`,
        () =>
          Effect.gen(function* () {
            const database = yield* Database.Service
            const jobs = yield* Job.Service
            const bus = yield* Bus.Service
            const store = yield* SessionStore.Service
            const parent = Session.ID.make("ses_shell_child_parent")
            const child = Session.ID.make("ses_shell_child")
            yield* seedSessions(database, [parent])
            yield* seedSessions(database, [child], {
              parent_id: parent,
              time_suspended: Date.now(),
              resume_attempts: resumeAttempts,
            })
            const shell = seedBackground(jobs, child, [
              { id: "call-child-shell", shellID: "sh_child", command: "sleep 60" },
            ])
            if (shellFirst) yield* shell
            yield* jobs.start({
              id: child,
              type: "subagent",
              recovery: {
                kind: "subagent",
                parentSessionID: parent,
                childSessionID: child,
                agent: "explore",
                description: "Inspect recovery",
              },
              run: Effect.never,
            })
            yield* jobs.background(child)
            if (!shellFirst) yield* shell
            expect((yield* jobs.pendingBackground).map((job) => job.recovery.kind)).toEqual(
              shellFirst ? ["shell", "subagent"] : ["subagent", "shell"],
            )

            const observed = yield* Deferred.make<{ attempts: number | undefined; notices: string[] }>()
            const release = yield* Deferred.make<void>()
            const parentWoken = yield* Deferred.make<void>()
            const drained: Session.ID[] = []
            const scope = yield* Scope.make()
            yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
            const restarted = yield* Job.make.pipe(Scope.provide(scope))
            const context = yield* buildExecution(
              scope,
              ({ sessionID }) =>
                Effect.gen(function* () {
                  drained.push(sessionID)
                  yield* SessionInbox.promote(database.db, bus, sessionID, "steer")
                  if (sessionID === parent) {
                    yield* Deferred.succeed(parentWoken, undefined)
                    return
                  }
                  yield* Deferred.succeed(observed, {
                    attempts: yield* attempts(database, sessionID),
                    notices: (yield* store.context(sessionID))
                      .filter((message) => message.type === "synthetic")
                      .map((message) => message.text),
                  })
                  yield* Deferred.await(release)
                }),
              { maxAttempts: 2 },
              restarted,
            )
            const restart = Context.get(context, SessionRestart.Service)
            const execution = Context.get(context, SessionExecution.Service)
            yield* restart.resumeSuspendedSessions

            if (resumeAttempts < 2) {
              expect(yield* Deferred.await(observed)).toEqual({
                attempts: 2,
                notices: [
                  expect.stringContaining("The server restarted while you were working"),
                  expect.stringContaining("Command cancelled because the server restarted"),
                ],
              })
              expect(drained).toEqual([child])
              expect(yield* execution.active).not.toContain(parent)
              expect(yield* SessionInbox.list(database.db, parent)).toEqual([])
            }
            yield* Deferred.succeed(release, undefined)
            yield* Deferred.await(parentWoken)
            yield* Effect.forEach([parent, child], execution.awaitIdle, { discard: true })
            expect(drained).toEqual(resumeAttempts < 2 ? [child, parent] : [parent])
            expect((yield* store.context(parent)).filter((message) => message.type === "synthetic")).toMatchObject([
              { metadata: { source: "subagent", childID: child, state: resumeAttempts < 2 ? "completed" : "error" } },
            ])
            expect(yield* claims(database)).toEqual({ [parent]: false, [child]: false })
            expect(yield* attempts(database, child)).toBe(0)
            expect(yield* restarted.pendingBackground).toEqual([])

            yield* restart.resumeSuspendedSessions
            expect(drained).toHaveLength(resumeAttempts < 2 ? 2 : 1)
          }),
      )
    }
  }

  it.effect("resumes a background subagent and notifies its parent exactly once", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const parent = Session.ID.make("ses_subagent_recovery_parent")
      const child = Session.ID.make("ses_subagent_recovery_child")
      const unrelated = Session.ID.make("ses_subagent_unrelated_child")
      yield* seedSessions(database, [parent], { time_suspended: Date.now(), resume_attempts: 1 })
      yield* seedSessions(database, [child], { parent_id: parent, time_suspended: Date.now() })
      yield* seedSessions(database, [unrelated], { parent_id: parent })
      yield* jobs.start({
        id: child,
        type: "subagent",
        recovery: {
          kind: "subagent",
          parentSessionID: parent,
          childSessionID: child,
          agent: "explore",
          description: "Inspect recovery",
        },
        run: Effect.never,
      })
      yield* jobs.background(child)

      const resumed = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      const parentResumed = yield* Deferred.make<void>()
      const parentWoken = yield* Deferred.make<void>()
      const drained: Session.ID[] = []
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const restarted = yield* Job.make.pipe(Effect.provideService(Scope.Scope, scope))
      const context = yield* buildExecution(
        scope,
        ({ sessionID }) =>
          Effect.gen(function* () {
            drained.push(sessionID)
            if (sessionID === child) {
              yield* Deferred.succeed(resumed, undefined)
              yield* Deferred.await(release)
              return
            }
            yield* Deferred.succeed(
              drained.filter((id) => id === parent).length === 1 ? parentResumed : parentWoken,
              undefined,
            )
          }),
        undefined,
        restarted,
      )
      const restart = Context.get(context, SessionRestart.Service)
      const execution = Context.get(context, SessionExecution.Service)
      yield* restart.resumeSuspendedSessions
      yield* Deferred.await(resumed)
      yield* Deferred.await(parentResumed)
      yield* execution.awaitIdle(parent)

      yield* restart.resumeSuspendedSessions
      expect(drained.toSorted()).toEqual([child, parent].toSorted())
      expect(yield* claims(database)).toEqual({ [parent]: false, [child]: true, [unrelated]: false })
      expect(yield* attempts(database, child)).toBe(1)
      expect(yield* restarted.get(child)).toMatchObject({ status: "running" })

      yield* Deferred.succeed(release, undefined)
      yield* Deferred.await(parentWoken)
      expect(drained.filter((id) => id === child)).toHaveLength(1)
      expect(drained.filter((id) => id === parent)).toHaveLength(2)
      expect(yield* SessionInbox.list(database.db, parent)).toMatchObject([
        {
          payload: {
            description: "Inspect recovery",
            metadata: { source: "subagent", childID: child, agent: "explore", state: "completed" },
          },
        },
      ])
      expect(yield* restarted.pendingBackground).toEqual([])
      yield* restart.resumeSuspendedSessions
      expect(yield* SessionInbox.list(database.db, parent)).toHaveLength(1)
    }),
  )

  it.effect("delivers a subagent result persisted before restart without rerunning the child", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const parent = Session.ID.make("ses_subagent_completed_parent")
      const child = Session.ID.make("ses_subagent_completed_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent })
      const complete = yield* Deferred.make<string>()
      yield* jobs.start({
        id: child,
        type: "subagent",
        recovery: {
          kind: "subagent",
          parentSessionID: parent,
          childSessionID: child,
          agent: "explore",
          description: "Completed inspection",
        },
        run: Deferred.await(complete),
      })
      yield* jobs.background(child)
      const output = "Example from the docs:\n\nBackground work still running:\n- shell (sh_1): bun test"
      yield* Deferred.succeed(complete, output)
      yield* jobs.wait({ id: child })

      const parentWoken = yield* Deferred.make<void>()
      const drained: Session.ID[] = []
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const restarted = yield* Job.make.pipe(Effect.provideService(Scope.Scope, scope))
      const context = yield* buildExecution(
        scope,
        ({ sessionID }) =>
          Effect.sync(() => void drained.push(sessionID)).pipe(
            Effect.andThen(Deferred.succeed(parentWoken, undefined)),
          ),
        undefined,
        restarted,
      )
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions
      yield* Deferred.await(parentWoken)

      expect(drained).toEqual([parent])
      expect(yield* SessionInbox.list(database.db, parent)).toMatchObject([
        {
          payload: {
            text: `<background-result kind="subagent" sessionID="${child}" state="completed" description="Completed inspection">\n${output}\n</background-result>`,
            metadata: { state: "completed" },
          },
        },
      ])
      expect(yield* restarted.pendingBackground).toEqual([])
    }),
  )

  it.effect("delivers a completed outbox row at boot without touching the child", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const parent = Session.ID.make("ses_outbox_parent")
      const child = Session.ID.make("ses_outbox_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent })
      yield* jobs.recordSubagentReport({
        notificationID: SessionMessage.ID.create(),
        status: "completed",
        output: "Started tests",
        recovery: {
          kind: "subagent",
          parentSessionID: parent,
          childSessionID: child,
          agent: "explore",
          description: "Outbox inspection",
          outstanding: [{ kind: "shell", sessionID: child, shellID: "sh_1", command: "bun test" }],
        },
      })

      const drained: Session.ID[] = []
      const parentWoken = yield* Deferred.make<void>()
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const restarted = yield* Job.make.pipe(Effect.provideService(Scope.Scope, scope))
      const context = yield* buildExecution(
        scope,
        ({ sessionID }) =>
          Effect.sync(() => void drained.push(sessionID)).pipe(
            Effect.andThen(Deferred.succeed(parentWoken, undefined)),
          ),
        undefined,
        restarted,
      )
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions
      yield* Deferred.await(parentWoken)

      // Replay uses the snapshot even though the shell is no longer running.
      expect(drained).toEqual([parent])
      expect(yield* SessionInbox.list(database.db, parent)).toMatchObject([
        {
          type: "synthetic",
          payload: {
            text: `<background-result kind="subagent" sessionID="${child}" state="running" description="Outbox inspection">\nStarted tests\n\nBackground work still running:\n- shell (sh_1): bun test\n</background-result>`,
            metadata: { source: "subagent", childID: child, agent: "explore", state: "completed" },
          },
        },
      ])
      expect(yield* restarted.pendingBackground).toEqual([])
    }),
  )

  it.effect("a user stop retires a report wake received during the parent execution", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const parent = Session.ID.make("ses_stop_report_parent")
      const child = Session.ID.make("ses_stop_report_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent })
      const started = yield* Deferred.make<void>()
      const context = yield* buildExecution(yield* Scope.fork(yield* Effect.scope), () =>
        Deferred.succeed(started, undefined).pipe(Effect.andThen(Effect.never)),
      )
      const execution = Context.get(context, SessionExecution.Service)
      const restart = Context.get(context, SessionRestart.Service)
      yield* execution.wake(parent)
      yield* Deferred.await(started)
      yield* jobs.recordSubagentReport({
        notificationID: SessionMessage.ID.create(),
        status: "completed",
        output: "done",
        recovery: {
          kind: "subagent",
          parentSessionID: parent,
          childSessionID: child,
          agent: "review",
          description: "review",
        },
      })
      yield* restart.resumeSuspendedSessions
      expect(yield* execution.interrupt(parent)).toBe(true)
      yield* execution.awaitIdle(parent)
      yield* restart.resumeSuspendedSessions
      expect(yield* execution.isActive(parent)).toBe(false)
      expect(yield* SessionInbox.list(database.db, parent)).toHaveLength(1)
    }),
  )

  it.effect("wakes the parent of an admitted report if the restart sweep fails afterward", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const bus = yield* Bus.Service
      const parent = Session.ID.make("ses_failed_sweep_parent")
      const child = Session.ID.make("ses_failed_sweep_child")
      const root = Session.ID.make("ses_failed_sweep_root")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent })
      yield* seedSessions(database, [root], { time_suspended: Date.now() })
      yield* jobs.start({
        id: child,
        type: "subagent",
        recovery: {
          kind: "subagent",
          parentSessionID: parent,
          childSessionID: child,
          agent: "explore",
          description: "Inspect",
        },
        background: true,
        run: Effect.succeed("Recovered result"),
      })
      yield* jobs.wait({ id: child })

      // The completed report is admitted before recovery publishes the unrelated root's restart notice.
      const failure = new Error("failed to project restart notice")
      yield* bus.project(SessionEvent.Synthetic, () => Effect.die(failure))
      const scope = yield* Scope.fork(yield* Effect.scope)
      const drained: Session.ID[] = []
      const context = yield* buildExecution(scope, ({ sessionID }) => Effect.sync(() => void drained.push(sessionID)))
      const exit = yield* Effect.exit(Context.get(context, SessionRestart.Service).resumeSuspendedSessions)
      expect(Exit.isFailure(exit) && Cause.squash(exit.cause)).toBe(failure)
      expect(yield* jobs.pendingBackground).toEqual([])
      yield* Context.get(context, SessionExecution.Service).awaitIdle(parent)
      expect(drained).toEqual([parent])
    }),
  )

  it.effect("reconciles an outbox row whose notification was already delivered", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const bus = yield* Bus.Service
      const jobs = yield* Job.Service
      const sessions = yield* Session.Service
      const parent = Session.ID.make("ses_outbox_delivered_parent")
      const child = Session.ID.make("ses_outbox_delivered_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent })
      const notificationID = SessionMessage.ID.create()
      yield* jobs.start({
        id: child,
        type: "subagent",
        recovery: {
          kind: "subagent",
          parentSessionID: parent,
          childSessionID: child,
          agent: "explore",
          description: "Delivered inspection",
        },
        notificationID,
        background: true,
        run: Effect.succeed("Recovered result"),
      })
      yield* jobs.wait({ id: child })
      // Crash after delivery but before the outbox row was cleared.
      yield* sessions.synthetic({
        id: notificationID,
        sessionID: parent,
        text: "Original completion",
        resume: false,
      })
      yield* SessionInbox.promote(database.db, bus, parent, "steer")
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const restarted = yield* Job.make.pipe(Effect.provideService(Scope.Scope, scope))
      const context = yield* buildExecution(scope, () => Effect.void, undefined, restarted)
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions

      expect(yield* restarted.pendingBackground).toEqual([])
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])
      const messages = (yield* sessions.messages({ sessionID: parent })).filter((message) => message.type !== "idle")
      expect(messages).toMatchObject([{ id: notificationID, type: "synthetic", text: "Original completion" }])
    }),
  )

  it.effect("retains a subagent completion marker when synthetic admission conflicts", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const admission = yield* SessionInbox.Service
      const jobs = yield* Job.Service
      const sessions = yield* Session.Service
      const parent = Session.ID.make("ses_completion_conflict_parent")
      const child = Session.ID.make("ses_completion_conflict_child")
      const healthy = Session.ID.make("ses_completion_conflict_healthy")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent })
      yield* seedSessions(database, [healthy], { time_suspended: Date.now() })
      yield* jobs.start({
        id: child,
        type: "subagent",
        recovery: {
          kind: "subagent",
          parentSessionID: parent,
          childSessionID: child,
          agent: "explore",
          description: "Completed inspection",
        },
        run: Effect.succeed("Recovered result"),
      })
      yield* jobs.wait({ id: child })
      yield* jobs.background(child)
      const marker = (yield* jobs.pendingBackground)[0]
      if (!marker) return yield* Effect.die("background record missing")
      yield* admission.admit({
        id: marker.notificationID,
        sessionID: parent,
        item: { type: "user", payload: { text: "User input" }, delivery: "steer" },
      })

      const warnings: string[] = []
      const logger = Logger.make(({ logLevel, message }) => {
        if (logLevel === "Warn") warnings.push(String(message))
      })
      const drained: Session.ID[] = []
      const healthyDrained = yield* Deferred.make<void>()
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, ({ sessionID }) =>
        Effect.sync(() => void drained.push(sessionID)).pipe(
          Effect.andThen(sessionID === healthy ? Deferred.succeed(healthyDrained, undefined) : Effect.void),
        ),
      )
      const execution = Context.get(context, SessionExecution.Service)
      const exit = yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions.pipe(
        Effect.provide(Logger.layer([logger])),
        Effect.exit,
      )
      // The conflict is logged and its marker retained, but it never aborts the sweep.
      expect(Exit.isSuccess(exit)).toBe(true)
      yield* Deferred.await(healthyDrained)
      yield* execution.awaitIdle(healthy)
      expect(drained).toEqual([healthy])
      expect((yield* claims(database))[healthy]).toBe(false)
      expect(warnings.join("\n")).toContain("Failed to admit recovered subagent notification due to ID conflict")
      expect(yield* jobs.pendingBackground).toEqual([marker])
      expect(yield* sessions.inbox(parent)).toMatchObject([{ type: "user", payload: { text: "User input" } }])
    }),
  )

  for (const resumeAttempts of [1, 2]) {
    it.effect(`honors a suspended parent's restart budget after ${resumeAttempts} attempts before notifying it`, () =>
      Effect.gen(function* () {
        const database = yield* Database.Service
        const bus = yield* Bus.Service
        const jobs = yield* Job.Service
        const parent = Session.ID.make("ses_subagent_budget_parent")
        const children = [
          Session.ID.make("ses_subagent_budget_child_1"),
          Session.ID.make("ses_subagent_budget_child_2"),
        ]
        yield* seedSessions(database, [parent], { time_suspended: Date.now(), resume_attempts: resumeAttempts })
        yield* seedSessions(database, children, { parent_id: parent })
        const complete = yield* Deferred.make<string>()
        for (const child of children) {
          yield* jobs.start({
            id: child,
            type: "subagent",
            recovery: {
              kind: "subagent",
              parentSessionID: parent,
              childSessionID: child,
              agent: "explore",
              description: "Completed inspection",
            },
            run: Deferred.await(complete),
          })
          yield* jobs.background(child)
        }
        yield* Deferred.succeed(complete, "Recovered result")
        yield* Effect.forEach(children, (id) => jobs.wait({ id }), { discard: true })

        const draining = yield* Deferred.make<number | undefined>()
        const release = yield* Deferred.make<void>()
        const drained: Session.ID[] = []
        const continued: Session.ID[] = []
        yield* bus.project(SessionEvent.Synthetic, (event) =>
          Effect.sync(() => void continued.push(event.data.sessionID)),
        )
        const scope = yield* Scope.make()
        yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
        const restarted = yield* Job.make.pipe(Scope.provide(scope))
        const context = yield* buildExecution(
          scope,
          ({ sessionID }) =>
            Effect.gen(function* () {
              drained.push(sessionID)
              yield* Deferred.succeed(draining, yield* attempts(database, sessionID))
              yield* Deferred.await(release)
            }),
          { maxAttempts: 2 },
          restarted,
        )
        const restart = Context.get(context, SessionRestart.Service)
        const execution = Context.get(context, SessionExecution.Service)
        yield* restart.resumeSuspendedSessions

        if (resumeAttempts < 2) {
          expect(yield* Deferred.await(draining)).toBe(2)
          expect(drained).toEqual([parent])
          expect(continued).toEqual([parent])
          yield* Deferred.succeed(release, undefined)
          yield* execution.awaitIdle(parent)
        }
        if (resumeAttempts === 2) {
          expect(drained).toEqual([])
          expect(continued).toEqual([])
        }
        expect((yield* claims(database))[parent]).toBe(false)
        expect(yield* attempts(database, parent)).toBe(0)
        expect(yield* SessionInbox.list(database.db, parent)).toHaveLength(2)
        expect(yield* restarted.pendingBackground).toEqual([])
        yield* restart.resumeSuspendedSessions
        yield* execution.awaitIdle(parent)
        expect(drained).toHaveLength(resumeAttempts < 2 ? 1 : 0)
      }),
    )
  }

  it.effect("terminalizes a recovered subagent that exhausts its resume budget", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const parent = Session.ID.make("ses_subagent_exhausted_parent")
      const child = Session.ID.make("ses_subagent_exhausted_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, time_suspended: Date.now(), resume_attempts: 2 })
      yield* jobs.start({
        id: child,
        type: "subagent",
        recovery: {
          kind: "subagent",
          parentSessionID: parent,
          childSessionID: child,
          agent: "explore",
          description: "Exhausted inspection",
        },
        run: Effect.never,
      })
      yield* jobs.background(child)

      const parentWoken = yield* Deferred.make<void>()
      const drained: Session.ID[] = []
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const restarted = yield* Job.make.pipe(Effect.provideService(Scope.Scope, scope))
      const context = yield* buildExecution(
        scope,
        ({ sessionID }) =>
          Effect.sync(() => void drained.push(sessionID)).pipe(
            Effect.andThen(Deferred.succeed(parentWoken, undefined)),
          ),
        { maxAttempts: 2 },
        restarted,
      )
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions
      yield* Deferred.await(parentWoken)

      expect(drained).toEqual([parent])
      expect((yield* claims(database))[child]).toBe(false)
      expect(yield* SessionInbox.list(database.db, parent)).toMatchObject([
        {
          payload: {
            text: expect.stringContaining("will not be resumed automatically"),
            metadata: { source: "subagent", childID: child, state: "error" },
          },
        },
      ])
      expect(yield* restarted.pendingBackground).toEqual([])
    }),
  )

  it.effect("charges a suspended parent's restart attempt before a fast child can wake it", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const bus = yield* Bus.Service
      const jobs = yield* Job.Service
      const parent = Session.ID.make("ses_restart_order_parent")
      const child = Session.ID.make("ses_restart_order_child")
      yield* seedSessions(database, [parent], { time_suspended: Date.now(), resume_attempts: 1 })
      yield* seedSessions(database, [child], { parent_id: parent, time_suspended: Date.now() })
      yield* jobs.start({
        id: child,
        type: "subagent",
        recovery: {
          kind: "subagent",
          parentSessionID: parent,
          childSessionID: child,
          agent: "explore",
          description: "Fast inspection",
        },
        background: true,
        run: Effect.never,
      })

      const trace: string[] = []
      yield* bus.project(SessionEvent.Synthetic, (event) =>
        Effect.sync(() => void trace.push(`continue:${event.data.sessionID}`)),
      )

      const childStarted = yield* Deferred.make<number | undefined>()
      const childSawParentContinue = yield* Deferred.make<boolean>()
      const gate = yield* Deferred.make<void>()
      let parentDrains = 0
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const restarted = yield* Job.make.pipe(Effect.provideService(Scope.Scope, scope))
      const context = yield* buildExecution(
        scope,
        ({ sessionID }) =>
          Effect.gen(function* () {
            if (sessionID === child) {
              // The child settles immediately; it must already observe the parent's counted attempt.
              trace.push("child")
              yield* Deferred.succeed(childStarted, yield* attempts(database, parent))
              yield* Deferred.succeed(childSawParentContinue, trace.includes(`continue:${parent}`))
              return
            }
            parentDrains += 1
            yield* Deferred.await(gate)
          }),
        { maxAttempts: 2 },
        restarted,
      )
      const execution = Context.get(context, SessionExecution.Service)
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions

      expect(yield* Deferred.await(childStarted)).toBe(2)
      expect(yield* Deferred.await(childSawParentContinue)).toBe(true)
      expect(trace.indexOf(`continue:${parent}`)).toBeLessThan(trace.indexOf("child"))

      yield* Deferred.succeed(gate, undefined)
      yield* Effect.forEach([child, parent], execution.awaitIdle, { discard: true })
      expect(parentDrains).toBeGreaterThanOrEqual(1)
      // The report still arrives normally after the parent's own restart accounting.
      expect(yield* SessionInbox.list(database.db, parent)).toMatchObject([
        { payload: { metadata: { source: "subagent", childID: child, state: "completed" } } },
      ])
      expect(yield* claims(database)).toEqual({ [parent]: false, [child]: false })
      expect(yield* restarted.pendingBackground).toEqual([])
    }),
  )
})

describe("SessionDoorbell", () => {
  for (const settled of [false, true]) {
    it.effect(
      `a stop right after a report's acknowledgement keeps a ${settled ? "settled" : "stopping"} parent stopped`,
      () =>
        Effect.gen(function* () {
          const database = yield* Database.Service
          const base = yield* Job.Service
          const parent = Session.ID.make(`ses_ack_stop_parent_${settled}`)
          const child = Session.ID.make(`ses_ack_stop_child_${settled}`)
          yield* seedSessions(database, [parent])
          yield* seedSessions(database, [child], { parent_id: parent })
          const holder: { execution?: SessionExecution.Interface } = {}
          const stopped = yield* Deferred.make<void>()
          // The user stops the parent between the report's acknowledgement and the parent's poke.
          const jobs: Job.Interface = {
            ...base,
            completeBackground: (notificationID) =>
              base.completeBackground(notificationID).pipe(
                Effect.andThen(
                  Effect.suspend(() => {
                    const execution = holder.execution!
                    return execution
                      .interrupt(parent)
                      .pipe(
                        Effect.andThen(settled ? execution.awaitIdle(parent) : Effect.void),
                        Effect.andThen(Deferred.succeed(stopped, undefined)),
                      )
                  }),
                ),
              ),
          }
          const started = yield* Deferred.make<void>()
          const drained: Session.ID[] = []
          const context = yield* buildExecution(
            yield* Scope.fork(yield* Effect.scope),
            ({ sessionID }) =>
              Effect.sync(() => void drained.push(sessionID)).pipe(
                Effect.andThen(
                  sessionID === parent
                    ? Deferred.succeed(started, undefined).pipe(Effect.andThen(Effect.never))
                    : Effect.void,
                ),
              ),
            undefined,
            jobs,
          )
          const execution = Context.get(context, SessionExecution.Service)
          holder.execution = execution
          yield* execution.wake(parent)
          yield* Deferred.await(started)
          yield* jobs.start({
            id: child,
            type: "subagent",
            recovery: {
              kind: "subagent",
              parentSessionID: parent,
              childSessionID: child,
              agent: "general",
              description: "Inspect",
            },
            background: true,
            run: execution.resume(child).pipe(Effect.as("")),
          })
          yield* Deferred.await(stopped)
          yield* execution.awaitIdle(child)
          yield* execution.awaitIdle(parent)

          expect(drained.filter((id) => id === parent)).toHaveLength(1)
          expect(yield* SessionInbox.list(database.db, parent)).toHaveLength(1)
          expect(yield* doorbell(database, parent)).toBeNull()
          yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions
          yield* execution.awaitIdle(parent)
          expect(drained.filter((id) => id === parent)).toHaveLength(1)
        }),
    )
  }

  it.effect("an interrupt with resume leaves the steer ringing for a crash before the successor claims", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const base = yield* Job.Service
      const inbox = yield* SessionInbox.Service
      const sessionID = Session.ID.make("ses_resume_crash")
      yield* seedSessions(database, [sessionID])
      const images: Array<{ doorbell: SessionInbox.Promotable | null; ringing: boolean }> = []
      const armed = { value: false }
      // The successor's started hook reads the generation before it claims: the crash point.
      const jobs: Job.Interface = {
        ...base,
        currentGeneration: (id) =>
          Effect.gen(function* () {
            if (id === sessionID && armed.value && images.length === 0)
              images.push({
                doorbell: yield* doorbell(database, sessionID),
                ringing: (yield* SessionDoorbell.listRinging(database.db)).includes(sessionID),
              })
            return yield* base.currentGeneration(id)
          }),
      }
      const started = yield* Deferred.make<void>()
      const drains: Array<SessionInbox.Promotable | undefined> = []
      const context = yield* buildExecution(
        yield* Scope.fork(yield* Effect.scope),
        (input) =>
          Effect.suspend(() => {
            drains.push(input.promotable)
            if (drains.length > 1) return Effect.void
            return Deferred.succeed(started, undefined).pipe(Effect.andThen(Effect.never))
          }),
        undefined,
        jobs,
      )
      const execution = Context.get(context, SessionExecution.Service)
      yield* execution.wake(sessionID)
      yield* Deferred.await(started)
      yield* inbox.admit({
        id: SessionMessage.ID.create(),
        sessionID,
        item: { type: "synthetic", delivery: "steer", payload: SessionInbox.SyntheticPayload.make({ text: "report" }) },
        wake: "steer",
      })
      armed.value = true
      expect(yield* execution.interrupt(sessionID, { resume: true })).toBe(true)
      yield* execution.awaitIdle(sessionID)

      // A crash at that point restarts into Phase 4, which pokes every unclaimed ringing Session.
      expect(images).toEqual([{ doorbell: "steer", ringing: true }])
      expect(drains).toEqual(["input", "steer"])
      expect(yield* doorbell(database, sessionID)).toBeNull()
    }),
  )

  it.effect("a cancelled subagent persisted before a crash stays idle even when its doorbell rang", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const parent = Session.ID.make("ses_cancel_ring_parent")
      const child = Session.ID.make("ses_cancel_ring_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, time_suspended: Date.now(), doorbell: "steer" })
      yield* seedInbox(database, child, ["steer"])
      yield* jobs.start({
        id: child,
        type: "subagent",
        recovery: {
          kind: "subagent",
          childSessionID: child,
          parentSessionID: parent,
          agent: "general",
          description: "Inspect",
        },
        background: true,
        run: Effect.never,
      })
      yield* jobs.cancel(child)
      const scope = yield* Scope.fork(yield* Effect.scope)
      const restarted = yield* Job.make.pipe(Scope.provide(scope))
      const drained: Session.ID[] = []
      const context = yield* buildExecution(
        scope,
        ({ sessionID }) => Effect.sync(() => void drained.push(sessionID)),
        undefined,
        restarted,
      )
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions
      yield* Context.get(context, SessionExecution.Service).awaitIdle(parent)
      yield* Context.get(context, SessionExecution.Service).awaitIdle(child)
      expect(drained).toEqual([parent])
      expect(yield* doorbell(database, child)).toBeNull()
      expect((yield* claims(database))[child]).toBe(false)
    }),
  )

  it.effect("a coalesced drain that fails does not leave a wake for the next boot", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const inbox = yield* SessionInbox.Service
      const sessionID = Session.ID.make("ses_failed_coalesced")
      yield* seedSessions(database, [sessionID])
      const started = yield* Deferred.make<void>()
      const gate = yield* Deferred.make<void>()
      let drains = 0
      const context = yield* buildExecution(yield* Scope.fork(yield* Effect.scope), () =>
        Effect.suspend(() => {
          drains++
          if (drains > 1)
            return Effect.fail(
              new AIError({
                reason: new AIError.Network({ message: "down", transport: "http", operation: "request" }),
              }),
            )
          return Deferred.succeed(started, undefined).pipe(Effect.andThen(Deferred.await(gate)))
        }),
      )
      const execution = Context.get(context, SessionExecution.Service)
      yield* execution.wake(sessionID)
      yield* Deferred.await(started)
      yield* inbox.admit({
        id: SessionMessage.ID.create(),
        sessionID,
        item: { type: "synthetic", delivery: "steer", payload: SessionInbox.SyntheticPayload.make({ text: "report" }) },
        wake: "steer",
      })
      yield* execution.poke(sessionID)
      yield* Deferred.succeed(gate, undefined)
      yield* execution.awaitIdle(sessionID)
      expect(drains).toBe(2)
      expect(yield* doorbell(database, sessionID)).toBeNull()
      expect((yield* claims(database))[sessionID]).toBe(false)

      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions
      yield* execution.awaitIdle(sessionID)
      expect(drains).toBe(2)
    }),
  )

  it.effect("abandons the whole subtree under a deleted root", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const child = Session.ID.make("ses_orphan_child")
      const grandchild = Session.ID.make("ses_orphan_grandchild")
      yield* seedSessions(database, [child], {
        parent_id: Session.ID.make("ses_orphan_deleted_root"),
        time_suspended: Date.now(),
      })
      yield* seedSessions(database, [grandchild], { parent_id: child, time_suspended: Date.now(), doorbell: "steer" })
      yield* seedSubagentRow(database, { parent: child, child: grandchild, status: "running" })
      const drained: Session.ID[] = []
      const context = yield* buildExecution(yield* Scope.fork(yield* Effect.scope), ({ sessionID }) =>
        Effect.sync(() => void drained.push(sessionID)),
      )
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions
      yield* Context.get(context, SessionExecution.Service).awaitIdle(grandchild)
      expect(drained).toEqual([])
      expect(yield* claims(database)).toMatchObject({ [child]: false, [grandchild]: false })
      expect(yield* doorbell(database, grandchild)).toBeNull()
      expect(yield* (yield* Job.Service).pendingBackground).toEqual([])
    }),
  )

  it.effect("abandons a dead agent() child with its subtree, dropping reports owed to it", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const parent = Session.ID.make("ses_agent_parent")
      const agent = Session.ID.make("ses_agent_child")
      const running = Session.ID.make("ses_agent_running_grandchild")
      const finished = Session.ID.make("ses_agent_finished_grandchild")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [agent], {
        parent_id: parent,
        time_suspended: Date.now(),
        metadata: { [CodeModeAgents.METADATA_KEY]: { childID: agent, structured: false } },
      })
      yield* seedSessions(database, [running], { parent_id: agent, time_suspended: Date.now() })
      yield* seedSessions(database, [finished], { parent_id: agent })
      yield* seedSubagentRow(database, { parent: agent, child: running, status: "running" })
      yield* seedSubagentRow(database, { parent: agent, child: finished, status: "completed" })
      const drained: Session.ID[] = []
      const context = yield* buildExecution(yield* Scope.fork(yield* Effect.scope), ({ sessionID }) =>
        Effect.sync(() => void drained.push(sessionID)),
      )
      const execution = Context.get(context, SessionExecution.Service)
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions
      yield* execution.awaitIdle(agent)
      yield* execution.awaitIdle(running)
      expect(drained).toEqual([])
      expect(yield* claims(database)).toMatchObject({ [parent]: false, [agent]: false, [running]: false })
      // A dead worker is read-only: reports owed to it are dropped, not admitted.
      expect(yield* SessionInbox.list(database.db, agent)).toHaveLength(0)
      expect(yield* doorbell(database, agent)).toBeNull()
      expect(yield* (yield* Job.Service).pendingBackground).toEqual([])
    }),
  )

  it.effect("prompting an archived Session rings and drains its doorbell while it stays archived", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const bus = yield* Bus.Service
      const inbox = yield* SessionInbox.Service
      const sessionID = Session.ID.make("ses_archived_prompt")
      yield* seedSessions(database, [sessionID])
      yield* bus.publish(SessionEvent.Archived, { sessionID })
      const drains: Array<SessionInbox.Promotable | undefined> = []
      const context = yield* buildExecution(yield* Scope.fork(yield* Effect.scope), (input) =>
        Effect.sync(() => void drains.push(input.promotable)),
      )
      const execution = Context.get(context, SessionExecution.Service)
      // What `Session.prompt` does with the default `resume`: admit with an input wake, then poke.
      yield* inbox
        .admit({
          id: SessionMessage.ID.create(),
          sessionID,
          item: { type: "synthetic", delivery: "steer", payload: SessionInbox.SyntheticPayload.make({ text: "hi" }) },
          wake: "input",
        })
        .pipe(Effect.orDie)
      expect(yield* doorbell(database, sessionID)).toBe("input")
      expect(yield* SessionDoorbell.listRinging(database.db)).toContain(sessionID)
      yield* execution.poke(sessionID)
      yield* execution.awaitIdle(sessionID)
      expect(drains).toEqual(["input"])
      expect(yield* doorbell(database, sessionID)).toBeNull()
      const row = yield* database.db
        .select({ archived: SessionTable.time_archived })
        .from(SessionTable)
        .where(eq(SessionTable.id, sessionID))
        .get()
        .pipe(Effect.orDie)
      expect(row?.archived).toEqual(expect.any(Number))
    }),
  )

  it.effect("an idle Session stopped between admission and its poke stays stopped", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const sessionID = Session.ID.make("ses_idle_stop_ringing")
      yield* seedSessions(database, [sessionID])
      // Admission rang the doorbell in its own transaction; the user stops before its poke lands.
      yield* seedInbox(database, sessionID, ["steer"])
      yield* SessionDoorbell.ring(database.db, sessionID, "steer")
      const drained: Session.ID[] = []
      const context = yield* buildExecution(yield* Scope.fork(yield* Effect.scope), ({ sessionID }) =>
        Effect.sync(() => void drained.push(sessionID)),
      )
      const execution = Context.get(context, SessionExecution.Service)
      expect(yield* execution.interrupt(sessionID)).toBe(false)
      yield* execution.poke(sessionID)
      yield* execution.awaitIdle(sessionID)
      expect(drained).toEqual([])
      expect(yield* doorbell(database, sessionID)).toBeNull()
      expect(yield* SessionInbox.list(database.db, sessionID)).toHaveLength(1)
    }),
  )

  it.effect("a second stop during slow cleanup silences work admitted since the first", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const sessionID = Session.ID.make("ses_second_stop")
      yield* seedSessions(database, [sessionID])
      const started = yield* Deferred.make<void>()
      const cleaning = yield* Deferred.make<void>()
      const gate = yield* Deferred.make<void>()
      const drains: Array<SessionInbox.Promotable | undefined> = []
      const context = yield* buildExecution(yield* Scope.fork(yield* Effect.scope), (input) =>
        Effect.suspend(() => {
          drains.push(input.promotable)
          return Deferred.succeed(started, undefined).pipe(
            Effect.andThen(Effect.never),
            Effect.onInterrupt(() => Deferred.succeed(cleaning, undefined).pipe(Effect.andThen(Deferred.await(gate)))),
          )
        }),
      )
      const execution = Context.get(context, SessionExecution.Service)
      yield* execution.wake(sessionID)
      yield* Deferred.await(started)
      expect(yield* execution.interrupt(sessionID)).toBe(true)
      yield* Deferred.await(cleaning)
      // A prompt admitted during cleanup would start the next busy period, but the user stops again.
      yield* seedInbox(database, sessionID, ["queue"])
      yield* SessionDoorbell.ring(database.db, sessionID, "input")
      yield* execution.poke(sessionID)
      expect(yield* execution.interrupt(sessionID)).toBe(false)
      yield* Deferred.succeed(gate, undefined)
      yield* execution.awaitIdle(sessionID)
      expect(drains).toEqual(["input"])
      expect(yield* doorbell(database, sessionID)).toBeNull()
    }),
  )

  for (const mode of ["stop", "resume", "prompt"] as const) {
    it.effect(`a ${mode} landing before the start claims keeps the doorbell and stops its joiner`, () =>
      Effect.gen(function* () {
        const database = yield* Database.Service
        const base = yield* Job.Service
        const inbox = yield* SessionInbox.Service
        const sessionID = Session.ID.make(`ses_stop_before_claim_${mode}`)
        yield* seedSessions(database, [sessionID])
        yield* seedInbox(database, sessionID, ["steer"])
        yield* SessionDoorbell.ring(database.db, sessionID, "steer")
        const holder: { execution?: SessionExecution.Interface } = {}
        const armed = { value: true }
        // The started hook reads the generation before its claim commits: the stop lands there.
        const jobs: Job.Interface = {
          ...base,
          currentGeneration: (id) =>
            Effect.suspend(() => {
              if (id !== sessionID || !armed.value) return base.currentGeneration(id)
              armed.value = false
              const execution = holder.execution!
              return execution.interrupt(sessionID, { resume: mode === "resume" }).pipe(
                Effect.andThen(
                  mode === "prompt"
                    ? inbox
                        .admit({
                          id: SessionMessage.ID.create(),
                          sessionID,
                          item: {
                            type: "synthetic",
                            delivery: "queue",
                            payload: SessionInbox.SyntheticPayload.make({ text: "next" }),
                          },
                          wake: "input",
                        })
                        .pipe(Effect.orDie, Effect.andThen(execution.poke(sessionID)))
                    : Effect.void,
                ),
                Effect.andThen(base.currentGeneration(id)),
              )
            }),
        }
        const drains: Array<SessionInbox.Promotable | undefined> = []
        const context = yield* buildExecution(
          yield* Scope.fork(yield* Effect.scope),
          (input) => Effect.sync(() => void drains.push(input.promotable)),
          undefined,
          jobs,
        )
        const execution = Context.get(context, SessionExecution.Service)
        holder.execution = execution
        yield* execution.poke(sessionID)
        // Joins the unstarted execution before the stop lands.
        const joiner = yield* execution
          .resume(sessionID)
          .pipe(Effect.exit, Effect.forkChild({ startImmediately: true }))
        const exit = yield* Fiber.join(joiner)
        expect(Exit.isFailure(exit) && Cause.hasInterrupts(exit.cause)).toBe(true)
        yield* execution.awaitIdle(sessionID)
        const expected: Record<typeof mode, SessionInbox.Promotable[]> = {
          stop: [],
          resume: ["steer"],
          prompt: ["input"],
        }
        expect(drains).toEqual(expected[mode])
        expect(yield* doorbell(database, sessionID)).toBeNull()
        expect((yield* claims(database))[sessionID]).toBe(false)
      }),
    )
  }

  it.effect("abandons an idle agent() child's running grandchild without reviving the child", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const parent = Session.ID.make("ses_idle_agent_parent")
      const agent = Session.ID.make("ses_idle_agent_child")
      const running = Session.ID.make("ses_idle_agent_running")
      const finished = Session.ID.make("ses_idle_agent_finished")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [agent], {
        parent_id: parent,
        metadata: { [CodeModeAgents.METADATA_KEY]: { childID: agent, structured: false } },
      })
      yield* seedSessions(database, [running], { parent_id: agent, time_suspended: Date.now() })
      yield* seedSessions(database, [finished], { parent_id: agent })
      yield* seedSubagentRow(database, { parent: agent, child: running, status: "running" })
      yield* seedSubagentRow(database, { parent: agent, child: finished, status: "completed" })
      const drained: Session.ID[] = []
      const context = yield* buildExecution(yield* Scope.fork(yield* Effect.scope), ({ sessionID }) =>
        Effect.sync(() => void drained.push(sessionID)),
      )
      const execution = Context.get(context, SessionExecution.Service)
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions
      yield* Effect.forEach([parent, agent, running], execution.awaitIdle, { discard: true })
      expect(drained).toEqual([])
      expect(yield* claims(database)).toMatchObject({ [parent]: false, [agent]: false, [running]: false })
      // The idle agent() child is a dead worker too: the settled report owed to it is dropped.
      expect(yield* SessionInbox.list(database.db, agent)).toHaveLength(0)
      expect(yield* doorbell(database, agent)).toBeNull()
      expect(yield* (yield* Job.Service).pendingBackground).toEqual([])
    }),
  )

  it.effect("drops a follow-up Job on a dead worker but keeps workers this process holds open", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const store = yield* SessionStore.Service
      const parent = Session.ID.make("ses_followup_parent")
      const agent = Session.ID.make("ses_followup_agent")
      const open = Session.ID.make("ses_followup_open_worker")
      const kept = Session.ID.make("ses_followup_kept_grandchild")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [agent], {
        parent_id: parent,
        time_suspended: Date.now(),
        metadata: { [CodeModeAgents.METADATA_KEY]: { childID: agent, structured: false } },
      })
      yield* seedSubagentRow(database, { parent, child: agent, status: "running" })
      yield* seedSessions(database, [open], {
        parent_id: parent,
        metadata: { [CodeModeAgents.METADATA_KEY]: { childID: open, structured: false } },
      })
      yield* seedSessions(database, [kept], { parent_id: open, doorbell: "steer" })
      CodeModeAgents.openWorker(open)
      yield* Effect.addFinalizer(() => Effect.sync(() => CodeModeAgents.releaseWorker(open)))
      const drained: Session.ID[] = []
      const context = yield* buildExecution(yield* Scope.fork(yield* Effect.scope), ({ sessionID }) =>
        Effect.sync(() => void drained.push(sessionID)),
      )
      const execution = Context.get(context, SessionExecution.Service)
      yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions
      yield* Effect.forEach([parent, agent, kept], execution.awaitIdle, { discard: true })
      // The orphaned worker is closed and never resumed; the open worker's subtree still drains.
      expect(drained).toEqual([kept])
      expect(yield* claims(database)).toMatchObject({ [agent]: false })
      expect(yield* (yield* Job.Service).pendingBackground).toEqual([])
      expect(CodeModeAgents.isClosedWorker(agent, (yield* store.get(agent))?.metadata)).toBe(true)
    }),
  )
})

describe("SessionExecution interrupt continuation", () => {
  it.effect("resumes only steering input after an interrupt with continue", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const sessionID = Session.ID.make("ses_continue_steer")
      yield* seedSessions(database, [sessionID])
      yield* seedInbox(database, sessionID, ["steer", "queue"])

      const draining = yield* Deferred.make<void>()
      const drains: Array<{ at?: SessionRunner.Position; promotable?: SessionInbox.Promotable }> = []
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, (input) =>
        Effect.suspend(() => {
          drains.push({ at: input.at, promotable: input.promotable })
          if (drains.length > 1) return Effect.void
          return Deferred.succeed(draining, undefined).pipe(Effect.andThen(Effect.never))
        }),
      )
      const execution = Context.get(context, SessionExecution.Service)
      yield* execution.resume(sessionID).pipe(Effect.forkScoped)
      yield* Deferred.await(draining)

      yield* execution.interrupt(sessionID, { resume: true })
      yield* execution.awaitIdle(sessionID)

      // The successor drain is steer-scoped: queued next-turn work stays parked.
      expect(drains).toEqual([
        { at: { _tag: "Fresh", forced: true }, promotable: "input" },
        { at: { _tag: "Fresh", forced: false }, promotable: "steer" },
      ])
    }),
  )

  it.effect("stays parked after an interrupt with continue when only queued work remains", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const sessionID = Session.ID.make("ses_continue_parked")
      yield* seedSessions(database, [sessionID])
      yield* seedInbox(database, sessionID, ["queue"])

      const draining = yield* Deferred.make<void>()
      const drains: Array<SessionInbox.Promotable | undefined> = []
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, (input) =>
        Effect.suspend(() => {
          drains.push(input.promotable)
          return Deferred.succeed(draining, undefined).pipe(Effect.andThen(Effect.never))
        }),
      )
      const execution = Context.get(context, SessionExecution.Service)
      yield* execution.resume(sessionID).pipe(Effect.forkScoped)
      yield* Deferred.await(draining)

      yield* execution.interrupt(sessionID, { resume: true })
      yield* execution.awaitIdle(sessionID)

      expect(drains).toEqual(["input"])
      expect(yield* execution.active).toEqual(new Set())
    }),
  )

  it.effect("an idle interrupt with continue resumes pending steers", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const sessionID = Session.ID.make("ses_continue_idle")
      yield* seedSessions(database, [sessionID])
      yield* seedInbox(database, sessionID, ["steer"])

      const drains: Array<{ at?: SessionRunner.Position; promotable?: SessionInbox.Promotable }> = []
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, (input) =>
        Effect.sync(() => void drains.push({ at: input.at, promotable: input.promotable })),
      )
      const execution = Context.get(context, SessionExecution.Service)

      yield* execution.interrupt(sessionID, { resume: true })
      yield* execution.awaitIdle(sessionID)

      expect(drains).toEqual([{ at: { _tag: "Fresh", forced: false }, promotable: "steer" }])
    }),
  )

  it.effect("an interrupt with continue resumes a queued compaction next in line", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const sessionID = Session.ID.make("ses_continue_compaction")
      yield* seedSessions(database, [sessionID])
      yield* seedInbox(database, sessionID, [{ delivery: "queue", type: "compaction" }])

      const draining = yield* Deferred.make<void>()
      const drains: Array<{ at?: SessionRunner.Position; promotable?: SessionInbox.Promotable }> = []
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, (input) =>
        Effect.suspend(() => {
          drains.push({ at: input.at, promotable: input.promotable })
          if (drains.length > 1) return Effect.void
          return Deferred.succeed(draining, undefined).pipe(Effect.andThen(Effect.never))
        }),
      )
      const execution = Context.get(context, SessionExecution.Service)
      yield* execution.resume(sessionID).pipe(Effect.forkScoped)
      yield* Deferred.await(draining)

      yield* execution.interrupt(sessionID, { resume: true })
      yield* execution.awaitIdle(sessionID)

      // Control work is housekeeping, not next-turn input: continue runs it.
      expect(drains).toEqual([
        { at: { _tag: "Fresh", forced: true }, promotable: "input" },
        { at: { _tag: "Fresh", forced: false }, promotable: "steer" },
      ])
    }),
  )

  it.effect("keeps a control item parked behind a queued prompt on continue", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const sessionID = Session.ID.make("ses_continue_control_behind")
      yield* seedSessions(database, [sessionID])
      yield* seedInbox(database, sessionID, ["queue", { delivery: "queue", type: "compaction" }])

      const drains: Array<{ at?: SessionRunner.Position; promotable?: SessionInbox.Promotable }> = []
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, (input) =>
        Effect.sync(() => void drains.push({ at: input.at, promotable: input.promotable })),
      )
      const execution = Context.get(context, SessionExecution.Service)

      yield* execution.interrupt(sessionID, { resume: true })
      yield* execution.awaitIdle(sessionID)

      // The queued prompt is next in line; the compaction behind it waits its turn.
      expect(drains).toEqual([])
    }),
  )
})

function seedBackground(
  jobs: Job.Interface,
  sessionID: Session.ID,
  background: ReadonlyArray<{ readonly id: string; readonly shellID: string; readonly command: string }>,
) {
  return Effect.forEach(
    background,
    (job) =>
      Effect.gen(function* () {
        yield* jobs.start({
          id: job.id,
          type: "shell",
          recovery: { kind: "shell", sessionID, shellID: job.shellID, command: job.command },
          run: Effect.never,
        })
        yield* jobs.background(job.id)
      }),
    { discard: true },
  )
}

/** Plain deliveries seed user prompts; objects seed control items. */
function seedInbox(
  database: Database.Service["Service"],
  sessionID: Session.ID,
  items: ReadonlyArray<
    SessionInbox.Delivery | { readonly delivery: SessionInbox.Delivery; readonly type: "compaction" }
  >,
) {
  return database.db
    .insert(SessionInboxTable)
    .values(
      items.map((item, index) => {
        const entry = typeof item === "string" ? { delivery: item, type: "user" as const } : item
        return {
          id: SessionMessage.ID.create(),
          session_id: sessionID,
          type: entry.type,
          payload: entry.type === "user" ? { text: "queued prompt" } : {},
          delivery: entry.delivery,
          enqueued_seq: index + 1,
        }
      }),
    )
    .run()
    .pipe(Effect.orDie)
}

function seedSessions(
  database: Database.Service["Service"],
  sessionIDs: ReadonlyArray<Session.ID>,
  values: Partial<
    Pick<
      typeof SessionTable.$inferInsert,
      "time_suspended" | "resume_attempts" | "parent_id" | "permission" | "doorbell" | "metadata"
    >
  > = {},
) {
  return Effect.gen(function* () {
    yield* database.db
      .insert(ProjectTable)
      .values({ id: Project.ID.global, worktree: AbsolutePath.make("/project"), sandboxes: [] })
      .onConflictDoNothing()
      .run()
      .pipe(Effect.orDie)
    yield* database.db
      .insert(SessionTable)
      .values(
        sessionIDs.map((id) => ({
          id,
          project_id: Project.ID.global,
          slug: id,
          directory: "/project",
          title: id,
          version: "test",
          ...values,
        })),
      )
      .run()
      .pipe(Effect.orDie)
  })
}

function doorbell(database: Database.Service["Service"], sessionID: Session.ID) {
  return database.db
    .select({ doorbell: SessionTable.doorbell })
    .from(SessionTable)
    .where(eq(SessionTable.id, sessionID))
    .get()
    .pipe(
      Effect.orDie,
      Effect.map((row) => row?.doorbell ?? null),
    )
}

/** An outbox row for a subagent Job, as a crash leaves it. */
function seedSubagentRow(
  database: Database.Service["Service"],
  input: { readonly parent: Session.ID; readonly child: Session.ID; readonly status: Job.Status },
) {
  const recovery = {
    kind: "subagent" as const,
    parentSessionID: input.parent,
    childSessionID: input.child,
    agent: "general",
    description: "Inspect",
  }
  return database.db
    .insert(JobTable)
    .values({
      notification_id: SessionMessage.ID.create(),
      id: input.child,
      session_id: input.parent,
      child_session_id: input.child,
      kind: "subagent",
      title: "Inspect",
      status: input.status,
      ...(input.status === "completed" ? { output: "done" } : {}),
      recovery,
    })
    .run()
    .pipe(Effect.orDie)
}

function claims(database: Database.Service["Service"]) {
  return database.db
    .select({ id: SessionTable.id, claimed: SessionTable.time_suspended })
    .from(SessionTable)
    .all()
    .pipe(
      Effect.orDie,
      Effect.map((rows) => Object.fromEntries(rows.map((row) => [row.id, row.claimed !== null]))),
    )
}

function attempts(database: Database.Service["Service"], sessionID: Session.ID) {
  return database.db
    .select({ attempts: SessionTable.resume_attempts })
    .from(SessionTable)
    .where(eq(SessionTable.id, sessionID))
    .get()
    .pipe(
      Effect.orDie,
      Effect.map((row) => row?.attempts),
    )
}

/** Builds the local execution layer plus the restart actions against the test harness services. */
function buildExecution(
  scope: Scope.Closeable,
  drain: (
    input: Parameters<SessionRunner.Interface["drain"]>[0],
  ) => Effect.Effect<void, SessionRunner.RunError, SessionInbox.Service>,
  options?: SessionRestart.Options,
  overrideJobs?: Job.Interface,
  shell?: Shell.Interface,
  // Extra Location services, such as those a recovered video job continues with.
  extra?: Layer.Layer<never>,
  restart?: {
    // Defaults to full_codemode on, as the locations that save durable data run.
    readonly flagOverrides?: string
  },
) {
  return Effect.gen(function* () {
    const database = yield* Database.Service
    const bus = yield* Bus.Service
    const store = yield* SessionStore.Service
    const jobs = overrideJobs ?? (yield* Job.Service)
    const sessions = yield* Session.Service
    const inbox = yield* SessionInbox.Service
    const sessionLayer = Layer.effect(
      Session.Service,
      Effect.gen(function* () {
        const execution = yield* SessionExecution.Service
        return Session.Service.of({
          ...sessions,
          synthetic: (input) =>
            sessions
              .synthetic({ ...input, resume: false })
              .pipe(Effect.tap(() => (input.resume === false ? Effect.void : execution.wake(input.sessionID)))),
        })
      }),
    )
    const runner = Layer.succeed(
      SessionRunner.Service,
      SessionRunner.Service.of({
        drain: (input) =>
          drain(input).pipe(
            Effect.provideService(SessionInbox.Service, inbox),
            Effect.as(SessionRunner.DrainResult.Complete()),
          ),
      }),
    )
    const locations = Layer.effect(
      LocationServiceMap.Service,
      makeLocationServiceMap(
        () =>
          // The local execution test only needs the Session runner (and the Shell, if given) from the Location graph.
          // oxlint-disable-next-line typescript-eslint/no-unsafe-type-assertion
          Layer.mergeAll(
            runner,
            Flag.testLayer([], { overrides: restart?.flagOverrides ?? "full_codemode" }),
            shell ? Layer.succeed(Shell.Service, shell) : Layer.empty,
            extra ?? Layer.empty,
          ) as unknown as Layer.Layer<LocationServices, FileSystem.DirectoryNotFoundError>,
      ),
    )
    return yield* Layer.buildWithScope(
      SessionRestart.layer(options).pipe(
        Layer.provideMerge(sessionLayer),
        Layer.provideMerge(Layer.fresh(SessionExecution.layer)),
        Layer.provide(Layer.succeed(Database.Service, database)),
        Layer.provide(Layer.succeed(Bus.Service, bus)),
        Layer.provide(Layer.succeed(SessionStore.Service, store)),
        Layer.provide(Layer.succeed(Job.Service, jobs)),
        Layer.provide(
          Layer.succeed(
            Shell.Daemon,
            Shell.Daemon.of({
              at: () => Effect.die("the harness has no daemon registry"),
              watch: (effect) => effect.pipe(Effect.ignore, Effect.forkIn(scope), Effect.asVoid),
              handoffPrepared: () => false,
            }),
          ),
        ),
        Layer.provide(Layer.succeed(SessionInbox.Service, inbox)),
        // Do not reuse the outer harness's selector with its already-captured Location map.
        Layer.provide(
          AppNodeBuilder.build(Instance.node, [LocationServiceMap.node.replace(locations)]).pipe(Layer.fresh),
        ),
      ),
      scope,
    )
  })
}

/** Records a shell call the model made that is still running, as a killed server leaves it. */
function seedShellCall(bus: Bus.Interface, sessionID: Session.ID, callID: string) {
  return Effect.gen(function* () {
    const assistantMessageID = SessionMessage.ID.create()
    yield* bus.publish(SessionEvent.Step.Started, {
      sessionID,
      assistantMessageID,
      agent: Agent.ID.make("build"),
      model: { id: ID.make("fake-model"), providerID: Provider.ID.make("fake") },
      started: 0,
    })
    yield* bus.publish(SessionEvent.Tool.Input.Started, { sessionID, assistantMessageID, id: callID, name: "shell" })
    yield* bus.publish(SessionEvent.Tool.Called, {
      sessionID,
      assistantMessageID,
      id: callID,
      input: { command: "work" },
      executed: false,
    })
    return assistantMessageID
  })
}

/** Records a running tool call, with the durable data a previous server saved on its part when given. */
function seedToolCall(bus: Bus.Interface, sessionID: Session.ID, callID: string, name: string, data?: Schema.Json) {
  return Effect.gen(function* () {
    const assistantMessageID = SessionMessage.ID.create()
    yield* bus.publish(SessionEvent.Step.Started, {
      sessionID,
      assistantMessageID,
      agent: Agent.ID.make("build"),
      model: { id: ID.make("fake-model"), providerID: Provider.ID.make("fake") },
      started: 0,
    })
    yield* bus.publish(SessionEvent.Tool.Input.Started, { sessionID, assistantMessageID, id: callID, name })
    yield* bus.publish(SessionEvent.Tool.Called, {
      sessionID,
      assistantMessageID,
      id: callID,
      input: {},
      executed: false,
    })
    if (data !== undefined)
      yield* bus.publish(SessionEvent.Tool.Durable, { sessionID, assistantMessageID, id: callID, data })
    return { assistantMessageID, callID }
  })
}

function shellCallState(store: SessionStore.Interface, sessionID: Session.ID) {
  return store.context(sessionID).pipe(
    Effect.map((messages) =>
      messages.flatMap((message) =>
        message.type === "assistant"
          ? message.content.flatMap((part) => (part.type === "tool" ? [part.state] : []))
          : [],
      ),
    ),
    Effect.map((states) => states[0]),
  )
}

function shellNotices(store: SessionStore.Interface, sessionID: Session.ID) {
  return store
    .context(sessionID)
    .pipe(
      Effect.map((messages) =>
        messages.filter((message) => message.type === "synthetic" && message.metadata?.source === "shell"),
      ),
    )
}

describe("SessionExecution failed drain settlement", () => {
  it.effect("does not publish a phantom success after a failed coalesced turn", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const bus = yield* Bus.Service
      const inbox = yield* SessionInbox.Service
      const sessionID = Session.ID.make("ses_f8_phantom_wake")
      yield* seedSessions(database, [sessionID])
      const started = yield* Deferred.make<void>()
      const gate = yield* Deferred.make<void>()
      const events: string[] = []
      yield* bus
        .subscribe([SessionEvent.Execution.Started, SessionEvent.Execution.Failed, SessionEvent.Execution.Succeeded])
        .pipe(
          Stream.runForEach((event) => Effect.sync(() => void events.push(event.type))),
          Effect.forkScoped({ startImmediately: true }),
        )
      const failure = new AIError({
        reason: new AIError.Network({ message: "Invalid request", transport: "http", operation: "request" }),
      })
      let drains = 0
      const context = yield* buildExecution(yield* Scope.fork(yield* Effect.scope), () =>
        Effect.gen(function* () {
          drains++
          if (drains > 1) return
          yield* Deferred.succeed(started, undefined)
          yield* Deferred.await(gate)
          // The drain promotes the coalesced input at its between-turns boundary, then the
          // turn the promoted input started fails. The wake from its admission was already
          // served by this drain, so nothing is left for a successor to run.
          yield* inbox.promote(sessionID, "input")
          return yield* Effect.fail(failure)
        }),
      )
      const execution = Context.get(context, SessionExecution.Service)
      yield* execution.wake(sessionID)
      yield* Deferred.await(started)
      yield* inbox.admit({
        id: SessionMessage.ID.create(),
        sessionID,
        item: { type: "synthetic", payload: { text: "Second turn" }, delivery: "steer" },
      })
      yield* execution.wake(sessionID)
      yield* Deferred.succeed(gate, undefined)
      yield* execution.awaitIdle(sessionID)

      expect(events).toEqual([SessionEvent.Execution.Started.type, SessionEvent.Execution.Failed.type])
      expect(drains).toBe(1)
    }),
  )

  it.effect("re-arms a queued prompt when the follow-up steering drain fails", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const inbox = yield* SessionInbox.Service
      const sessionID = Session.ID.make("ses_failed_followup_queue")
      yield* seedSessions(database, [sessionID])
      yield* seedInbox(database, sessionID, ["steer"])

      const firstStarted = yield* Deferred.make<void>()
      const firstGate = yield* Deferred.make<void>()
      const drains: Array<{ promotable?: SessionInbox.Promotable; promoted: number | undefined }> = []
      const failure = new AIError({
        reason: new AIError.Network({ message: "down", transport: "http", operation: "request" }),
      })
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, (input) =>
        Effect.gen(function* () {
          // One boundary like the runner's entry: steers first, a queued prompt only when none is left.
          const promoted = yield* inbox.promote(sessionID, input.promotable ?? "input")
          drains.push({ promotable: input.promotable, promoted })
          if (drains.length === 1) {
            yield* Deferred.succeed(firstStarted, undefined)
            yield* Deferred.await(firstGate)
          }
          return yield* Effect.fail(failure)
        }),
      )
      const execution = Context.get(context, SessionExecution.Service)
      yield* execution.resume(sessionID).pipe(Effect.forkScoped)
      yield* Deferred.await(firstStarted)

      // A steer and a queued prompt arrive during the first step. The step fails, and the
      // follow-up drain spends its wake on the steer before failing too: only a third drain can
      // deliver the queued prompt.
      yield* seedInbox(database, sessionID, ["steer", "queue"])
      yield* execution.wake(sessionID)
      yield* Deferred.succeed(firstGate, undefined)
      yield* execution.awaitIdle(sessionID)

      expect(yield* SessionInbox.has(database.db, sessionID, "queue")).toBe(false)
      expect(drains.map((drain) => drain.promotable)).toEqual(["input", "input", "input"])
      expect(drains.map((drain) => drain.promoted)).toEqual([1, 1, 1])
    }),
  )

  it.effect("re-arms a steered prompt behind a consumed control item after a failed drain", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const bus = yield* Bus.Service
      const inbox = yield* SessionInbox.Service
      const store = yield* SessionStore.Service
      const sessionID = Session.ID.make("ses_failed_control_steer")
      yield* seedSessions(database, [sessionID])
      const compactionID = SessionMessage.ID.create()
      yield* database.db
        .insert(SessionInboxTable)
        .values([
          {
            id: compactionID,
            session_id: sessionID,
            type: "compaction",
            payload: {},
            delivery: "steer",
            enqueued_seq: 1,
          },
          {
            id: SessionMessage.ID.create(),
            session_id: sessionID,
            type: "user",
            payload: { text: "queued prompt" },
            delivery: "steer",
            enqueued_seq: 2,
          },
        ])
        .run()
        .pipe(Effect.orDie)
      const failure = new AIError({
        reason: new AIError.Network({ message: "down", transport: "http", operation: "request" }),
      })
      let drains = 0
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, ({ promotable }) =>
        Effect.gen(function* () {
          drains++
          if (drains === 1) {
            yield* bus.publish(SessionEvent.InboxDelivered, { sessionID, inboxID: compactionID })
            return yield* Effect.fail(failure)
          }
          yield* inbox.promote(sessionID, promotable ?? "input")
        }),
      )
      const execution = Context.get(context, SessionExecution.Service)
      yield* execution.wake(sessionID, "steer")
      yield* execution.awaitIdle(sessionID)

      expect(drains).toBe(2)
      expect(yield* doorbell(database, sessionID)).toBeNull()
      expect(yield* SessionInbox.list(database.db, sessionID)).toEqual([])
      const messages = yield* store.messages({ sessionID, order: "asc" })
      expect(messages.some((message) => message.type === "user" && message.text === "queued prompt")).toBe(true)
    }),
  )

  it.effect("keeps the doorbell silent when a user interrupt races a failed drain", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const bus = yield* Bus.Service
      const sessionID = Session.ID.make("ses_failed_control_interrupt")
      yield* seedSessions(database, [sessionID])
      const compactionID = SessionMessage.ID.create()
      yield* database.db
        .insert(SessionInboxTable)
        .values([
          {
            id: compactionID,
            session_id: sessionID,
            type: "compaction",
            payload: {},
            delivery: "steer",
            enqueued_seq: 1,
          },
          {
            id: SessionMessage.ID.create(),
            session_id: sessionID,
            type: "user",
            payload: { text: "queued prompt" },
            delivery: "steer",
            enqueued_seq: 2,
          },
        ])
        .run()
        .pipe(Effect.orDie)
      const failure = new AIError({
        reason: new AIError.Network({ message: "down", transport: "http", operation: "request" }),
      })
      let interruptSession: ((id: Session.ID) => Effect.Effect<boolean>) | undefined
      let drains = 0
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, () =>
        Effect.uninterruptible(
          Effect.gen(function* () {
            drains++
            if (drains > 1) return
            yield* bus.publish(SessionEvent.InboxDelivered, { sessionID, inboxID: compactionID })
            const stop = interruptSession
            if (stop === undefined) return yield* Effect.die("missing execution")
            yield* stop(sessionID)
            return yield* Effect.fail(failure)
          }),
        ),
      )
      const execution = Context.get(context, SessionExecution.Service)
      interruptSession = execution.interrupt
      yield* execution.wake(sessionID, "steer")
      yield* execution.awaitIdle(sessionID)

      expect(drains).toBe(1)
      expect(yield* doorbell(database, sessionID)).toBeNull()
      expect(yield* SessionInbox.has(database.db, sessionID, "steer")).toBe(true)
    }),
  )

  it.effect("widens a steer doorbell to input when Session.queueInbox demotes a synthetic item", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const inbox = yield* SessionInbox.Service
      const sessions = yield* Session.Service
      const sessionID = Session.ID.make("ses_queue_inbox_steer")
      const quietID = Session.ID.make("ses_queue_inbox_quiet")
      yield* seedSessions(database, [sessionID, quietID])
      const itemID = SessionMessage.ID.create()
      yield* inbox.admit({
        id: itemID,
        sessionID,
        item: {
          type: "synthetic",
          payload: SessionInbox.SyntheticPayload.make({ text: "steer notice" }),
          delivery: "steer",
        },
        wake: "steer",
      })
      const quietItemID = SessionMessage.ID.create()
      yield* inbox.admit({
        id: quietItemID,
        sessionID: quietID,
        item: {
          type: "synthetic",
          payload: SessionInbox.SyntheticPayload.make({ text: "quiet notice" }),
          delivery: "steer",
        },
      })
      expect(yield* doorbell(database, sessionID)).toBe("steer")
      expect(yield* doorbell(database, quietID)).toBeNull()

      yield* sessions.queueInbox({ sessionID, inboxID: itemID })
      yield* sessions.queueInbox({ sessionID: quietID, inboxID: quietItemID })

      expect(yield* doorbell(database, sessionID)).toBe("input")
      expect(yield* doorbell(database, quietID)).toBeNull()
    }),
  )

  it.effect("re-arms a queued prompt when a continued restart drain fails before between-turns", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const inbox = yield* SessionInbox.Service
      const store = yield* SessionStore.Service
      const sessionID = Session.ID.make("ses_failed_continued_queue")
      yield* seedSessions(database, [sessionID], { time_suspended: Date.now(), doorbell: "input" })
      yield* seedInbox(database, sessionID, ["queue"])
      const failure = new AIError({
        reason: new AIError.Network({ message: "down", transport: "http", operation: "request" }),
      })
      const drains: Array<{
        readonly at: SessionRunner.Position["_tag"] | undefined
        readonly promotable?: SessionInbox.Promotable
        readonly promoted: number | undefined
      }> = []
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, (input) =>
        Effect.gen(function* () {
          if (input.at?._tag === "Continue") {
            drains.push({ at: input.at._tag, promotable: input.promotable, promoted: 0 })
            return yield* Effect.fail(failure)
          }
          const promoted = yield* inbox.promote(sessionID, input.promotable ?? "input")
          drains.push({ at: input.at?._tag, promotable: input.promotable, promoted })
        }),
      )
      const execution = Context.get(context, SessionExecution.Service)
      yield* execution.resume(sessionID, { continued: true }).pipe(Effect.ignore)
      yield* execution.awaitIdle(sessionID)

      expect(drains).toEqual([
        { at: "Continue", promotable: "input", promoted: 0 },
        { at: "Fresh", promotable: "input", promoted: 1 },
      ])
      expect(yield* doorbell(database, sessionID)).toBeNull()
      expect(yield* claims(database)).toEqual({ [sessionID]: false })
      expect(yield* SessionInbox.list(database.db, sessionID)).toEqual([])
      expect(
        (yield* store.messages({ sessionID, order: "asc" })).some(
          (message) => message.type === "user" && message.text === "queued prompt",
        ),
      ).toBe(true)
    }),
  )
})
