import type { FileSystem } from "@opencode/core/filesystem"
import { describe, expect } from "bun:test"
import { AIError } from "@opencode/ai/effect"
import { Agent } from "@opencode/core/agent"
import { Automation } from "@opencode/schema/automation"
import { CodeModeAgents } from "@opencode/core/codemode/agents"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Instance } from "@opencode/core/instance/service"
import { Job } from "@opencode/core/job"
import { JobTable } from "@opencode/core/job/sql"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { makeLocationServiceMap } from "./fixture/location-service-map"
import type { LocationServices } from "@opencode/core/location-services"
import { Model } from "@opencode/core/model"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionDoorbell } from "@opencode/core/session/doorbell"
import { SessionExecution } from "@opencode/core/session/execution"
import { SubagentReport } from "@opencode/core/session/execution/subagent-report"
import { SessionBackground } from "@opencode/core/session/background"
import { SessionInbox } from "@opencode/core/session/inbox"
import { SessionSchema } from "@opencode/core/session/schema"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionRunner } from "@opencode/core/session/runner/index"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionMessageTable, SessionTable } from "@opencode/core/session/sql"
import { SessionStopTree } from "@opencode/core/session/stop-tree"
import { SubagentCompletion } from "@opencode/core/session/subagent-completion"
import { SessionStore } from "@opencode/core/session/store"
import { SubagentJob } from "@opencode/core/session/subagent-job"
import { ShellResult } from "@opencode/core/shell/result"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Cause, Context, DateTime, Deferred, Effect, Exit, Fiber, Layer, Schema, Scope } from "effect"
import { TestClock } from "effect/testing"
import { eq, sql } from "drizzle-orm"
import { testEffect } from "./lib/effect"

const it = testEffect(
  AppNodeBuilder.build(
    LayerNode.group([Database.node, Bus.node, SessionStore.node, SessionInbox.node, SessionProjector.node, Job.node]),
  ),
)

type SessionID = SessionSchema.ID
type Drain = (input: Parameters<SessionRunner.Interface["drain"]>[0]) => Effect.Effect<void, SessionRunner.RunError>

describe("SubagentReport settlement", () => {
  it.effect("reports a directly prompted child when it goes idle", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const parent = sessionID("ses_direct_parent")
      const child = sessionID("ses_direct_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Direct audit" })

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, replies(database, child, "Investigation complete"))
      const execution = Context.get(context, SessionExecution.Service)

      yield* execution.wake(child)
      yield* execution.awaitIdle(child)
      yield* execution.awaitIdle(parent)

      expect(yield* claims(database)).toEqual({ [parent]: false, [child]: false })
      expect(yield* SessionInbox.list(database.db, parent)).toMatchObject([
        {
          type: "synthetic",
          payload: {
            text: [
              `<background-result kind="subagent" sessionID="${child}" state="completed" description="Direct audit">`,
              "Investigation complete",
              "</background-result>",
            ].join("\n"),
            metadata: { source: "subagent", childID: child, agent: "explore", state: "completed" },
          },
          delivery: "steer",
        },
      ])
    }),
  )

  it.effect("keeps an automation run's child quiet unless the parent followed up through a Job", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const parent = sessionID("ses_automation_parent")
      const child = Automation.runSessionID(Automation.ID.make("aut_quiet"), 1)
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Morning triage" })

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, replies(database, child, "Triage done", "Follow-up done"))
      const execution = Context.get(context, SessionExecution.Service)

      yield* execution.wake(child)
      yield* execution.awaitIdle(child)
      yield* execution.awaitIdle(parent)
      expect(yield* claims(database)).toEqual({ [parent]: false, [child]: false })
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])

      // A follow-up the parent sends with the subagent tool runs as a Job, and that reports as usual.
      const job = yield* jobs.start({
        id: child,
        type: "subagent",
        recovery: {
          kind: "subagent",
          parentSessionID: parent,
          childSessionID: child,
          agent: "explore",
          description: "Morning triage",
        },
        background: true,
        run: execution.resume(child).pipe(Effect.as("")),
      })
      yield* jobs.wait({ id: job.id })
      const reports = yield* SessionInbox.list(database.db, parent)
      expect(reports).toHaveLength(1)
      expect(text(reports[0])).toContain("Follow-up done")
    }),
  )

  it.effect("does not report a Code Mode agent() child unless a follow-up is sent through a Job", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const parent = sessionID("ses_codemode_parent")
      const child = sessionID("ses_codemode_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], {
        parent_id: parent,
        agent: "explore",
        title: "Code Mode worker",
        metadata: { [CodeModeAgents.METADATA_KEY]: { childID: child, structured: false } },
      })

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, replies(database, child, "Worker done", "Follow-up done"))
      const execution = Context.get(context, SessionExecution.Service)

      yield* execution.wake(child)
      yield* execution.awaitIdle(child)
      yield* execution.awaitIdle(parent)
      expect(yield* claims(database)).toEqual({ [parent]: false, [child]: false })
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])

      const job = yield* jobs.start({
        id: child,
        type: "subagent",
        recovery: {
          kind: "subagent",
          parentSessionID: parent,
          childSessionID: child,
          agent: "explore",
          description: "Code Mode worker",
        },
        background: true,
        run: execution.resume(child).pipe(Effect.as("")),
      })
      yield* jobs.wait({ id: job.id })
      yield* execution.awaitIdle(parent)
      const reports = yield* SessionInbox.list(database.db, parent)
      expect(reports).toHaveLength(1)
      expect(text(reports[0])).toContain("Follow-up done")
    }),
  )

  it.effect("keeps stopping children quiet", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const parent = sessionID("ses_cm_parent")
      const stopping = sessionID("ses_cm_stopping")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [stopping], { parent_id: parent, agent: "explore" })
      yield* seedAssistant(database, stopping, 100, "Stopping reply")

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, () => Effect.void)
      const execution = Context.get(context, SessionExecution.Service)

      CodeModeAgents.markStopping(stopping)
      yield* Effect.gen(function* () {
        const job = yield* jobs.start({
          id: stopping,
          type: "subagent",
          recovery: {
            kind: "subagent",
            parentSessionID: parent,
            childSessionID: stopping,
            agent: "explore",
            description: "Stopping child",
          },
          background: true,
          run: execution.resume(stopping).pipe(Effect.as("")),
        })
        yield* jobs.wait({ id: job.id })
        yield* execution.awaitIdle(stopping)
      }).pipe(Effect.ensuring(Effect.sync(() => CodeModeAgents.unmarkStopping(stopping))))

      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])
      expect(yield* jobs.pendingBackground).toEqual([])
    }),
  )

  it.effect("keeps control-only periods quiet while background jobs still report their own completion", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const parent = sessionID("ses_quiet_parent")
      const child = sessionID("ses_quiet_child")
      const jobChild = sessionID("ses_quiet_job_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child, jobChild], { parent_id: parent })
      yield* seedAssistant(database, child, 100, "Answer from an earlier run")

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, () => Effect.void)
      const execution = Context.get(context, SessionExecution.Service)

      // Empty wake and manual compaction both settle without a completed answer.
      yield* execution.wake(child)
      yield* execution.awaitIdle(child)
      const inbox = yield* SessionInbox.Service
      yield* inbox.admitCompaction({
        id: SessionMessage.ID.create(),
        sessionID: child,
        delivery: "steer",
      })
      yield* execution.wake(child)
      yield* execution.awaitIdle(child)
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])

      // A background Job promised a report marker: an empty run must clear it with NO_TEXT.
      const job = yield* jobs.start({
        id: jobChild,
        type: "subagent",
        recovery: {
          kind: "subagent",
          parentSessionID: parent,
          childSessionID: jobChild,
          agent: "explore",
          description: "Empty job",
        },
        background: true,
        run: execution.resume(jobChild).pipe(Effect.as("")),
      })
      yield* jobs.wait({ id: job.id })
      const reports = yield* SessionInbox.list(database.db, parent)
      expect(reports).toHaveLength(1)
      expect(text(reports[0])).toContain("Subagent completed without a text response.")
      expect(yield* jobs.pendingBackground).toEqual([])
      expect(yield* jobs.backgroundJobs).toEqual([])
    }),
  )

  it.effect("reports failures and user interruptions without listing running work", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const parent = sessionID("ses_terminal_parent")
      const failed = sessionID("ses_terminal_failed")
      const cancelled = sessionID("ses_terminal_cancelled")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [failed, cancelled], { parent_id: parent, agent: "explore" })

      yield* jobs.start({
        id: "sh_terminal_failed",
        type: "shell",
        recovery: { kind: "shell", sessionID: failed, shellID: "sh_fail", command: "bun test" },
        background: true,
        run: Effect.never,
      })
      yield* jobs.start({
        id: "sh_terminal_cancelled",
        type: "shell",
        recovery: { kind: "shell", sessionID: cancelled, shellID: "sh_cancel", command: "bun test" },
        background: true,
        run: Effect.never,
      })

      const started = yield* Deferred.make<void>()
      const released = yield* Deferred.make<void>()
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, ({ sessionID }) => {
        if (sessionID === failed)
          return Effect.fail(
            new AIError({
              reason: new AIError.Network({ message: "Disconnected", transport: "http", operation: "request" }),
            }),
          )
        if (sessionID === cancelled)
          return Deferred.succeed(started, undefined).pipe(Effect.andThen(Deferred.await(released)))
        return Effect.void
      })
      const execution = Context.get(context, SessionExecution.Service)

      yield* execution.wake(failed)
      yield* execution.awaitIdle(failed)
      const reports = yield* SessionInbox.list(database.db, parent)
      expect(text(reports[0])).toContain('state="error"')
      expect(text(reports[0])).toContain("Disconnected")

      yield* execution.resume(cancelled).pipe(Effect.forkIn(scope))
      yield* Deferred.await(started)
      expect(yield* execution.interrupt(cancelled)).toBe(true)
      yield* execution.awaitIdle(cancelled)
      const afterCancel = yield* SessionInbox.list(database.db, parent)
      expect(afterCancel).toHaveLength(2)
      expect(text(afterCancel[1])).toContain('state="cancelled"')
      expect(text(afterCancel[1])).toContain("Subagent cancelled")
    }),
  )

  it.effect("reports a creation-tick cancellation exactly once without a bound started event", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const parent = sessionID("ses_tick_parent")
      const child = sessionID("ses_tick_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Created then cancelled" })

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, () => Effect.never)
      const execution = Context.get(context, SessionExecution.Service)
      const job = yield* jobs.start({
        id: child,
        type: "subagent",
        recovery: {
          kind: "subagent",
          parentSessionID: parent,
          childSessionID: child,
          agent: "explore",
          description: "Created then cancelled",
        },
        background: true,
        run: execution.resume(child).pipe(Effect.as("")),
      })

      // Match the tool's onInterrupt: cancel the job and interrupt the execution before
      // the coordinator's leading yield lets `started` run.
      yield* jobs.cancel(child)
      yield* execution.interrupt(child)
      yield* execution.awaitIdle(child)

      const reports = yield* SessionInbox.list(database.db, parent)
      expect(reports).toHaveLength(1)
      expect(text(reports[0])).toContain('state="cancelled"')
      expect(text(reports[0])).toContain(`sessionID="${child}"`)
      expect(yield* jobs.pendingBackground).toEqual([])
      expect(job.id).toBe(child)
    }),
  )

  it.effect("sends nothing on shutdown and preserves the claim and running job marker", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const parent = sessionID("ses_shutdown_parent")
      const child = sessionID("ses_shutdown_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Shutdown audit" })

      const started = yield* Deferred.make<void>()
      const scope = yield* Scope.make()
      const context = yield* buildExecution(scope, () =>
        Deferred.succeed(started, undefined).pipe(Effect.andThen(Effect.never)),
      )
      const execution = Context.get(context, SessionExecution.Service)
      const job = yield* jobs.start({
        id: child,
        type: "subagent",
        recovery: {
          kind: "subagent",
          parentSessionID: parent,
          childSessionID: child,
          agent: "explore",
          description: "Shutdown audit",
        },
        background: true,
        run: execution.resume(child).pipe(Effect.as("")),
      })
      yield* Deferred.await(started)
      expect((yield* claims(database))[child]).toBe(true)

      yield* Scope.close(scope, Exit.void)
      yield* jobs.wait({ id: job.id })
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])
      // Shutdown keeps the claim and the running marker so the next boot resumes the turn.
      expect((yield* claims(database))[child]).toBe(true)
      const marker = (yield* jobs.pendingBackground)[0]
      expect(marker).toMatchObject({ id: child, status: "running" })
      if (marker) yield* jobs.completeBackground(marker.notificationID)
    }),
  )
})

