import { describe, expect } from "bun:test"
import { Database } from "@opencode/core/database/database"
import { DatabaseMigration } from "@opencode/core/database/migration"
import jobMigration from "@opencode/core/database/migration/20261030054400_job"
import { CodeModeAgents } from "@opencode/core/codemode/agents"
import { CodeModeJob } from "@opencode/core/codemode/job"
import { Flag } from "@opencode/core/flag"
import { Bus } from "@opencode/core/bus"
import { Job } from "@opencode/core/job"
import { JobList } from "@opencode/core/job/list"
import { RecoverySchema } from "@opencode/core/job/recovery"
import { VideoID } from "@opencode/schema/generate"
import { ShellPersistent } from "@opencode/schema/shell-persistent"
import { Job as JobSchema } from "@opencode/schema/job"
import type { Tool } from "@opencode/core/tool"
import { ToolOutput } from "@opencode/core/tool-output"
import { JobTable } from "@opencode/core/job/sql"
import { KVTable } from "@opencode/core/kv/sql"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Integration } from "@opencode/core/integration"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { eq, like } from "drizzle-orm"
import { Cause, DateTime, Deferred, Effect, Exit, Fiber, Schema, Scope, Stream } from "effect"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionSchema } from "@opencode/core/session/schema"
import { testEffect } from "./lib/effect"

const it = testEffect(AppNodeBuilder.build(LayerNode.group([Job.node, Bus.node, Database.node, Global.node])))
const testFlags = {
  current: () => Flag.resolve({ entries: [], channel: "latest", overrides: "full_codemode" }),
  enabled: () => Effect.succeed(true),
} as unknown as Flag.Interface