describe("SubagentReport joined settlement", () => {
  const recoveryFor = (parent: SessionID, child: SessionID, description = "Child audit") => ({
    kind: "subagent" as const,
    parentSessionID: parent,
    childSessionID: child,
    agent: "explore",
    description,
  })

  const stopTreeFor = (
    jobs: Job.Interface,
    execution: SessionExecution.Interface,
  ): ((sessionID: SessionID) => Effect.Effect<void>) =>
    SessionStopTree.make(
      {
        list: () => Effect.succeed({ data: [] }),
        inbox: () => Effect.succeed([]),
        cancelInbox: () => Effect.void,
        interrupt: (id: SessionID) => execution.interrupt(id),
        wait: (id: SessionID) => execution.awaitIdle(id),
        active: execution.active,
      } as unknown as Parameters<typeof SessionStopTree.make>[0],
      jobs,
    ).stopTree

  it.effect("holds while non-persistent owned work runs, then delivers one terminal multi-turn report", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const parent = sessionID("ses_join_turns_parent")
      const child = sessionID("ses_join_turns_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Child audit" })

      const shell = yield* jobs.start({
        id: "sh_join_owned",
        type: "shell",
        recovery: { kind: "shell", sessionID: child, shellID: "sh_join_owned", command: "bun test" },
        background: true,
        run: Effect.never,
      })

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, replies(database, child, "Turn one final", "Turn two final"))
      const execution = Context.get(context, SessionExecution.Service)
      yield* SubagentJob.start(jobs, execution, recoveryFor(parent, child), {
        stopTree: stopTreeFor(jobs, execution),
      })
      yield* execution.awaitIdle(child)
      // Deferred without claiming the report: claim released, job still running and not settling, no report yet.
      expect(yield* claimValue(database, child)).toBeNull()
      expect((yield* jobs.get(child))?.status).toBe("running")
      expect((yield* jobs.currentGeneration(child))?.running).toBe(true)
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])
      expect((yield* jobs.pendingBackground).find((job) => job.id === child)).toMatchObject({ status: "running" })

      // A later turn while still blocked stays pinned to the original cursor.
      yield* execution.wake(child)
      yield* execution.awaitIdle(child)
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])
      expect((yield* jobs.get(child))?.status).toBe("running")

      // Quiet cancellation of the blocking job triggers the held ancestor recheck.
      yield* jobs.cancel(shell.id, { quiet: true })
      const reports = yield* SessionInbox.list(database.db, parent)
      expect(reports).toHaveLength(1)
      const body = text(reports[0])
      expect(body).toBe(
        [
          `<background-result kind="subagent" sessionID="${child}" state="completed" description="Child audit">`,
          "Turn one final",
          "",
          "Turn two final",
          "</background-result>",
        ].join("\n"),
      )
      expect(body).not.toContain("Background work still running:")
      expect(body).not.toContain("Persistent work running:")
      expect(body).not.toContain('state="running"')
      expect(reports[0]).toMatchObject({ payload: { metadata: { state: "completed" } } })

      yield* jobs.wait({ id: child })
      expect(yield* jobs.get(child)).toBeUndefined()
      expect(yield* jobs.pendingBackground).toEqual([])
    }),
  )

  it.effect("reports immediately when only persistent shells are running", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const parent = sessionID("ses_join_persist_parent")
      const child = sessionID("ses_join_persist_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Persistent only" })

      const shell = yield* jobs.start({
        id: "sh_join_persistent",
        type: "shell",
        recovery: {
          kind: "shell",
          sessionID: child,
          shellID: "sh_join_persistent",
          command: "serve",
          persistent: true,
        },
        background: true,
        run: Effect.never,
      })

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, replies(database, child, "Persistent turn done"))
      const execution = Context.get(context, SessionExecution.Service)
      yield* SubagentJob.start(jobs, execution, recoveryFor(parent, child, "Persistent only"))
      yield* execution.awaitIdle(child)
      const reports = yield* SessionInbox.list(database.db, parent)
      expect(reports).toHaveLength(1)
      expect(text(reports[0])).toContain('state="completed"')
      expect(text(reports[0])).toContain("Persistent turn done")
      expect(text(reports[0])).not.toContain("Background work still running:")
      expect(text(reports[0])).not.toContain('state="running"')
      expect((yield* jobs.pendingBackground).filter((job) => job.id === child)).toEqual([])
      expect((yield* jobs.get(shell.id))?.status).toBe("running")
      yield* jobs.cancel(shell.id, { quiet: true })
    }),
  )

  it.effect("reports a failed turn immediately through the isolated failed-turn branch point", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const parent = sessionID("ses_join_failed_parent")
      const child = sessionID("ses_join_failed_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore" })
      expect(SubagentReport.shouldHoldOutcome({ type: "succeeded" })).toBe(true)
      expect(SubagentReport.shouldHoldOutcome({ type: "failed", error: { message: "x" } })).toBe(false)
      expect(SubagentReport.shouldHoldOutcome({ type: "interrupted", reason: "user" })).toBe(false)

      const shell = yield* jobs.start({
        id: "sh_join_failed",
        type: "shell",
        recovery: { kind: "shell", sessionID: child, shellID: "sh_join_failed", command: "bun test" },
        background: true,
        run: Effect.never,
      })
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, () =>
        Effect.fail(
          new AIError({
            reason: new AIError.Network({ message: "Disconnected", transport: "http", operation: "request" }),
          }),
        ),
      )
      const execution = Context.get(context, SessionExecution.Service)
      yield* SubagentJob.start(jobs, execution, recoveryFor(parent, child))
      yield* execution.awaitIdle(child)
      const reports = yield* SessionInbox.list(database.db, parent)
      expect(reports).toHaveLength(1)
      expect(text(reports[0])).toContain('state="error"')
      expect(text(reports[0])).toContain("Disconnected")
      expect(text(reports[0])).not.toContain("Background work still running:")
      expect((yield* jobs.pendingBackground).filter((job) => job.id === child)).toEqual([])
      expect((yield* jobs.get(shell.id))?.status).toBe("running")
      yield* jobs.cancel(shell.id, { quiet: true })
    }),
  )

  it.effect("cancelling an idle held subagent via Job.cancel stops its work and settles the cancelled report", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const parent = sessionID("ses_join_cancel_parent")
      const child = sessionID("ses_join_cancel_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Cancel held" })

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, replies(database, child, "Will be held"))
      const execution = Context.get(context, SessionExecution.Service)
      const stopTree = stopTreeFor(jobs, execution)
      const shell = yield* jobs.start({
        id: "sh_join_cancel",
        type: "shell",
        recovery: { kind: "shell", sessionID: child, shellID: "sh_join_cancel", command: "bun test" },
        background: true,
        run: Effect.never,
      })
      yield* SubagentJob.start(jobs, execution, recoveryFor(parent, child, "Cancel held"), { stopTree })
      yield* execution.awaitIdle(child)
      expect(yield* claimValue(database, child)).toBeNull()
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])

      const cancelled = yield* jobs.cancel(child)
      expect(cancelled).toMatchObject({ status: "cancelled" })
      const reports = yield* SessionInbox.list(database.db, parent)
      expect(reports).toHaveLength(1)
      expect(text(reports[0])).toContain('state="cancelled"')
      expect(text(reports[0])).toContain("Subagent cancelled")
      expect(text(reports[0])).not.toContain("Background work still running:")
      expect(yield* jobs.pendingBackground).toEqual([])
      expect(yield* jobs.get(shell.id)).toBeUndefined()
      expect(yield* jobs.get(child)).toBeUndefined()
      expect(yield* claimValue(database, child)).toBeNull()
    }),
  )

  it.effect("teardown cancel of a held grandchild unblocks its held ancestor", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const parent = sessionID("ses_join_ancestor_parent")
      const child = sessionID("ses_join_ancestor_child")
      const grandchild = sessionID("ses_join_ancestor_grandchild")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Ancestor" })
      yield* seedSessions(database, [grandchild], { parent_id: child, agent: "explore", title: "Grandchild" })

      const grandchildJob = yield* jobs.start({
        id: grandchild,
        type: "subagent",
        recovery: recoveryFor(child, grandchild, "Grandchild"),
        background: true,
        run: Effect.never,
      })

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, replies(database, child, "Ancestor answer"))
      const execution = Context.get(context, SessionExecution.Service)
      const stopTree = stopTreeFor(jobs, execution)
      yield* SubagentJob.start(jobs, execution, recoveryFor(parent, child, "Ancestor"), { stopTree })
      yield* execution.awaitIdle(child)
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])
      expect((yield* jobs.get(child))?.status).toBe("running")

      // Teardown cancelSession of the grandchild settles the child's held report.
      yield* jobs.cancelSession(grandchild)
      const reports = yield* SessionInbox.list(database.db, parent)
      expect(reports).toHaveLength(1)
      expect(text(reports[0])).toContain('state="completed"')
      expect(text(reports[0])).toContain("Ancestor answer")
      expect(text(reports[0])).not.toContain('state="running"')
      expect(yield* jobs.pendingBackground).toEqual([])
      expect(yield* jobs.get(grandchildJob.id)).toBeUndefined()
    }),
  )

  it.effect("stopTree cancels a stopping held child quietly and rechecks its held parent", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const inbox = yield* SessionInbox.Service
      const root = sessionID("ses_join_stop_parent")
      const parent = sessionID("ses_join_stop_child")
      const child = sessionID("ses_join_stop_grandchild")
      yield* seedSessions(database, [root])
      yield* seedSessions(database, [parent], { parent_id: root, agent: "explore", title: "Held parent" })
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Held child" })
      const childPendingID = SessionMessage.ID.make("msg_stop_child_pending")
      yield* inbox.admit({
        id: childPendingID,
        sessionID: child,
        item: { type: "user", payload: { text: "child pending" }, delivery: "queue" },
      })

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, ({ sessionID: id }) =>
        Effect.gen(function* () {
          if (id !== parent && id !== child) return
          const seq = yield* Bus.latestSequence(database.db, id)
          yield* seedAssistant(database, id, seq + 1, id === parent ? "Parent answer" : "Child answer")
        }),
      )
      const execution = Context.get(context, SessionExecution.Service)
      const stopTree = SessionStopTree.make(
        {
          list: () => Effect.succeed({ data: [] }),
          inbox: (id: SessionID) => SessionInbox.list(database.db, id),
          cancelInbox: ({
            sessionID,
            inboxID,
          }: {
            readonly sessionID: SessionID
            readonly inboxID: SessionMessage.ID
          }) =>
            inbox
              .cancel({ id: inboxID, sessionID })
              .pipe(Effect.tap(() => execution.recheckSubagentReports?.() ?? Effect.void)),
          interrupt: (id: SessionID) => execution.interrupt(id),
          wait: (id: SessionID) => execution.awaitIdle(id),
          active: execution.active,
        } as unknown as Parameters<typeof SessionStopTree.make>[0],
        jobs,
      ).stopTree

      yield* SubagentJob.start(jobs, execution, recoveryFor(parent, child, "Held child"), { stopTree })
      yield* execution.awaitIdle(child)
      expect(yield* jobs.get(child)).toMatchObject({ status: "running" })
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])

      yield* SubagentJob.start(jobs, execution, recoveryFor(root, parent, "Held parent"), { stopTree })
      yield* execution.awaitIdle(parent)
      expect(yield* jobs.get(parent)).toMatchObject({ status: "running" })
      expect(yield* SessionInbox.list(database.db, root)).toEqual([])

      yield* stopTree(child)
      expect(yield* jobs.get(child)).toBeUndefined()
      expect(yield* SessionInbox.list(database.db, child)).toEqual([])
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])
      const reports = yield* SessionInbox.list(database.db, root)
      expect(reports).toHaveLength(1)
      expect(text(reports[0])).toContain('state="completed"')
      expect(text(reports[0])).toContain("Parent answer")
      expect(text(reports[0])).toContain(`sessionID="${parent}"`)
      yield* jobs.wait({ id: parent })
      expect(yield* jobs.get(parent)).toBeUndefined()
      expect(yield* jobs.pendingBackground).toEqual([])
    }),
  )

  it.effect(
    "a reused subagent's later report starts after the previous report's cursor and NO_TEXT is used when empty",
    () =>
      Effect.gen(function* () {
        const database = yield* Database.Service
        const jobs = yield* Job.Service
        const parent = sessionID("ses_join_reuse_parent")
        const child = sessionID("ses_join_reuse_child")
        yield* seedSessions(database, [parent])
        yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Reused" })

        const scope = yield* Scope.make()
        yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
        const context = yield* buildExecution(scope, replies(database, child, "First answer", "Second answer"))
        const execution = Context.get(context, SessionExecution.Service)
        const stopTree = stopTreeFor(jobs, execution)

        yield* SubagentJob.start(jobs, execution, recoveryFor(parent, child, "Reused"), { stopTree })
        yield* execution.awaitIdle(child)
        let reports = yield* SessionInbox.list(database.db, parent)
        expect(reports).toHaveLength(1)
        expect(text(reports[0])).toContain("First answer")

        yield* SubagentJob.start(jobs, execution, recoveryFor(parent, child, "Reused"), { stopTree })
        yield* execution.awaitIdle(child)
        reports = yield* SessionInbox.list(database.db, parent)
        expect(reports).toHaveLength(2)
        expect(text(reports[1])).toContain("Second answer")
        expect(text(reports[1])).not.toContain("First answer")

        // An empty run with a report marker still produces NO_TEXT.
        const emptyChild = sessionID("ses_join_empty_child")
        yield* seedSessions(database, [emptyChild], { parent_id: parent, agent: "explore", title: "Empty" })
        yield* SubagentJob.start(jobs, execution, recoveryFor(parent, emptyChild, "Empty"), { stopTree })
        yield* execution.awaitIdle(emptyChild)
        reports = yield* SessionInbox.list(database.db, parent)
        expect(reports).toHaveLength(3)
        expect(text(reports[2])).toContain(SubagentCompletion.NO_TEXT)
      }),
  )

  it.effect("unholds through prepare when a held subagent wakes after owned work completes", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const bus = yield* Bus.Service
      const jobs = yield* Job.Service
      const parent = sessionID("ses_join_unhold_parent")
      const child = sessionID("ses_join_unhold_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Unhold child" })

      const shellDone = yield* Deferred.make<void>()
      const shell = yield* jobs.start({
        id: "sh_join_unhold",
        type: "shell",
        recovery: { kind: "shell", sessionID: child, shellID: "sh_join_unhold", command: "bun test" },
        background: true,
        run: Deferred.await(shellDone).pipe(Effect.as("done")),
      })
      if (!shell.notificationID) return yield* Effect.die("shell notification missing")

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, replies(database, child, "Before wait", "After completion"))
      const execution = Context.get(context, SessionExecution.Service)
      yield* SubagentJob.start(jobs, execution, recoveryFor(parent, child, "Unhold child"), {
        stopTree: stopTreeFor(jobs, execution),
      })
      yield* execution.awaitIdle(child)
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])
      expect((yield* jobs.get(child))?.status).toBe("running")

      // Owned work finishes normally and its notice wakes the held child before completeBackground
      // clears the outbox row (matching production notifiers); settle consumes the wake and reports once.
      yield* Deferred.succeed(shellDone, undefined)
      yield* jobs.wait({ id: shell.id })
      yield* bus.publish(SessionEvent.Synthetic, {
        sessionID: child,
        ...ShellResult.notification({ jobID: shell.id, shellID: shell.id, command: "bun test", state: "completed", text: "done" }),
      })
      yield* execution.wake(child)
      yield* jobs.completeBackground(shell.notificationID)
      yield* execution.awaitIdle(child)

      const reports = yield* SessionInbox.list(database.db, parent)
      expect(reports).toHaveLength(1)
      const body = text(reports[0])
      expect(body).toContain('state="completed"')
      expect(body).not.toContain("Before wait")
      expect(body).toContain("After completion")
      expect(body).not.toContain("Background work still running:")
      yield* jobs.wait({ id: child })
      expect((yield* jobs.get(child))?.status).toBeUndefined()
    }),
  )

  it.effect("omits held pause turns superseded by an owned background-result wake", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const store = yield* SessionStore.Service
      const jobs = yield* Job.Service
      const inbox = yield* SessionInbox.Service
      const parent = sessionID("ses_join_omit_parent")
      yield* seedSessions(database, [parent])
      const report = SubagentReport.make({
        store,
        jobs,
        inbox,
        poke: () => Effect.void,
        draining: Effect.succeed(new Set()),
        isActive: () => Effect.succeed(false),
      })
      const cm = { source: "codemode", jobID: "cm_1", state: "completed" }
      const watch = { source: "console.watch" }
      const userShell = { source: "shell", shellID: "sh_u", state: "completed" }
      const persistent = ShellResult.notification({
        shellID: "sh_p",
        jobID: "sh_p",
        command: "serve",
        state: "completed",
        text: "done",
        persistent: true,
      }).metadata
      type Turn = readonly ["u" | "uu" | Record<string, unknown>, string]
      const cases: ReadonlyArray<readonly [string, ReadonlyArray<Turn>, string, string?]> = [
        ["multi_wait", [["u", "Wait 1"], [cm, "Wait 2"], [cm, "Final"]], "Final"],
        ["steered_initial_followup", [["uu", "Answered steer"], [cm, "Tests passed"]], "Answered steer\n\nTests passed"],
        [
          "followup_and_watch",
          [["u", "Wait"], ["u", "Follow-up"], [cm, "Final"], [watch, "Noted"]],
          "Follow-up\n\nFinal\n\nNoted",
        ],
        ["persistent_shell", [["u", "Report"], [persistent, "Exited"]], "Report\n\nExited"],
        ["user_shell", [["u", "Report"], [userShell, "Ack"]], "Report\n\nAck"],
        ["blank_final_fallback", [["u", "Wait"], [cm, "Report"], [cm, "   "]], "Report"],
        [
          "failed_keeps_prior",
          [["u", "Wait"], [cm, "Partial"]],
          "Subagent failed before completing its background work: boom\n\nPrior output (partial, written before failure):\nWait\n\nPartial",
          "boom",
        ],
      ]
      const time = { created: DateTime.makeUnsafe(0) }
      const insert = (child: SessionID, seq: number, info: SessionMessage.Info) => {
        const { id: _, type, ...data } = encodeMessage(info)
        return database.db
          .insert(SessionMessageTable)
          .values({ id: info.id, session_id: child, type, seq, time_created: 0, data })
          .run()
          .pipe(Effect.orDie)
      }
      for (const [name, turns, expected, failure] of cases) {
        const child = sessionID(`ses_join_omit_${name}`)
        yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: name })
        let seq = 2
        for (const [wake, reply] of turns) {
          const wakeID = SessionMessage.ID.make(`msg_seed_${child}_${seq}`)
          yield* insert(
            child,
            seq++,
            wake === "u" || wake === "uu"
              ? SessionMessage.User.make({ id: wakeID, type: "user", text: "go", time })
              : SessionMessage.Synthetic.make({ id: wakeID, type: "synthetic", text: "notice", metadata: wake, time }),
          )
          if (wake === "uu") {
            yield* seedAssistant(database, child, seq++, "step")
            const steerID = SessionMessage.ID.make(`msg_seed_${child}_${seq}`)
            yield* insert(child, seq++, SessionMessage.User.make({ id: steerID, type: "user", text: "also", time }))
          }
          yield* seedAssistant(database, child, seq++, reply)
          const idleID = SessionMessage.ID.make(`msg_seed_${child}_${seq}`)
          yield* insert(child, seq++, SessionMessage.Idle.make({ id: idleID, type: "idle", outcome: "succeeded", time }))
        }
        yield* report.restoreHeld(child, 1)
        const outcome = failure ? ({ type: "failed", error: { message: failure } } as const) : ({ type: "succeeded" } as const)
        const settlement = yield* report.prepare(child, outcome)
        yield* settlement.commit()
        yield* settlement.deliver
        const latest = (yield* SessionInbox.list(database.db, parent)).at(-1)
        expect(text(latest)).toBe(
          `<background-result kind="subagent" sessionID="${child}" state="${failure ? "error" : "completed"}" description="${name}">\n${expected}\n</background-result>`,
        )
      }
    }),
  )

  it.effect("reports only the later turn after a persistent shell exits and wakes the subagent", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const parent = sessionID("ses_join_persist_wake_parent")
      const child = sessionID("ses_join_persist_wake_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Persistent wake" })

      const shellDone = yield* Deferred.make<void>()
      const shell = yield* jobs.start({
        id: "sh_join_persist_wake",
        type: "shell",
        recovery: {
          kind: "shell",
          sessionID: child,
          shellID: "sh_join_persist_wake",
          command: "serve",
          persistent: true,
        },
        background: true,
        run: Deferred.await(shellDone).pipe(Effect.as("exited")),
      })
      if (!shell.notificationID) return yield* Effect.die("shell notification missing")

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, replies(database, child, "Turn one", "Turn two"))
      const execution = Context.get(context, SessionExecution.Service)
      yield* SubagentJob.start(jobs, execution, recoveryFor(parent, child, "Persistent wake"), {
        stopTree: stopTreeFor(jobs, execution),
      })
      yield* execution.awaitIdle(child)
      const first = yield* SessionInbox.list(database.db, parent)
      expect(first).toHaveLength(1)
      expect(text(first[0])).toContain("Turn one")
      expect(text(first[0])).not.toContain("Background work still running:")
      expect((yield* jobs.get(shell.id))?.status).toBe("running")

      yield* Deferred.succeed(shellDone, undefined)
      yield* jobs.wait({ id: shell.id })
      yield* jobs.completeBackground(shell.notificationID)
      yield* execution.wake(child)
      yield* execution.awaitIdle(child)

      const reports = yield* SessionInbox.list(database.db, parent)
      expect(reports).toHaveLength(2)
      expect(text(reports[1])).toContain("Turn two")
      expect(text(reports[1])).not.toContain("Turn one")
      expect(text(reports[1])).not.toContain('state="running"')
      expect(text(reports[1])).not.toContain("Background work still running:")
    }),
  )

  it.effect("excludes intermediate tool-calling narration from the joined report", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const parent = sessionID("ses_join_narration_parent")
      const child = sessionID("ses_join_narration_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Narrated child" })

      let turns = 0
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, ({ sessionID: id }) =>
        Effect.gen(function* () {
          if (id !== child) return
          turns++
          const seq = yield* Bus.latestSequence(database.db, child)
          yield* seedAssistant(database, child, seq + 1, "Let me inspect the files first.")
          yield* seedAssistant(database, child, seq + 2, "The inspection found no issues.")
        }),
      )
      const execution = Context.get(context, SessionExecution.Service)
      yield* SubagentJob.start(jobs, execution, recoveryFor(parent, child, "Narrated child"), {
        stopTree: stopTreeFor(jobs, execution),
      })
      yield* execution.awaitIdle(child)

      expect(turns).toBe(1)
      const reports = yield* SessionInbox.list(database.db, parent)
      expect(reports).toHaveLength(1)
      const body = text(reports[0])
      expect(body).toContain("The inspection found no issues.")
      expect(body).not.toContain("Let me inspect the files first.")
    }),
  )

  it.effect("blocks a root report on a pending notice in a grandchild subtree and releases it when removed", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const inbox = yield* SessionInbox.Service
      const parent = sessionID("ses_join_nested_inbox_parent")
      const child = sessionID("ses_join_nested_inbox_child")
      const grandchild = sessionID("ses_join_nested_inbox_grandchild")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Nested inbox" })
      yield* seedSessions(database, [grandchild], { parent_id: child, agent: "explore", title: "Grandchild" })
      const pendingID = SessionMessage.ID.create()
      yield* inbox.admit({
        id: pendingID,
        sessionID: grandchild,
        item: { type: "user", payload: { text: "nested pending prompt" }, delivery: "queue" },
      })

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, replies(database, child, "Nested child done"))
      const execution = Context.get(context, SessionExecution.Service)
      yield* SubagentJob.start(jobs, execution, recoveryFor(parent, child, "Nested inbox"), {
        stopTree: stopTreeFor(jobs, execution),
      })
      yield* execution.awaitIdle(child)

      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])
      expect((yield* jobs.get(child))?.status).toBe("running")

      yield* inbox.cancel({ id: pendingID, sessionID: grandchild })
      if (execution.recheckSubagent) yield* execution.recheckSubagent(child)
      const reports = yield* SessionInbox.list(database.db, parent)
      expect(reports).toHaveLength(1)
      expect(text(reports[0])).toContain("Nested child done")
      expect(text(reports[0])).not.toContain('state="running"')
    }),
  )

  it.effect("does not hold a report for a leftover notice in an idle descendant", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const inbox = yield* SessionInbox.Service
      const parent = sessionID("ses_join_leftover_parent")
      const child = sessionID("ses_join_leftover_child")
      const grandchild = sessionID("ses_join_leftover_grandchild")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Leftover" })
      yield* seedSessions(database, [grandchild], { parent_id: child, agent: "explore", title: "Grandchild" })
      yield* inbox.admit({
        id: SessionMessage.ID.create(),
        sessionID: grandchild,
        item: { type: "synthetic", payload: { text: "leftover notice" }, delivery: "steer" },
      })

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, replies(database, child, "Child done"))
      const execution = Context.get(context, SessionExecution.Service)
      yield* SubagentJob.start(jobs, execution, recoveryFor(parent, child, "Leftover"), {
        stopTree: stopTreeFor(jobs, execution),
      })
      yield* execution.awaitIdle(child)

      const reports = yield* SessionInbox.list(database.db, parent)
      expect(reports).toHaveLength(1)
      expect(text(reports[0])).toContain("Child done")
      expect(yield* jobs.pendingBackground).toEqual([])
      expect(yield* SessionInbox.list(database.db, grandchild)).toHaveLength(1)
    }),
  )

  it.effect("releases a report restored after a restart when only an idle descendant has a leftover notice", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const inbox = yield* SessionInbox.Service
      const parent = sessionID("ses_join_restore_parent")
      const child = sessionID("ses_join_restore_child")
      const grandchild = sessionID("ses_join_restore_grandchild")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Restored" })
      yield* seedSessions(database, [grandchild], { parent_id: child, agent: "explore", title: "Grandchild" })
      yield* seedAssistant(database, child, 10, "Held answer")
      yield* inbox.admit({
        id: SessionMessage.ID.create(),
        sessionID: grandchild,
        item: { type: "synthetic", payload: { text: "leftover notice" }, delivery: "steer" },
      })

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, () => Effect.void)
      const execution = Context.get(context, SessionExecution.Service)
      yield* jobs.start({
        id: child,
        type: "subagent",
        recovery: recoveryFor(parent, child, "Restored"),
        background: true,
        held: true,
        run: jobs.awaitHeld(child).pipe(Effect.as("")),
      })
      yield* execution.restoreHeldSubagent!(child)

      // A descendant that still owes a drain keeps the report held.
      yield* SessionDoorbell.ring(database.db, grandchild)
      yield* execution.recheckSubagent!(child, { restart: true })
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])

      yield* SessionDoorbell.silence(database.db, grandchild)
      yield* execution.recheckSubagent!(child, { restart: true })
      const reports = yield* SessionInbox.list(database.db, parent)
      expect(reports).toHaveLength(1)
      expect(text(reports[0])).toContain("Held answer")
    }),
  )

  it.effect("persists a running job row with afterSeq when a mode-none hold defers work", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const parent = sessionID("ses_join_mode_none_parent")
      const child = sessionID("ses_join_mode_none_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Mode none" })

      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      let started = false
      const context = yield* buildExecution(scope, ({ sessionID: id }) =>
        Effect.gen(function* () {
          if (id !== child) return
          if (!started) {
            started = true
            yield* jobs.start({
              id: "sh_join_mode_none",
              type: "shell",
              recovery: { kind: "shell", sessionID: child, shellID: "sh_join_mode_none", command: "bun test" },
              background: true,
              run: Effect.never,
            })
          }
          const seq = yield* Bus.latestSequence(database.db, child)
          yield* seedAssistant(database, child, seq + 1, "Woken into owned work")
        }),
      )
      const execution = Context.get(context, SessionExecution.Service)
      // A woken, already-reported child has no SubagentJob row (mode: none).
      yield* execution.wake(child)
      yield* execution.awaitIdle(child)

      const rows = yield* database.db.select().from(JobTable).where(eq(JobTable.id, child)).all().pipe(Effect.orDie)
      expect(rows).toHaveLength(1)
      expect(rows[0]).toMatchObject({ id: child, kind: "subagent", status: "running" })
      expect((rows[0]?.recovery as { afterSeq?: number } | undefined)?.afterSeq).toEqual(expect.any(Number))
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])
      expect((yield* jobs.get(child))?.status).toBe("running")

      yield* jobs.cancel("sh_join_mode_none", { quiet: true })
      const reports = yield* SessionInbox.list(database.db, parent)
      expect(reports).toHaveLength(1)
      expect(text(reports[0])).toContain("Woken into owned work")
      yield* jobs.wait({ id: child })
      expect((yield* jobs.get(child))?.status).toBeUndefined()
    }),
  )

  it.effect("lists promotable subtree inbox rows in admission order without SQL casts", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const inbox = yield* SessionInbox.Service
      const store = yield* SessionStore.Service
      const parent = sessionID("ses_pending_order_parent")
      const child = sessionID("ses_pending_order_child")
      const grandchild = sessionID("ses_pending_order_grandchild")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent })
      yield* seedSessions(database, [grandchild], { parent_id: child })
      yield* inbox.admit({
        id: SessionMessage.ID.create(),
        sessionID: grandchild,
        item: { type: "synthetic", payload: { text: "grandchild notice" }, delivery: "steer" },
      })
      yield* inbox.admit({
        id: SessionMessage.ID.create(),
        sessionID: child,
        item: { type: "user", payload: { text: "first child prompt" }, delivery: "queue" },
      })
      yield* inbox.admit({
        id: SessionMessage.ID.create(),
        sessionID: child,
        item: { type: "synthetic", payload: { text: "second child notice" }, delivery: "steer" },
      })
      yield* inbox.admitCompaction({ id: SessionMessage.ID.create(), sessionID: child, delivery: "steer" })

      const items = yield* SessionBackground.pendingInbox(database.db, store, parent)
      expect(items).toHaveLength(3)
      expect(items).toContainEqual({ sessionID: grandchild, type: "synthetic", delivery: "steer" })
      expect(items.filter((item) => item.sessionID === child)).toEqual([
        { sessionID: child, type: "user", delivery: "queue" },
        { sessionID: child, type: "synthetic", delivery: "steer" },
      ])
    }),
  )

  it.effect("persists afterSeq in the job row on hold and keeps it after clear during a later turn", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const inbox = yield* SessionInbox.Service
      const store = yield* SessionStore.Service
      const parent = sessionID("ses_join_after_seq_parent")
      const child = sessionID("ses_join_after_seq_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "After seq child" })
      yield* seedAssistant(database, child, 10, "Held answer")
      const shell = yield* jobs.start({
        id: "sh_join_after_seq",
        type: "shell",
        recovery: { kind: "shell", sessionID: child, shellID: "sh_join_after_seq", command: "bun test" },
        background: true,
        run: Effect.never,
      })
      yield* jobs.start({
        id: child,
        type: "subagent",
        recovery: recoveryFor(parent, child, "After seq child"),
        background: true,
        run: Effect.never,
      })
      const generation = (yield* jobs.currentGeneration(child))?.generation
      const report = SubagentReport.make({
        store,
        jobs,
        inbox,
        poke: () => Effect.void,
        draining: Effect.succeed(new Set()),
        active: Effect.succeed(new Set()),
        isActive: () => Effect.succeed(false),
      })
      report.started(child, { startedSeq: 42, boundGeneration: generation })
      const settlement = yield* report.prepare(child, { type: "succeeded" })
      expect(settlement.mode).toBe("background")
      const row = yield* database.db.select().from(JobTable).where(eq(JobTable.id, child)).all().pipe(Effect.orDie)
      expect((row[0]?.recovery as { afterSeq?: number } | undefined)?.afterSeq).toBe(42)

      // Shutdown clear drops in-memory held/period state; the persisted cursor stays on the job row.
      report.clear(child)
      const afterClear = yield* database.db
        .select()
        .from(JobTable)
        .where(eq(JobTable.id, child))
        .all()
        .pipe(Effect.orDie)
      expect((afterClear[0]?.recovery as { afterSeq?: number } | undefined)?.afterSeq).toBe(42)
      yield* jobs.cancel(shell.id, { quiet: true })
      yield* jobs.cancel(child, { quiet: true })
    }),
  )

  it.effect("rechecks blocking after a concurrent quiet cancel during prepare instead of holding forever", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const inbox = yield* SessionInbox.Service
      const store = yield* SessionStore.Service
      const parent = sessionID("ses_join_race_parent")
      const child = sessionID("ses_join_race_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Race child" })
      yield* seedAssistant(database, child, 10, "Race answer")

      const shell = yield* jobs.start({
        id: "sh_join_race",
        type: "shell",
        recovery: { kind: "shell", sessionID: child, shellID: "sh_join_race", command: "bun test" },
        background: true,
        run: Effect.never,
      })
      yield* jobs.start({
        id: child,
        type: "subagent",
        recovery: recoveryFor(parent, child, "Race child"),
        background: true,
        held: true,
        run: jobs.awaitHeld(child).pipe(Effect.as("")),
      })
      const generation = (yield* jobs.currentGeneration(child))?.generation

      const pendingEntered = yield* Deferred.make<void>()
      const releasePending = yield* Deferred.make<void>()
      let firstPending = true
      const report = SubagentReport.make({
        store,
        jobs: {
          ...jobs,
          unacknowledgedBackground: jobs.unacknowledgedBackground,
        },
        inbox,
        poke: () => Effect.void,
        draining: Effect.succeed(new Set()),
        active: Effect.succeed(new Set()),
        isActive: () => Effect.succeed(false),
        pending: () =>
          Effect.gen(function* () {
            if (firstPending) {
              firstPending = false
              yield* Deferred.succeed(pendingEntered, undefined)
              yield* Deferred.await(releasePending)
            }
            return []
          }),
      })
      report.started(child, { startedSeq: 0, boundGeneration: generation })
      const preparing = yield* report.prepare(child, { type: "succeeded" }).pipe(Effect.forkChild)
      yield* Deferred.await(pendingEntered)
      // Quiet cancel lands while prepare is between blockingFor and held.set.
      yield* jobs.cancel(shell.id, { quiet: true })
      yield* report.recheckAll()
      yield* Deferred.succeed(releasePending, undefined)
      const settlement = yield* Fiber.join(preparing)
      yield* settlement.commit()
      yield* settlement.deliver

      const reports = yield* SessionInbox.list(database.db, parent)
      expect(reports).toHaveLength(1)
      expect(text(reports[0])).toContain("Race answer")
      yield* jobs.wait({ id: child })
      expect((yield* jobs.get(child))?.status).toBeUndefined()
    }),
  )

  it.effect("wakes a held subagent with a pending prompt", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const inbox = yield* SessionInbox.Service
      const store = yield* SessionStore.Service
      const child = sessionID("ses_join_wake_child")
      yield* seedSessions(database, [child], { agent: "explore", title: "Held wake" })
      yield* inbox.admit({
        id: SessionMessage.ID.create(),
        sessionID: child,
        item: { type: "user", payload: { text: "pending prompt" }, delivery: "queue" },
      })
      const pokes: SessionID[] = []
      const report = SubagentReport.make({
        store,
        jobs,
        inbox,
        ring: (id) => SessionDoorbell.ring(database.db, id),
        poke: (id) => Effect.sync(() => void pokes.push(id)),
        draining: Effect.succeed(new Set()),
        active: Effect.succeed(new Set()),
        isActive: () => Effect.succeed(false),
        pending: (id) => SessionBackground.pendingInbox(database.db, store, id),
      })
      yield* report.restoreHeld(child)
      yield* report.recheck(child, { restart: true })
      expect(yield* SessionDoorbell.peek(database.db, child)).toBe(true)
      expect(pokes).toEqual([child])
    }),
  )
})

describe("SubagentReport outbox", () => {
  for (const failure of ["once", "on every publish"]) {
    it.effect(`settles a failed child when the terminal transaction fails ${failure}`, () =>
      Effect.gen(function* () {
        const database = yield* Database.Service
        const jobs = yield* Job.Service
        const bus = yield* Bus.Service
        const parent = sessionID("ses_retry_parent")
        const child = sessionID("ses_retry_child")
        yield* seedSessions(database, [parent])
        yield* seedSessions(database, [child], { parent_id: parent })

        // Install the trigger inside the terminal transaction so it rolls back with the outbox update.
        const started = yield* Deferred.make<void>()
        let attempts = 0
        yield* bus.project(SessionEvent.Execution.Failed, () => {
          attempts++
          if (failure === "once" && attempts > 1) return Effect.void
          return database.db
            .run(sql`CREATE TRIGGER fail_settlement AFTER UPDATE ON job BEGIN SELECT RAISE(ABORT, 'forced'); END`)
            .pipe(Effect.orDie, Effect.andThen(Deferred.succeed(started, undefined)), Effect.asVoid)
        })
        const drains: SessionID[] = []
        const context = yield* buildExecution(yield* Scope.Scope, ({ sessionID }) => {
          drains.push(sessionID)
          return sessionID === child ? Effect.die(new Error("Child failed")) : Effect.void
        })
        const execution = Context.get(context, SessionExecution.Service)
        const job = yield* SubagentJob.start(jobs, execution, {
          kind: "subagent",
          parentSessionID: parent,
          childSessionID: child,
          agent: "explore",
          description: "Check storage",
        })
        yield* Deferred.await(started)
        yield* Effect.yieldNow
        yield* TestClock.adjust("1 second")
        yield* jobs.wait({ id: job.id })
        yield* execution.awaitIdle(parent)

        expect(yield* jobs.pendingBackground).toEqual([])
        expect(yield* jobs.backgroundJobs).toEqual([])
        const row = yield* database.db.select().from(SessionTable).where(eq(SessionTable.id, child)).get()
        expect(row?.time_suspended).toBeNull()
        expect(row?.idle_outcome).toBe("failed")
        expect(row?.time_idle ?? -1).toBeGreaterThanOrEqual(row?.time_busy ?? 0)
        const reports = yield* SessionInbox.list(database.db, parent)
        expect(reports).toMatchObject([{ id: job.notificationID, type: "synthetic" }])
        expect(text(reports[0])).toContain('state="error"')
        expect(text(reports[0])).toContain("Child failed")
        expect(drains).toEqual([child, parent])
        expect(attempts).toBe(2)
      }),
    )
  }

  it.effect("rolls back the idle projection and claim release when the report insert fails", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const parent = sessionID("ses_rollback_parent")
      const child = sessionID("ses_rollback_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent })
      const context = yield* buildExecution(yield* Scope.Scope, () =>
        seedAssistant(database, child, 100, "Answer to report").pipe(Effect.asVoid),
      )
      const execution = Context.get(context, SessionExecution.Service)
      yield* Effect.acquireRelease(
        database.db.run(sql`CREATE TRIGGER fail_report BEFORE INSERT ON job BEGIN SELECT RAISE(ABORT, 'forced'); END`),
        () => database.db.run(sql`DROP TRIGGER fail_report`).pipe(Effect.orDie),
      )

      const exit = yield* execution.resume(child).pipe(Effect.exit)
      expect(Exit.isFailure(exit) && Cause.pretty(exit.cause)).toContain("forced")
      const row = yield* database.db.select().from(SessionTable).where(eq(SessionTable.id, child)).get()
      expect(row).toMatchObject({ time_suspended: expect.any(Number), time_idle: null, idle_outcome: null })
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])
    }),
  )

  it.effect("commits the report and release before delivery, then acknowledges and wakes the parent", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const store = yield* SessionStore.Service
      const jobs = yield* Job.Service
      const inbox = yield* SessionInbox.Service
      const parent = sessionID("ses_outbox_parent")
      const child = sessionID("ses_outbox_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Outbox audit" })
      yield* seedAssistant(database, child, 100, "Outbox report")
      yield* store.claim(child)

      const wakes: SessionID[] = []
      const report = SubagentReport.make({
        store,
        jobs,
        inbox,
        draining: Effect.succeed(new Set()),
        isActive: () => Effect.succeed(false),
        poke: (sessionID) => Effect.sync(() => void wakes.push(sessionID)),
      })
      const job = yield* jobs.start({
        id: child,
        type: "subagent",
        recovery: {
          kind: "subagent",
          parentSessionID: parent,
          childSessionID: child,
          agent: "explore",
          description: "Outbox audit",
        },
        background: true,
        run: Effect.never,
      })
      const generation = (yield* jobs.currentGeneration(child))?.generation
      report.started(child, { startedSeq: 0, boundGeneration: generation })
      const settlement = yield* report.prepare(child, { type: "succeeded" })

      // Simulated crash right after the terminal publish: the release and outbox row are
      // already durable, and nothing has been admitted for the parent yet.
      yield* settlement.commit()
      expect(yield* claimValue(database, child)).toBeNull()
      expect(yield* SessionInbox.list(database.db, parent)).toEqual([])
      expect(yield* database.db.select().from(JobTable).all().pipe(Effect.orDie)).toMatchObject([
        {
          notification_id: job.notificationID,
          id: child,
          session_id: parent,
          status: "completed",
          output: "Outbox report",
          recovery: { outstanding: [] },
        },
      ])

      yield* settlement.deliver
      expect(wakes).toEqual([parent])
      expect(yield* SessionInbox.list(database.db, parent)).toMatchObject([
        { type: "synthetic", payload: { text: expect.stringContaining("Outbox report") } },
      ])
      expect(yield* jobs.pendingBackground).toEqual([])

      // A staged revert admits the notice but never wakes the parent.
      const revertChild = sessionID("ses_outbox_revert_child")
      yield* seedSessions(database, [revertChild], { parent_id: parent, agent: "explore", title: "Reverted audit" })
      yield* database.db
        .update(SessionTable)
        .set({ revert: { messageID: SessionMessage.ID.create() } })
        .where(eq(SessionTable.id, parent))
        .run()
        .pipe(Effect.orDie)
      yield* seedAssistant(database, revertChild, 100, "Reverted report")
      const revertJob = yield* jobs.start({
        id: revertChild,
        type: "subagent",
        recovery: {
          kind: "subagent",
          parentSessionID: parent,
          childSessionID: revertChild,
          agent: "explore",
          description: "Reverted audit",
        },
        background: true,
        run: Effect.never,
      })
      const revertSettlement = yield* report.prepare(revertChild, { type: "succeeded" })
      yield* revertSettlement.commit()
      yield* revertSettlement.deliver
      expect(yield* SessionInbox.list(database.db, parent)).toHaveLength(2)
      expect(wakes).toEqual([parent])
      expect(yield* jobs.pendingBackground).toEqual([])
      expect(revertJob.notificationID).toBeDefined()
    }),
  )

  it.effect("acknowledges a parent deleted before or after commit without crashing", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const store = yield* SessionStore.Service
      const jobs = yield* Job.Service
      const inbox = yield* SessionInbox.Service
      const report = SubagentReport.make({
        store,
        jobs,
        inbox,
        draining: Effect.succeed(new Set()),
        isActive: () => Effect.succeed(false),
        poke: () => Effect.void,
      })

      for (const afterCommit of [false, true]) {
        const parent = sessionID(`ses_deleted_parent_${afterCommit}`)
        const child = sessionID(`ses_deleted_child_${afterCommit}`)
        yield* seedSessions(database, [parent])
        yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Deleted audit" })
        yield* seedAssistant(database, child, 100, "Deletion report")
        yield* store.claim(child)
        const job = yield* jobs.start({
          id: child,
          type: "subagent",
          recovery: {
            kind: "subagent",
            parentSessionID: parent,
            childSessionID: child,
            agent: "explore",
            description: "Deleted audit",
          },
          background: true,
          run: Effect.never,
        })
        const settlement = yield* report.prepare(child, { type: "succeeded" })
        if (!afterCommit) {
          yield* database.db.delete(SessionTable).where(eq(SessionTable.id, parent)).run().pipe(Effect.orDie)
        }
        yield* settlement.commit()
        if (afterCommit) {
          yield* database.db.delete(SessionTable).where(eq(SessionTable.id, parent)).run().pipe(Effect.orDie)
        }
        yield* settlement.deliver
        expect(yield* jobs.pendingBackground).toEqual([])
        expect(yield* SessionInbox.list(database.db, parent)).toEqual([])
        expect(job.notificationID).toBeDefined()
      }
    }),
  )

  it.effect("retains a conflicted marker and keeps the settled hook alive", () =>
    Effect.gen(function* () {
      const database = yield* Database.Service
      const jobs = yield* Job.Service
      const inbox = yield* SessionInbox.Service
      const parent = sessionID("ses_conflict_parent")
      const child = sessionID("ses_conflict_child")
      yield* seedSessions(database, [parent])
      yield* seedSessions(database, [child], { parent_id: parent, agent: "explore", title: "Conflict audit" })

      const notificationID = SessionMessage.ID.create()
      yield* inbox.admit({
        id: notificationID,
        sessionID: parent,
        item: { type: "user", payload: { text: "User input" }, delivery: "steer" },
      })
      const scope = yield* Scope.make()
      yield* Effect.addFinalizer(() => Scope.close(scope, Exit.void))
      const context = yield* buildExecution(scope, () => Effect.void)
      const execution = Context.get(context, SessionExecution.Service)
      const job = yield* jobs.start({
        id: child,
        type: "subagent",
        recovery: {
          kind: "subagent",
          parentSessionID: parent,
          childSessionID: child,
          agent: "explore",
          description: "Conflict audit",
        },
        notificationID,
        background: true,
        run: execution.resume(child).pipe(Effect.as("")),
      })

      yield* jobs.wait({ id: job.id })
      // Settlement must not die on admission conflict, and the durable marker is retained.
      yield* execution.awaitIdle(child)
      expect(yield* jobs.pendingBackground).toMatchObject([{ notificationID, status: "completed" }])
      expect(yield* SessionInbox.list(database.db, parent)).toMatchObject([
        { type: "user", payload: { text: "User input" } },
      ])
      const marker = (yield* jobs.pendingBackground)[0]
      if (marker) yield* jobs.completeBackground(marker.notificationID)
    }),
  )
})