describe("Job", () => {
  it.live("tracks process-local work through explicit observation", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const latch = yield* Deferred.make<void>()
      const job = yield* jobs.start({
        id: "job_metadata",
        type: "test",
        metadata: { durable: false },
        run: Deferred.await(latch).pipe(Effect.as("done")),
      })

      expect(job).toMatchObject({ type: "test", status: "running", metadata: { durable: false } })
      expect(yield* jobs.wait({ id: job.id, timeout: 0 })).toMatchObject({
        timedOut: true,
        info: { status: "running" },
      })

      yield* Deferred.succeed(latch, undefined)
      expect(yield* jobs.wait({ id: job.id })).toMatchObject({
        timedOut: false,
        info: { status: "completed", output: "done" },
      })
    }),
  )

  it.live("publishes jobs before starting immediately settling work", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service

      yield* Effect.forEach(Array.from({ length: 100 }), (_, index) => {
        const id = `job_immediate_start_${index}`
        return Effect.gen(function* () {
          const job = yield* jobs.start({
            id,
            type: "test",
            run: jobs
              .get(id)
              .pipe(
                Effect.flatMap((info) =>
                  info?.status === "running"
                    ? Effect.succeed(`done-${index}`)
                    : Effect.fail("job started before publish"),
                ),
              ),
          })

          expect(yield* jobs.wait({ id: job.id })).toMatchObject({
            timedOut: false,
            info: { status: "completed", output: `done-${index}` },
          })
        })
      })
    }),
  )

  it.live("preserves authorization and complete failure details without stacks", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const job = yield* jobs.start({
        id: "job_failure",
        type: "test",
        run: Effect.failCause(
          Cause.combine(
            Cause.fail(
              new Integration.AuthorizationError({
                cause: new Error("authorization failed", { cause: new Error("token expired") }),
              }),
            ),
            Cause.die({ code: "cleanup_failed" }),
          ),
        ),
      })

      expect((yield* jobs.wait({ id: job.id })).info).toMatchObject({
        status: "error",
        error: 'authorization failed\nCaused by: token expired\n{"code":"cleanup_failed"}',
      })
    }),
  )

  it.live("reuses running work when started again with the same ID", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const output = yield* Deferred.make<string>()
      const job = yield* jobs.start({ id: "job_reused", type: "test", run: Deferred.await(output) })

      expect(
        yield* jobs.start({ id: job.id, type: "duplicate", run: Effect.die("Duplicate work must not run") }),
      ).toEqual(job)

      yield* Deferred.succeed(output, "original output")
      expect((yield* jobs.wait({ id: job.id })).info).toMatchObject({
        type: "test",
        status: "completed",
        output: "original output",
      })
    }),
  )

  it.live("ignores an obsolete callback after a cancellation waiter starts a same-ID replacement", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const callback = yield* Deferred.make<() => void>()
      const output = yield* Deferred.make<string>()
      const finalized = yield* Deferred.make<void>()
      const job = yield* jobs.start({
        id: "job_replaced",
        type: "test",
        run: Effect.callback<string>((resume) => {
          Deferred.doneUnsafe(
            callback,
            Effect.succeed(() => resume(Effect.succeed("obsolete output"))),
          )
        }),
      })
      const complete = yield* Deferred.await(callback)
      // Cancellation wakes waiters before closing the old scope, allowing the old callback to race replacement.
      const replacement = yield* jobs.wait({ id: job.id }).pipe(
        Effect.tap((result) => Effect.sync(() => expect(result.info?.status).toBe("cancelled"))),
        Effect.andThen(
          jobs.start({
            id: job.id,
            type: "replacement",
            run: Deferred.await(output).pipe(Effect.ensuring(Deferred.succeed(finalized, undefined))),
          }),
        ),
        Effect.andThen(Effect.sync(complete)),
        Effect.forkChild({ startImmediately: true }),
      )

      yield* jobs.cancel(job.id)
      yield* Fiber.join(replacement)
      expect(yield* jobs.get(job.id)).toMatchObject({ type: "replacement", status: "running" })
      expect(yield* Deferred.isDone(finalized)).toBe(false)

      yield* Deferred.succeed(output, "replacement output")
      expect((yield* jobs.wait({ id: job.id })).info).toMatchObject({
        type: "replacement",
        status: "completed",
        output: "replacement output",
      })
      expect(yield* Deferred.isDone(finalized)).toBe(true)
    }),
  )

  it.live("keeps a same-ID replacement blocked when the cancelled job's waiter exits", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const id = "job_reused"
      const sessionID = SessionSchema.ID.make("ses_parent")
      yield* jobs.start({ id, type: "original", run: Effect.never })

      // Register first so the replacement can block before the original waiter's cleanup.
      const replacement = yield* jobs.wait({ id }).pipe(
        Effect.andThen(jobs.start({ id, type: "replacement", run: Effect.never })),
        Effect.andThen(jobs.block({ id, sessionID })),
        Effect.forkChild({ startImmediately: true }),
      )
      const original = yield* jobs.block({ id, sessionID }).pipe(Effect.forkChild({ startImmediately: true }))
      yield* jobs.cancel(id)
      expect(yield* Fiber.join(original)).toMatchObject({ type: "finished", info: { status: "cancelled" } })
      expect(yield* jobs.backgroundAll({ sessionID })).toMatchObject([{ id, type: "replacement" }])
      expect(yield* Fiber.join(replacement)).toMatchObject({ type: "backgrounded" })
      yield* jobs.cancel(id)
    }),
  )

  it.live("returns finished from a blocking wait when completion wins", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const latch = yield* Deferred.make<void>()
      const job = yield* jobs.start({
        id: "job_finished",
        type: "test",
        run: Deferred.await(latch).pipe(Effect.as("done")),
      })
      const waiting = yield* jobs
        .block({ id: job.id, sessionID: SessionSchema.ID.make("ses_parent") })
        .pipe(Effect.forkIn(yield* Scope.Scope, { startImmediately: true }))

      yield* Deferred.succeed(latch, undefined)

      expect(yield* Fiber.join(waiting)).toMatchObject({
        type: "finished",
        info: { status: "completed", output: "done" },
      })
      expect(yield* jobs.background(job.id)).toBeUndefined()
    }),
  )

  it.live("returns backgrounded from a blocking wait when background wins", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const latch = yield* Deferred.make<void>()
      const job = yield* jobs.start({
        id: "job_backgrounded",
        type: "test",
        run: Deferred.await(latch).pipe(Effect.as("done")),
      })
      const waiting = yield* jobs
        .block({ id: job.id, sessionID: SessionSchema.ID.make("ses_parent") })
        .pipe(Effect.forkIn(yield* Scope.Scope, { startImmediately: true }))

      expect(yield* jobs.background(job.id)).toMatchObject({ id: job.id, status: "running" })
      expect(yield* Fiber.join(waiting)).toMatchObject({
        type: "backgrounded",
        info: { id: job.id, status: "running" },
      })

      yield* Deferred.succeed(latch, undefined)
      expect(yield* jobs.wait({ id: job.id })).toMatchObject({
        timedOut: false,
        info: { status: "completed", output: "done" },
      })
    }),
  )

  it.live("backgrounds only jobs actively blocking a session", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const parent = SessionSchema.ID.make("ses_parent")
      const other = SessionSchema.ID.make("ses_other")
      const latch = yield* Deferred.make<void>()
      const first = yield* jobs.start({
        id: "job_first",
        type: "test",
        run: Deferred.await(latch).pipe(Effect.as("first")),
      })
      const second = yield* jobs.start({
        id: "job_second",
        type: "test",
        run: Deferred.await(latch).pipe(Effect.as("second")),
      })
      const third = yield* jobs.start({
        id: "job_third",
        type: "other",
        run: Deferred.await(latch).pipe(Effect.as("third")),
      })
      const scope = yield* Scope.Scope
      const firstWait = yield* jobs
        .block({ id: first.id, sessionID: parent })
        .pipe(Effect.forkIn(scope, { startImmediately: true }))
      const secondWait = yield* jobs
        .block({ id: second.id, sessionID: other })
        .pipe(Effect.forkIn(scope, { startImmediately: true }))
      const thirdWait = yield* jobs
        .block({ id: third.id, sessionID: parent })
        .pipe(Effect.forkIn(scope, { startImmediately: true }))

      expect(yield* jobs.backgroundAll({ sessionID: parent, type: "test" })).toMatchObject([{ id: first.id }])
      expect(yield* Fiber.join(firstWait)).toMatchObject({ type: "backgrounded", info: { id: first.id } })

      yield* Deferred.succeed(latch, undefined)
      expect(yield* Fiber.join(secondWait)).toMatchObject({ type: "finished", info: { id: second.id } })
      expect(yield* Fiber.join(thirdWait)).toMatchObject({ type: "finished", info: { id: third.id } })
    }),
  )

  it.live("retains background ownership and terminal output until notification acknowledgment", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const latch = yield* Deferred.make<void>()
      const recovery = {
        kind: "shell" as const,
        sessionID: SessionSchema.ID.make("ses_background_shell"),
        shellID: "shell_background",
        command: "echo done",
      }
      const job = yield* jobs.start({
        id: recovery.shellID,
        type: "shell",
        recovery,
        run: Deferred.await(latch).pipe(Effect.as("done")),
      })

      expect((yield* jobs.pendingBackground).find((item) => item.id === job.id)).toBeUndefined()
      const background = yield* jobs.background(job.id)

      const running = (yield* jobs.pendingBackground).find((item) => item.id === job.id)
      expect(running).toMatchObject({ id: job.id, recovery, status: "running" })
      expect(running?.notificationID).toStartWith("msg_")
      expect(background?.notificationID).toBe(running?.notificationID)

      yield* Deferred.succeed(latch, undefined)
      yield* jobs.wait({ id: job.id })

      const completed = (yield* jobs.pendingBackground).find((item) => item.id === job.id)
      expect(completed).toMatchObject({
        id: job.id,
        notificationID: running?.notificationID,
        recovery,
        status: "completed",
        output: "done",
      })
      if (!completed) return yield* Effect.die("background marker missing")

      yield* jobs.completeBackground(completed.notificationID)
      expect((yield* jobs.pendingBackground).find((item) => item.id === job.id)).toBeUndefined()
    }),
  )

  it.live("persists backgroundAll ownership before releasing a blocked subagent", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const parentSessionID = SessionSchema.ID.make("ses_background_parent")
      const latch = yield* Deferred.make<void>()
      const recovery = {
        kind: "subagent" as const,
        parentSessionID,
        childSessionID: SessionSchema.ID.make("ses_background_child"),
        agent: "explore",
        description: "Explore background recovery",
      }
      const job = yield* jobs.start({
        id: recovery.childSessionID,
        type: "subagent",
        recovery,
        run: Deferred.await(latch).pipe(Effect.as("done")),
      })
      const waiting = yield* jobs
        .block({ id: job.id, sessionID: parentSessionID })
        .pipe(Effect.forkIn(yield* Scope.Scope, { startImmediately: true }))

      yield* jobs.backgroundAll({ sessionID: parentSessionID })
      expect(yield* Fiber.join(waiting)).toMatchObject({ type: "backgrounded", info: { id: job.id } })

      const marker = (yield* jobs.pendingBackground).find((item) => item.id === job.id)
      expect(marker).toMatchObject({ id: job.id, recovery, status: "running" })
      if (!marker) return yield* Effect.die("background marker missing")

      yield* jobs.cancel(job.id)
      expect((yield* jobs.pendingBackground).find((item) => item.id === job.id)).toMatchObject({
        notificationID: marker.notificationID,
        status: "cancelled",
      })
      yield* jobs.completeBackground(marker.notificationID)
    }),
  )

  it.live("retains terminal errors for recovery until notification acknowledgment", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const latch = yield* Deferred.make<void>()
      const job = yield* jobs.start({
        id: "shell_error",
        type: "shell",
        recovery: {
          kind: "shell",
          sessionID: SessionSchema.ID.make("ses_background_error"),
          shellID: "shell_error",
          command: "exit 1",
        },
        run: Deferred.await(latch).pipe(Effect.andThen(Effect.fail(new Error("shell failed")))),
      })

      yield* jobs.background(job.id)
      yield* Deferred.succeed(latch, undefined)
      yield* jobs.wait({ id: job.id })

      const marker = (yield* jobs.pendingBackground).find((item) => item.id === job.id)
      expect(marker).toMatchObject({ id: job.id, status: "error", error: "shell failed" })
      if (!marker) return yield* Effect.die("background marker missing")
      yield* jobs.completeBackground(marker.notificationID)
    }),
  )

  it.live("durably backgrounds recoverable work that has already failed", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const job = yield* jobs.start({
        id: "shell_immediate_error",
        type: "shell",
        recovery: {
          kind: "shell",
          sessionID: SessionSchema.ID.make("ses_immediate_error"),
          shellID: "shell_immediate_error",
          command: "exit 1",
        },
        run: Effect.fail(new Error("shell failed")),
      })
      expect((yield* jobs.wait({ id: job.id })).info?.status).toBe("error")

      const background = yield* jobs.background(job.id)
      expect(background?.notificationID).toStartWith("msg_")
      expect(yield* jobs.pendingBackground).toMatchObject([
        { id: job.id, notificationID: background?.notificationID, status: "error", error: "shell failed" },
      ])
    }),
  )

  it.live("recovers a background marker after its process-local registry closes", () =>
    Effect.gen(function* () {
      const scope = yield* Scope.make()
      const previous = yield* Job.make.pipe(Scope.provide(scope))
      const job = yield* previous.start({
        id: "shell_restart",
        type: "shell",
        recovery: {
          kind: "shell",
          sessionID: SessionSchema.ID.make("ses_background_restart"),
          shellID: "shell_restart",
          command: "sleep 60",
        },
        run: Effect.never,
      })
      yield* previous.background(job.id)
      yield* Scope.close(scope, Exit.void)

      const current = yield* Job.make
      const marker = (yield* current.pendingBackground).find((item) => item.id === job.id)
      expect(marker).toMatchObject({ id: job.id, status: "running" })
      if (!marker) return yield* Effect.die("background marker missing")
      yield* current.completeBackground(marker.notificationID)
    }),
  )

  it.live("preserves running background ownership when its work is interrupted", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const interrupted = yield* Deferred.make<void>()
      const job = yield* jobs.start({
        id: "ses_interrupted_child",
        type: "subagent",
        recovery: {
          kind: "subagent",
          parentSessionID: SessionSchema.ID.make("ses_interrupted_parent"),
          childSessionID: SessionSchema.ID.make("ses_interrupted_child"),
          agent: "explore",
          description: "Continue after shutdown",
        },
        run: Deferred.await(interrupted).pipe(Effect.andThen(Effect.interrupt)),
      })
      yield* jobs.background(job.id)
      yield* Deferred.succeed(interrupted, undefined)
      yield* jobs.wait({ id: job.id })

      const marker = (yield* jobs.pendingBackground).find((item) => item.id === job.id)
      expect(marker).toMatchObject({ id: job.id, status: "running" })
      if (!marker) return yield* Effect.die("background marker missing")
      yield* jobs.completeBackground(marker.notificationID)
    }),
  )

  it.live("interrupts live work without promising settlement after the owning process-local scope closes", () =>
    Effect.gen(function* () {
      const scope = yield* Scope.make()
      const interrupted = yield* Deferred.make<void>()
      const jobs = yield* Job.make.pipe(Scope.provide(scope))
      const job = yield* jobs.start({
        id: "job_abandoned",
        type: "test",
        run: Effect.never.pipe(Effect.ensuring(Deferred.succeed(interrupted, undefined))),
      })

      yield* Scope.close(scope, Exit.void)

      yield* Deferred.await(interrupted).pipe(Effect.timeout("1 second"))
      // The abandoned in-memory registry is not a durable observation channel.
      expect((yield* jobs.get(job.id))?.status).toBe("running")
    }),
  )

  it.live("interrupts observers without settling a background job, or running its cancel hook, on teardown", () =>
    Effect.gen(function* () {
      const scope = yield* Scope.make()
      const jobs = yield* Job.make.pipe(Scope.provide(scope))
      let cancels = 0
      const job = yield* jobs.start({
        id: "shell_teardown",
        type: "shell",
        recovery: {
          kind: "shell",
          sessionID: SessionSchema.ID.make("ses_teardown"),
          shellID: "shell_teardown",
          command: "sleep 60",
        },
        run: Effect.never,
        cancel: Effect.sync(() => void cancels++),
      })
      const background = yield* jobs.background(job.id)
      const observer = yield* jobs.wait({ id: job.id }).pipe(Effect.forkChild({ startImmediately: true }))

      yield* Scope.close(scope, Exit.void)

      const observed = yield* Fiber.await(observer).pipe(Effect.timeout("1 second"))
      expect(Exit.isFailure(observed) && Cause.hasInterruptsOnly(observed.cause)).toBe(true)
      expect(cancels).toBe(0)
      const current = yield* Job.make
      expect(yield* current.pendingBackground).toMatchObject([
        { id: job.id, notificationID: background?.notificationID, status: "running" },
      ])
      if (background?.notificationID) yield* current.completeBackground(background.notificationID)
    }),
  )

  it.live("runs a job's cancel hook when it is cancelled, alone or with its session", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const cancelled: string[] = []
      const start = (id: string) =>
        jobs.start({
          id,
          type: "shell",
          recovery: { kind: "shell", sessionID: SessionSchema.ID.make("ses_cancel_hook"), shellID: id, command: "x" },
          run: Effect.never,
          cancel: Effect.sync(() => void cancelled.push(id)),
        })
      yield* start("shell_cancel_one")
      yield* start("shell_cancel_session")
      yield* jobs.cancel("shell_cancel_one")
      yield* jobs.cancelSession(SessionSchema.ID.make("ses_cancel_hook"))
      expect(cancelled).toEqual(["shell_cancel_one", "shell_cancel_session"])
      // A quiet cancel runs the hook too, and its work still sees a caller cancel as it stops (a subagent interrupts its
      // child on that). The job is marked so no notice follows, and it leaves no outbox row or entry.
      const seen: boolean[] = []
      const quiet = yield* jobs.start({
        id: "shell_cancel_quiet",
        type: "shell",
        recovery: {
          kind: "shell",
          sessionID: SessionSchema.ID.make("ses_cancel_hook"),
          shellID: "shell_cancel_quiet",
          command: "x",
        },
        run: Effect.never.pipe(
          Effect.onInterrupt(() => jobs.isCancelled("shell_cancel_quiet").pipe(Effect.map((c) => void seen.push(c)))),
        ),
        cancel: Effect.sync(() => void cancelled.push("shell_cancel_quiet")),
      })
      yield* jobs.background(quiet.id)
      expect(yield* jobs.cancel(quiet.id, { quiet: true })).toMatchObject({ status: "cancelled", quiet: true })
      expect(cancelled).toContain("shell_cancel_quiet")
      expect(seen).toEqual([true])
      expect(yield* jobs.get(quiet.id)).toBeUndefined()
      expect((yield* jobs.pendingBackground).map((job) => job.id)).not.toContain(quiet.id)
    }),
  )

  it.live("cancels running session jobs and removes unacknowledged SQLite job rows on cancelSession", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const db = (yield* Database.Service).db
      const sessionID = SessionSchema.ID.make("ses_cleanup_owner")
      const otherSessionID = SessionSchema.ID.make("ses_cleanup_other")
      const interrupted = yield* Deferred.make<void>()

      const owned = yield* jobs.start({
        id: "job_cleanup_owned",
        type: "shell",
        recovery: { kind: "shell", sessionID, shellID: "job_cleanup_owned", command: "bun run dev" },
        run: Effect.never.pipe(Effect.ensuring(Deferred.succeed(interrupted, undefined))),
      })
      const other = yield* jobs.start({
        id: "job_cleanup_other",
        type: "shell",
        recovery: { kind: "shell", sessionID: otherSessionID, shellID: "job_cleanup_other", command: "bun test" },
        run: Effect.succeed("kept"),
      })
      yield* jobs.background(owned.id)
      yield* jobs.background(other.id)
      yield* jobs.wait({ id: other.id })

      const cancelled = yield* jobs.cancelSession(sessionID)
      expect(cancelled).toMatchObject([{ id: owned.id, status: "cancelled" }])
      yield* Deferred.await(interrupted).pipe(Effect.timeout("1 second"))

      expect(yield* db.select().from(JobTable).where(eq(JobTable.session_id, sessionID)).all()).toEqual([])
      const remaining = yield* jobs.pendingBackground
      expect(remaining).toMatchObject([{ id: other.id, status: "completed", output: "kept" }])
      if (remaining[0]) yield* jobs.completeBackground(remaining[0].notificationID)
    }),
  )

  it.live("does not restore a consumed background row when its running work settles", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const latch = yield* Deferred.make<void>()
      const job = yield* jobs.start({
        id: "shell_consumed_before_settle",
        type: "shell",
        recovery: {
          kind: "shell",
          sessionID: SessionSchema.ID.make("ses_consumed_before_settle"),
          shellID: "shell_consumed_before_settle",
          command: "bun test",
        },
        run: Deferred.await(latch).pipe(Effect.as("done")),
      })

      const background = yield* jobs.background(job.id)
      if (!background?.notificationID) return yield* Effect.die("background marker missing")
      const waiting = yield* jobs.wait({ id: job.id }).pipe(Effect.forkChild({ startImmediately: true }))

      yield* jobs.completeBackground(background.notificationID)
      expect(yield* jobs.pendingBackground).toEqual([])
      expect(yield* jobs.backgroundJobs).toEqual([])

      yield* Deferred.succeed(latch, undefined)
      expect(yield* Fiber.join(waiting)).toMatchObject({ info: { status: "completed", output: "done" } })
      // Settling a consumed job must not re-insert the row its notification already cleared.
      expect(yield* jobs.pendingBackground).toEqual([])
      expect(yield* jobs.backgroundJobs).toEqual([])
      expect(yield* jobs.get(job.id)).toBeUndefined()
    }),
  )

  it.live("classifies a backgrounded subagent report and marks it settling", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const latch = yield* Deferred.make<void>()
      const recovery = {
        kind: "subagent" as const,
        parentSessionID: SessionSchema.ID.make("ses_report_parent"),
        childSessionID: SessionSchema.ID.make("ses_report_child"),
        agent: "explore",
        description: "Report work",
      }
      const job = yield* jobs.start({
        id: recovery.childSessionID,
        type: "subagent",
        title: "Report work",
        recovery,
        background: true,
        run: Deferred.await(latch).pipe(Effect.as("done")),
      })
      if (!job.notificationID) return yield* Effect.die("background marker missing")

      expect(yield* jobs.currentGeneration(job.id)).toMatchObject({ running: true })
      expect(yield* jobs.prepareSubagentReport(job.id)).toEqual({
        mode: "background",
        notificationID: job.notificationID,
        recovery,
        startedAt: job.started_at,
      })
      expect(yield* jobs.currentGeneration(job.id)).toMatchObject({ running: false })
      expect(yield* jobs.prepareSubagentReport(job.id)).toEqual({ mode: "none" })
      expect(yield* jobs.currentGeneration("job_missing")).toBeUndefined()

      yield* Deferred.succeed(latch, undefined)
      yield* jobs.wait({ id: job.id })
      // The settlement commit owns the terminal row while this generation is settling.
      // Settling must not overwrite it with a stale running-period value.
      expect(yield* jobs.pendingBackground).toMatchObject([{ notificationID: job.notificationID, status: "running" }])
      yield* jobs.recordSubagentReport({
        notificationID: job.notificationID,
        recovery,
        status: "completed",
        output: "done",
        startedAt: job.started_at,
      })
      expect(yield* jobs.pendingBackground).toMatchObject([
        { notificationID: job.notificationID, status: "completed", output: "done" },
      ])
      yield* jobs.completeBackground(job.notificationID)
    }),
  )

  it.live("starts a fresh generation while the previous subagent report is settling", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const latch = yield* Deferred.make<void>()
      const recovery = {
        kind: "subagent" as const,
        parentSessionID: SessionSchema.ID.make("ses_settling_parent"),
        childSessionID: SessionSchema.ID.make("ses_settling_child"),
        agent: "explore",
        description: "Settling work",
      }
      const job = yield* jobs.start({
        id: recovery.childSessionID,
        type: "subagent",
        recovery,
        background: true,
        run: Deferred.await(latch).pipe(Effect.as("old")),
      })
      const generation = (yield* jobs.currentGeneration(job.id))?.generation
      if (generation === undefined) return yield* Effect.die("generation missing")
      const oldWait = yield* jobs.wait({ id: job.id }).pipe(Effect.forkChild({ startImmediately: true }))

      expect(yield* jobs.prepareSubagentReport(job.id)).toMatchObject({ mode: "background" })
      expect(yield* jobs.currentGeneration(job.id)).toEqual({ generation, running: false })

      const replacementLatch = yield* Deferred.make<string>()
      yield* jobs.start({
        id: job.id,
        type: "subagent",
        recovery,
        background: true,
        run: Deferred.await(replacementLatch),
      })
      const current = yield* jobs.currentGeneration(job.id)
      expect(current?.generation).not.toBe(generation)
      expect(current?.running).toBe(true)

      yield* Deferred.succeed(latch, undefined)
      // The superseded generation still resolves its waiters instead of dropping the settlement.
      expect(yield* Fiber.join(oldWait)).toMatchObject({
        timedOut: false,
        info: { status: "completed", output: "old" },
      })
      expect(yield* jobs.get(job.id)).toMatchObject({ status: "running" })

      yield* Deferred.succeed(replacementLatch, "new")
      expect((yield* jobs.wait({ id: job.id })).info).toMatchObject({ status: "completed", output: "new" })
    }),
  )

  it.live("keeps the replacement generation's row while the superseded report settles", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const latch = yield* Deferred.make<void>()
      const recovery = {
        kind: "subagent" as const,
        parentSessionID: SessionSchema.ID.make("ses_race_parent"),
        childSessionID: SessionSchema.ID.make("ses_race_child"),
        agent: "explore",
        description: "Race work",
      }
      const job = yield* jobs.start({
        id: recovery.childSessionID,
        type: "subagent",
        recovery,
        background: true,
        run: Deferred.await(latch).pipe(Effect.as("old")),
      })
      const prepared = yield* jobs.prepareSubagentReport(job.id)
      if (prepared.mode !== "background") return yield* Effect.die("background report expected")

      const replacementLatch = yield* Deferred.make<string>()
      yield* jobs.start({
        id: job.id,
        type: "subagent",
        recovery,
        background: true,
        run: Deferred.await(replacementLatch),
      })

      yield* jobs.recordSubagentReport({
        notificationID: prepared.notificationID,
        recovery,
        status: "completed",
        output: "old",
        startedAt: prepared.startedAt,
      })
      yield* jobs.completeBackground(prepared.notificationID)

      // The replacement's durable row is the only restart marker for the new generation, so it must
      // survive the superseded generation's settlement.
      expect((yield* jobs.pendingBackground).find((row) => row.id === job.id)).toMatchObject({ status: "running" })

      yield* Deferred.succeed(latch, undefined)
      yield* Deferred.succeed(replacementLatch, "new")
      expect((yield* jobs.wait({ id: job.id })).info).toMatchObject({ status: "completed", output: "new" })
    }),
  )

  it.live("matches an external cancel to its busy period through the bound generation", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const recovery = {
        kind: "subagent" as const,
        parentSessionID: SessionSchema.ID.make("ses_cancel_bound_parent"),
        childSessionID: SessionSchema.ID.make("ses_cancel_bound_child"),
        agent: "explore",
        description: "Cancelled during the busy period",
      }
      const job = yield* jobs.start({
        id: recovery.childSessionID,
        type: "subagent",
        recovery,
        background: true,
        run: Effect.never,
      })
      const generation = (yield* jobs.currentGeneration(job.id))?.generation
      if (generation === undefined) return yield* Effect.die("generation missing")

      yield* jobs.cancel(job.id)
      expect(yield* jobs.get(job.id)).toMatchObject({ status: "cancelled" })
      // The cancel consumed the live entry; its matching generation still belongs to this busy period.
      expect(yield* jobs.prepareSubagentReport(job.id, generation - 1)).toEqual({ mode: "none" })
      expect(yield* jobs.prepareSubagentReport(job.id, generation)).toMatchObject({ mode: "background" })
      expect(yield* jobs.prepareSubagentReport(job.id)).toEqual({ mode: "none" })
    }),
  )

  it.live("writes subagent outbox rows with pure SQL upserts outside the live registry", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const db = (yield* Database.Service).db
      const notificationID = SessionMessage.ID.create()
      const recovery = {
        kind: "subagent" as const,
        parentSessionID: SessionSchema.ID.make("ses_outbox_parent"),
        childSessionID: SessionSchema.ID.make("ses_outbox_child"),
        agent: "explore",
        description: "Outbox report",
      }

      yield* jobs.recordSubagentReport({
        notificationID,
        recovery,
        status: "completed",
        output: "report body",
        startedAt: 1234,
      })
      expect(yield* jobs.get(recovery.childSessionID)).toBeUndefined()
      expect(yield* jobs.pendingBackground).toMatchObject([
        { id: recovery.childSessionID, notificationID, status: "completed", output: "report body", recovery },
      ])

      yield* jobs.recordSubagentReport({ notificationID, recovery, status: "error", error: "failed" })
      const rows = yield* db.select().from(JobTable).all()
      expect(rows).toHaveLength(1)
      expect(rows[0]).toMatchObject({
        notification_id: notificationID,
        id: recovery.childSessionID,
        session_id: recovery.parentSessionID,
        child_session_id: recovery.childSessionID,
        kind: "subagent",
        status: "error",
        output: null,
        error: "failed",
        time_created: 1234,
      })

      yield* jobs.deleteBackgroundRow(notificationID)
      expect(yield* jobs.pendingBackground).toEqual([])
    }),
  )

  it.live("publishes generic Job.Progress on experimental.job.updated and backgroundJobs with dedup", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const bus = yield* Bus.Service
      const latch = yield* Deferred.make<void>()
      const seen: Array<JobSchema.Info> = []
      yield* bus.subscribe(JobSchema.Event.Updated).pipe(
        Stream.runForEach((event) =>
          Effect.sync(() => {
            seen.push(event.data.info)
          }),
        ),
        Effect.forkScoped({ startImmediately: true }),
      )
      const videoID = VideoID.create()
      const job = yield* jobs.start({
        id: videoID,
        type: "generate_video",
        title: "Ocean waves",
        background: true,
        recovery: {
          kind: "video",
          sessionID: SessionSchema.ID.make("ses_progress"),
          path: "/tmp/waves.mp4",
          videoID,
        },
        run: Deferred.await(latch).pipe(Effect.as("done")),
      })

      const step1: JobSchema.Progress = {
        progress: 0.4,
        message: "12s rendered · Window 2/5",
        phase: "rendering",
        etaSeconds: 45,
        previews: ["https://cdn.example/p0.mp4"],
      }
      yield* jobs.progress(job.id, step1)
      // Identical snapshot must not emit a duplicate update.
      yield* jobs.progress(job.id, { ...step1, previews: ["https://cdn.example/p0.mp4"] })
      yield* jobs.progress(job.id, { progress: 2, total: 4, message: "Refining 2 of 4", phase: "refining", etaSeconds: 15 })

      const listed = yield* jobs.backgroundJobs
      expect(listed).toMatchObject([
        {
          kind: "video",
          id: videoID,
          progress: { progress: 2, total: 4, message: "Refining 2 of 4", phase: "refining", etaSeconds: 15 },
        },
      ])
      yield* Effect.yieldNow
      expect(seen.filter((item) => item.id === videoID && item.progress !== undefined)).toHaveLength(2)

      yield* Deferred.succeed(latch, undefined)
      yield* jobs.wait({ id: job.id })
    }),
  )

  it.live("persists a background marker before forking background work", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const notificationID = SessionMessage.ID.create()
      const recovery = {
        kind: "subagent" as const,
        parentSessionID: SessionSchema.ID.make("ses_atomic_parent"),
        childSessionID: SessionSchema.ID.make("ses_atomic_child"),
        agent: "explore",
        description: "Atomic start",
      }
      const job = yield* jobs.start({
        id: recovery.childSessionID,
        type: "subagent",
        recovery,
        notificationID,
        background: true,
        // The row must already be durable when the run begins, not after an async handoff.
        run: jobs.pendingBackground.pipe(
          Effect.map((rows) =>
            String(rows.some((row) => row.notificationID === notificationID && row.status === "running")),
          ),
        ),
      })

      expect(job.notificationID).toBe(notificationID)
      expect((yield* jobs.wait({ id: job.id })).info).toMatchObject({ status: "completed", output: "true" })
      expect(yield* jobs.pendingBackground).toMatchObject([{ notificationID, status: "completed", output: "true" }])
      yield* jobs.completeBackground(notificationID)
    }),
  )

  it.live("supersedes a running row an earlier process left for the same child", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const recovery = {
        kind: "subagent" as const,
        parentSessionID: SessionSchema.ID.make("ses_orphan_parent"),
        childSessionID: SessionSchema.ID.make("ses_orphan_child"),
        agent: "explore",
        description: "Orphaned work",
      }
      // A row from a process that died before settling it: durable, running, and owned by no live generation.
      const db = (yield* Database.Service).db
      const notificationID = SessionMessage.ID.create()
      const earlier = DateTime.toEpochMillis(yield* DateTime.now)
      yield* db
        .insert(JobTable)
        .values({
          notification_id: notificationID,
          id: recovery.childSessionID,
          session_id: recovery.parentSessionID,
          child_session_id: recovery.childSessionID,
          kind: "subagent",
          title: recovery.description,
          status: "running",
          output: null,
          error: null,
          recovery,
          time_created: earlier - 60_000,
          time_updated: earlier - 60_000,
        })
        .run()
        .pipe(Effect.orDie)
      const current = yield* jobs.start({
        id: recovery.childSessionID,
        type: "subagent",
        recovery,
        background: true,
        run: Effect.never,
      })
      if (!current.notificationID) return yield* Effect.die("background marker missing")

      yield* jobs.recordSubagentReport({
        notificationID: current.notificationID,
        recovery,
        status: "completed",
        output: "reported",
        startedAt: current.started_at,
      })

      expect((yield* jobs.pendingBackground).find((row) => row.id === current.id)).toMatchObject({
        status: "completed",
      })
      yield* jobs.completeBackground(current.notificationID)
    }),
  )

  it.live("deletes nothing without a generation start time or an older row", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const recovery = {
        kind: "subagent" as const,
        parentSessionID: SessionSchema.ID.make("ses_bound_parent"),
        childSessionID: SessionSchema.ID.make("ses_bound_child"),
        agent: "explore",
        description: "Bounded work",
      }
      const db = (yield* Database.Service).db
      const insertRow = (notificationID: SessionMessage.ID, time: number) =>
        db
          .insert(JobTable)
          .values({
            notification_id: notificationID,
            id: recovery.childSessionID,
            session_id: recovery.parentSessionID,
            child_session_id: recovery.childSessionID,
            kind: "subagent",
            title: recovery.description,
            status: "running",
            output: null,
            error: null,
            recovery,
            time_created: time,
            time_updated: time,
          })
          .run()
          .pipe(Effect.orDie)
      const startedAt = DateTime.toEpochMillis(yield* DateTime.now)

      // A report without a start time cannot tell older from newer rows, so it must not delete any.
      const unbound = SessionMessage.ID.create()
      yield* insertRow(unbound, startedAt - 60_000)
      yield* jobs.recordSubagentReport({
        notificationID: SessionMessage.ID.create(),
        recovery,
        status: "completed",
        output: "unbound",
      })
      expect((yield* jobs.pendingBackground).find((row) => row.notificationID === unbound)).toMatchObject({
        status: "running",
      })

      // A row in the same millisecond as the report's generation is kept: `lt` is strict.
      const sameTick = SessionMessage.ID.create()
      yield* insertRow(sameTick, startedAt)
      yield* jobs.recordSubagentReport({
        notificationID: SessionMessage.ID.create(),
        recovery,
        status: "completed",
        output: "same tick",
        startedAt,
      })
      expect((yield* jobs.pendingBackground).find((row) => row.notificationID === sameTick)).toMatchObject({
        status: "running",
      })

      // No stale row at all: the report only writes its own row.
      const own = SessionMessage.ID.create()
      yield* jobs.recordSubagentReport({
        notificationID: own,
        recovery,
        status: "completed",
        output: "alone",
        startedAt,
      })
      // The bound report cleared the older unbound row on the way; only the same-tick row remains.
      expect((yield* jobs.pendingBackground).filter((row) => row.status === "running").map((row) => row.notificationID)).toEqual(
        [sameTick],
      )
      yield* jobs.completeBackground(own)
    }),
  )

  it.live("distinguishes caller cancellation from teardown", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const cancelled = yield* Deferred.make<void>()
      const explicit = yield* jobs.start({
        id: "job_explicit_cancel",
        type: "test",
        run: Effect.never.pipe(Effect.ensuring(Deferred.succeed(cancelled, undefined))),
      })
      expect(yield* jobs.isCancelled(explicit.id)).toBe(false)
      yield* jobs.cancel(explicit.id)
      expect(yield* jobs.isCancelled(explicit.id)).toBe(true)
      yield* Deferred.await(cancelled).pipe(Effect.timeout("1 second"))

      const scope = yield* Scope.make()
      const abandoned = yield* Job.make.pipe(Scope.provide(scope))
      const job = yield* abandoned.start({ id: "job_teardown_cancel", type: "test", run: Effect.never })
      yield* Scope.close(scope, Exit.void)
      // Scope teardown is a shutdown, not a caller cancellation: restart recovery depends on it.
      expect(yield* abandoned.isCancelled(job.id)).toBe(false)
    }),
  )

  it.live("matches a creation-tick cancellation without a bound generation exactly once", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const recovery = {
        kind: "subagent" as const,
        parentSessionID: SessionSchema.ID.make("ses_creation_parent"),
        childSessionID: SessionSchema.ID.make("ses_creation_child"),
        agent: "explore",
        description: "Cancelled on creation",
      }
      yield* jobs.start({
        id: recovery.childSessionID,
        type: "subagent",
        recovery,
        background: true,
        run: Effect.never,
      })
      yield* jobs.cancel(recovery.childSessionID)

      // The started hook never ran, so no generation was bound; the cancel still owns this period.
      expect(yield* jobs.prepareSubagentReport(recovery.childSessionID)).toMatchObject({ mode: "background" })
      expect(yield* jobs.prepareSubagentReport(recovery.childSessionID)).toEqual({ mode: "none" })
    }),
  )

  it.live("excludes settling and consumed work from running background snapshots", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const latch = yield* Deferred.make<void>()
      const recovery = {
        kind: "subagent" as const,
        parentSessionID: SessionSchema.ID.make("ses_snapshot_parent"),
        childSessionID: SessionSchema.ID.make("ses_snapshot_child"),
        agent: "explore",
        description: "Snapshot work",
      }
      const job = yield* jobs.start({
        id: recovery.childSessionID,
        type: "subagent",
        recovery,
        background: true,
        run: Deferred.await(latch).pipe(Effect.as("done")),
      })
      const notificationID = job.notificationID
      if (!notificationID) return yield* Effect.die("background marker missing")

      expect(yield* jobs.runningBackground).toEqual([recovery])
      expect(yield* jobs.prepareSubagentReport(recovery.childSessionID)).toMatchObject({ mode: "background" })
      expect(yield* jobs.runningBackground).toEqual([])

      // A settling live entry without its row must not leak back into the durable list.
      yield* jobs.deleteBackgroundRow(notificationID)
      expect(yield* jobs.backgroundJobs).toEqual([])

      yield* Deferred.succeed(latch, undefined)
      yield* jobs.wait({ id: recovery.childSessionID })
      yield* jobs.completeBackground(notificationID)
      expect(yield* jobs.runningBackground).toEqual([])
    }),
  )

  it.live("migrates legacy kv job.background/* markers into the job table", () =>
    Effect.gen(function* () {
      const db = (yield* Database.Service).db
      const jobs = yield* Job.Service
      const notificationID = SessionMessage.ID.create()
      const sessionID = SessionSchema.ID.make("ses_migrated")

      yield* db.run("DROP TABLE `job`")
      yield* db
        .insert(KVTable)
        .values({
          key: `job.background/${notificationID}`,
          value: {
            id: "shell_legacy",
            notificationID,
            recovery: {
              kind: "shell",
              sessionID,
              shellID: "shell_legacy",
              command: "bun test",
            },
            status: "completed",
            output: "all green",
          },
        })
        .run()

      yield* db.transaction((tx) => DatabaseMigration.execute(jobMigration, tx))

      expect(yield* db.select().from(KVTable).where(like(KVTable.key, "job.background/%")).all()).toEqual([])
      expect(yield* jobs.pendingBackground).toMatchObject([
        {
          id: "shell_legacy",
          notificationID,
          status: "completed",
          output: "all green",
          recovery: { kind: "shell", sessionID, shellID: "shell_legacy", command: "bun test" },
        },
      ])
      yield* jobs.completeBackground(notificationID)
    }),
  )

  it.live("a Code Mode script moved to the background sends no more progress, so no more of its changes", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const scope = yield* Scope.Scope
      const sessionID = SessionSchema.ID.make("ses_codemode_background")
      const run = yield* CodeModeJob.make(jobs, () => Effect.die("no notice expected"), scope).pipe(
        Effect.provideService(Flag.Service, testFlags),
        Effect.provideService(ToolOutput.Service, {
          truncate: Effect.succeed,
          save: () => Effect.succeed(""),
        } as unknown as ToolOutput.Interface),
      )
      if (!run) throw new Error("expected a Code Mode job runner")
      const progress: Tool.Metadata[] = []
      const sent = yield* Deferred.make<void>()
      const gate = yield* Deferred.make<void>()
      const done = yield* Deferred.make<void>()
      const fiber = yield* run(
        {
          sessionID,
          progress: (update: Tool.Metadata) => Effect.sync(() => progress.push(update)),
        } as unknown as Tool.Context,
        (context) =>
          Effect.gen(function* () {
            yield* context.progress({ files: [{ file: "a.ts", status: "added" }] })
            yield* Deferred.succeed(sent, undefined)
            yield* Deferred.await(gate)
            yield* context.progress({
              files: [
                { file: "a.ts", status: "added" },
                { file: "b.ts", status: "added" },
              ],
            })
            yield* Deferred.succeed(done, undefined)
            return {
              content: [{ type: "text" as const, text: "ok" }],
              output: "ok",
            } as unknown as Tool.NormalizedResult
          }),
      ).pipe(Effect.forkIn(scope, { startImmediately: true }))
      yield* Deferred.await(sent)
      yield* jobs.backgroundAll({ sessionID })
      expect((yield* Fiber.join(fiber)).metadata).toMatchObject({ jobID: expect.any(String) })
      yield* Deferred.succeed(gate, undefined)
      yield* Deferred.await(done)

      expect(progress.filter((update) => update.files).map((update) => (update.files as unknown[]).length)).toEqual([1])
    }),
  )

  it.live("sends no notice for a Code Mode script whose worker closed before it settled", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const scope = yield* Scope.Scope
      const sessionID = SessionSchema.ID.make("ses_codemode_closed_worker")
      const notices: Array<string> = []
      const run = yield* CodeModeJob.make(
        jobs,
        (input) =>
          Effect.sync(() => notices.push(input.text)).pipe(
            Effect.as({
              type: "synthetic" as const,
              payload: { text: input.text, description: input.description, metadata: input.metadata },
              delivery: "queue" as const,
              id: input.id ?? SessionMessage.ID.create(),
              sessionID: input.sessionID,
              time: { created: DateTime.makeUnsafe(0) },
            }),
          ),
        scope,
      ).pipe(
        Effect.provideService(Flag.Service, testFlags),
        Effect.provideService(ToolOutput.Service, {
          truncate: Effect.succeed,
          save: () => Effect.succeed(""),
        } as unknown as ToolOutput.Interface),
      )
      if (!run) throw new Error("expected a Code Mode job runner")
      const gate = yield* Deferred.make<void>()
      CodeModeAgents.openWorker(sessionID)
      yield* Effect.addFinalizer(() => Effect.sync(() => CodeModeAgents.releaseWorker(sessionID)))
      yield* run(
        { sessionID, progress: () => Effect.void } as unknown as Tool.Context,
        () =>
          Deferred.await(gate).pipe(
            Effect.as({
              content: [{ type: "text" as const, text: "done" }],
              output: "done",
            } as unknown as Tool.NormalizedResult),
          ),
        { background: true },
      )
      const waiting = yield* CodeModeJob.waitBackground(sessionID).pipe(Effect.forkChild({ startImmediately: true }))
      CodeModeAgents.releaseWorker(sessionID)
      yield* Deferred.succeed(gate, undefined)
      // The delivery ran and settled the job, but a closed worker must not be woken by its notice.
      expect(yield* Fiber.join(waiting)).toBe(true)
      expect(notices).toEqual([])
    }),
  )
})

describe("Job quiescence helpers", () => {
  it.live("tracks unacknowledged background jobs and resolves acknowledged on completeBackground and cancel", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const latch = yield* Deferred.make<void>()
      const recovery = {
        kind: "shell" as const,
        sessionID: SessionSchema.ID.make("ses_ack_shell"),
        shellID: "sh_ack",
        command: "bun test",
      }
      const job = yield* jobs.start({
        id: recovery.shellID,
        type: "shell",
        recovery,
        background: true,
        run: Deferred.await(latch).pipe(Effect.as("done")),
      })
      if (!job.notificationID) return yield* Effect.die("background marker missing")
      const acknowledged = yield* jobs.acknowledged(job.id)
      expect(acknowledged).toBeDefined()
      expect(yield* jobs.unacknowledgedBackground).toEqual([{ id: job.id, recovery }])
      yield* jobs.completeBackground(job.notificationID)
      expect(yield* Deferred.isDone(acknowledged!)).toBe(true)
      expect(yield* jobs.unacknowledgedBackground).toEqual([])
      yield* Deferred.succeed(latch, undefined)
      yield* jobs.wait({ id: job.id })

      const cancelJob = yield* jobs.start({
        id: "sh_ack_cancel",
        type: "shell",
        recovery: { kind: "shell", sessionID: recovery.sessionID, shellID: "sh_ack_cancel", command: "serve" },
        background: true,
        run: Effect.never,
      })
      const cancelledAck = yield* jobs.acknowledged(cancelJob.id)
      expect(cancelledAck).toBeDefined()
      yield* jobs.cancel(cancelJob.id)
      expect(yield* Deferred.isDone(cancelledAck!)).toBe(true)
      expect(yield* jobs.unacknowledgedBackground).toEqual([])
    }),
  )

  it.live("keeps a held job running when its run completes until its notification is acknowledged", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const latch = yield* Deferred.make<void>()
      const job = yield* jobs.start({
        id: "sh_held_settle",
        type: "shell",
        recovery: {
          kind: "shell",
          sessionID: SessionSchema.ID.make("ses_held_settle"),
          shellID: "sh_held_settle",
          command: "serve",
        },
        background: true,
        run: Deferred.await(latch).pipe(Effect.as("")),
      })
      if (!job.notificationID) return yield* Effect.die("background marker missing")
      yield* jobs.hold(job.id)
      yield* Deferred.succeed(latch, undefined)
      yield* Effect.yieldNow
      expect((yield* jobs.get(job.id))?.status).toBe("running")
      yield* jobs.completeBackground(job.notificationID)
      yield* jobs.wait({ id: job.id })
      expect(yield* jobs.get(job.id)).toBeUndefined()
    }),
  )
})