function sessionID(value: string): SessionID {
  return SessionSchema.ID.make(value)
}

function text(item: SessionInbox.Info | undefined) {
  if (item?.type !== "synthetic") return ""
  return item.payload.text
}

/** Builds the local execution layer against the harness services and a stubbed runner. */
function buildExecution(scope: Scope.Scope, drain: Drain) {
  return Effect.gen(function* () {
    const database = yield* Database.Service
    const bus = yield* Bus.Service
    const store = yield* SessionStore.Service
    const jobs = yield* Job.Service
    const inbox = yield* SessionInbox.Service
    const runner = Layer.succeed(
      SessionRunner.Service,
      SessionRunner.Service.of({
        drain: (input) => drain(input).pipe(Effect.as(SessionRunner.DrainResult.Complete())),
      }),
    )
    const locations = Layer.effect(
      LocationServiceMap.Service,
      makeLocationServiceMap(
        () =>
          // The settlement test only needs the Session runner from the Location graph.
          // oxlint-disable-next-line typescript-eslint/no-unsafe-type-assertion
          runner as unknown as Layer.Layer<LocationServices, FileSystem.DirectoryNotFoundError>,
      ),
    )
    return yield* Layer.buildWithScope(
      SessionExecution.layer.pipe(
        Layer.provide(Layer.succeed(Database.Service, database)),
        Layer.provide(Layer.succeed(Bus.Service, bus)),
        Layer.provide(Layer.succeed(SessionStore.Service, store)),
        Layer.provide(Layer.succeed(SessionInbox.Service, inbox)),
        Layer.provide(Layer.succeed(Job.Service, jobs)),
        Layer.provide(
          AppNodeBuilder.build(Instance.node, [LocationServiceMap.node.replace(locations)]).pipe(Layer.fresh),
        ),
      ),
      scope,
    )
  })
}