describe("Job shell persistent marker", () => {
  it.live(
    "round-trips persistent through recovery, Job.Shell, listing and markBackground, and decodes legacy rows",
    () =>
      Effect.gen(function* () {
        const sessionID = SessionSchema.ID.make("ses_persistent_shell")
        const legacyRecovery = Schema.decodeUnknownSync(RecoverySchema)({
          kind: "shell",
          sessionID,
          shellID: "sh_legacy",
          command: "serve",
        })
        expect(legacyRecovery).toEqual({
          kind: "shell",
          sessionID,
          shellID: "sh_legacy",
          command: "serve",
        })
        expect(ShellPersistent.isMarked(legacyRecovery)).toBe(false)
        const markedRecovery = Schema.decodeUnknownSync(RecoverySchema)({
          ...legacyRecovery,
          persistent: true,
        })
        expect(ShellPersistent.isMarked(markedRecovery)).toBe(true)

        const legacyJob = Schema.decodeUnknownSync(JobSchema.Shell)({
          kind: "shell",
          id: "sh_legacy",
          sessionID,
          status: "running",
          time: { started: 1 },
          shellID: "sh_legacy",
          command: "serve",
        })
        expect(legacyJob).not.toHaveProperty("persistent")
        expect(Schema.decodeUnknownSync(JobSchema.Shell)({ ...legacyJob, persistent: true })).toMatchObject({
          persistent: true,
        })

        const info = { id: "sh_legacy", type: "shell", status: "running" as const, started_at: 1 }
        expect(JobList.item(info, legacyRecovery)).not.toHaveProperty("persistent")
        expect(JobList.item(info, markedRecovery)).toMatchObject({ kind: "shell", persistent: true })

        const jobs = yield* Job.Service
        const gate = yield* Deferred.make<void>()
        const job = yield* jobs.start({
          id: "sh_persist_background",
          type: "shell",
          recovery: {
            kind: "shell",
            sessionID,
            shellID: "sh_persist_background",
            command: "serve",
            persistent: true,
          },
          run: Deferred.await(gate).pipe(Effect.as("done")),
        })
        yield* jobs.background(job.id)
        expect((yield* jobs.backgroundJobs).find((item) => item.id === job.id)).toMatchObject({
          kind: "shell",
          persistent: true,
        })
        expect(yield* jobs.pendingBackground).toMatchObject([
          {
            id: job.id,
            recovery: { kind: "shell", shellID: "sh_persist_background", persistent: true },
          },
        ])
        yield* Deferred.succeed(gate, undefined)
        yield* jobs.wait({ id: job.id })
      }),
  )
})