type SeedValues = Partial<
  Pick<
    typeof SessionTable.$inferInsert,
    "time_suspended" | "resume_attempts" | "parent_id" | "title" | "revert" | "metadata"
  >
> & { readonly agent?: string }

function seedSessions(
  database: Database.Service["Service"],
  sessionIDs: ReadonlyArray<SessionID>,
  values: SeedValues = {},
) {
  return Effect.gen(function* () {
    const { agent, ...rest } = values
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
          ...rest,
          ...(agent ? { agent: Agent.ID.make(agent) } : {}),
        })),
      )
      .run()
      .pipe(Effect.orDie)
  })
}

const encodeMessage = Schema.encodeSync(SessionMessage.Info)

// A reply belongs to the busy period that produced it, after its execution-started event.
function replies(database: Database.Service["Service"], child: SessionID, ...texts: string[]): Drain {
  return ({ sessionID }) =>
    Effect.gen(function* () {
      if (sessionID !== child) return
      const text = texts.shift()
      if (text === undefined) return
      const seq = yield* Bus.latestSequence(database.db, child)
      yield* seedAssistant(database, child, seq + 1, text)
    })
}

function seedAssistant(database: Database.Service["Service"], sessionID: SessionID, seq: number, text: string) {
  const id = SessionMessage.ID.make(`msg_seed_${sessionID}_${seq}`)
  const {
    id: _,
    type,
    ...data
  } = encodeMessage(
    SessionMessage.Assistant.make({
      id,
      type: "assistant",
      agent: Agent.ID.make("build"),
      model: { id: Model.ID.make("model"), providerID: Provider.ID.make("provider") },
      content: [SessionMessage.AssistantText.make({ type: "text", text })],
      time: { created: DateTime.makeUnsafe(0), completed: DateTime.makeUnsafe(1) },
    }),
  )
  return database.db
    .insert(SessionMessageTable)
    .values({ id, session_id: sessionID, type, seq, time_created: 0, data })
    .run()
    .pipe(Effect.orDie)
}

function claimValue(database: Database.Service["Service"], sessionID: SessionID) {
  return database.db
    .select({ claimed: SessionTable.time_suspended })
    .from(SessionTable)
    .where(eq(SessionTable.id, sessionID))
    .get()
    .pipe(
      Effect.orDie,
      Effect.map((row) => row?.claimed),
    )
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
