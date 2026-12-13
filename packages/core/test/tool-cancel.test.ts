import { describe, expect } from "bun:test"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Flag } from "@opencode/core/flag"
import { Job } from "@opencode/core/job"
import { Session } from "@opencode/core/session"
import { SessionMessage } from "@opencode/core/session/message"
import { Tool } from "@opencode/core/tool"
import { CancelTool } from "@opencode/core/tool/plugin/cancel"
import { Job as JobSchema } from "@opencode/schema/job"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { Deferred, Effect, Fiber, Layer, Ref, Stream } from "effect"
import { TestClock } from "effect/testing"
import { tempGlobalLayer } from "./fixture/global"
import { testEffect } from "./lib/effect"
import { executeTool, registerToolPlugin, toolNodeReplacements } from "./lib/tool"

const flags = Flag.testLayer([], { overrides: "full_codemode" })
const cancelNode = makeLocationNode({
  name: "test/cancel-tool-plugin",
  layer: Layer.effectDiscard(registerToolPlugin(CancelTool.Plugin)),
  deps: [Tool.node, Job.node, Session.node, Flag.node],
})

const it = testEffect(
  AppNodeBuilder.build(LayerNode.group([Tool.node, Job.node, Bus.node, Database.node, Global.node, cancelNode]), [
    ...toolNodeReplacements(),
    Session.node.replace(
      Layer.mock(Session.Service, {
        revert: {
          stage: () => Effect.die("unused session.revert.stage"),
          clear: () => Effect.die("unused session.revert.clear"),
          commit: () => Effect.die("unused session.revert.commit"),
        },
      }),
    ),
    Database.node.replace(Database.configured({ path: ":memory:" })),
    Global.node.replace(tempGlobalLayer),
    Flag.node.replace(flags),
  ]),
)

const owner = Session.ID.make("ses_cancel_tool")
const call = (ids: ReadonlyArray<string>, id = "call-cancel") => ({
  sessionID: owner,
  agent: Agent.ID.make("build"),
  messageID: SessionMessage.ID.make("msg_cancel_tool"),
  call: { type: "tool-call" as const, id, name: "cancel", input: { ids } },
})

const backgroundJob = (
  jobs: Job.Interface,
  id: string,
  input: { run: Effect.Effect<string>; cancel?: Effect.Effect<void> },
) =>
  jobs.start({
    id,
    type: "codemode",
    title: id,
    background: true,
    recovery: { kind: "codemode", sessionID: owner, jobID: id },
    run: input.run,
    ...(input.cancel === undefined ? {} : { cancel: input.cancel }),
  })

const untilGone = (jobs: Job.Interface, id: string) =>
  Effect.gen(function* () {
    for (let attempt = 0; attempt < 20; attempt++) {
      if ((yield* jobs.get(id)) === undefined) return
      yield* Effect.yieldNow
    }
    yield* Effect.die(`job ${id} did not leave the registry`)
  })

describe("cancel tool stopping", () => {
  it.effect("returns Stopping after the shared budget when a cancel hook stalls, and joins a repeated cancel", () =>
    Effect.gen(function* () {
      const release = yield* Deferred.make<void>()
      yield* Effect.gen(function* () {
        const jobs = yield* Job.Service
        const tools = yield* Tool.Service
        const entered = yield* Deferred.make<void>()
        const hookRuns = yield* Ref.make(0)
        const cancelledEvents = yield* Ref.make(0)
        const bus = yield* Bus.Service
        yield* bus.subscribe(JobSchema.Event.Updated).pipe(
          Stream.runForEach((event) =>
            event.data.info.id === "job_stuck_hook" && event.data.info.status === "cancelled"
              ? Ref.update(cancelledEvents, (count) => count + 1)
              : Effect.void,
          ),
          Effect.forkScoped({ startImmediately: true }),
        )
        const job = yield* backgroundJob(jobs, "job_stuck_hook", {
          run: Effect.never,
          cancel: Ref.update(hookRuns, (count) => count + 1).pipe(
            Effect.andThen(Deferred.succeed(entered, undefined)),
            Effect.andThen(Deferred.await(release)),
          ),
        })

        const first = yield* executeTool(tools, call([job.id])).pipe(Effect.forkChild({ startImmediately: true }))
        yield* Deferred.await(entered)
        yield* TestClock.adjust("2 seconds")
        yield* Effect.yieldNow
        expect(first.pollUnsafe()).toBeDefined()
        expect(yield* Fiber.join(first)).toMatchObject({
          status: "completed",
          output: `Stopping ${job.id}. Cleanup is still running.`,
        })
        expect(yield* Ref.get(hookRuns)).toBe(1)
        expect(yield* Deferred.isDone(release)).toBe(false)

        const again = yield* executeTool(tools, call([job.id], "call-cancel-again")).pipe(
          Effect.forkChild({ startImmediately: true }),
        )
        yield* Effect.yieldNow
        yield* TestClock.adjust("2 seconds")
        expect(yield* Fiber.join(again)).toMatchObject({
          status: "completed",
          output: `Stopping ${job.id}. Cleanup is still running.`,
        })
        expect(yield* Ref.get(hookRuns)).toBe(1)

        yield* Deferred.succeed(release, undefined)
        yield* untilGone(jobs, job.id)
        yield* Effect.yieldNow
        expect(yield* Ref.get(cancelledEvents)).toBe(1)
        expect(yield* jobs.pendingBackground).toEqual([])
      }).pipe(Effect.ensuring(Deferred.succeed(release, undefined)))
    }),
  )

  it.effect("returns Stopping when a committed cancel is held by a scope finalizer", () =>
    Effect.gen(function* () {
      const release = yield* Deferred.make<void>()
      yield* Effect.gen(function* () {
        const jobs = yield* Job.Service
        const tools = yield* Tool.Service
        const hooked = yield* Deferred.make<void>()
        const job = yield* backgroundJob(jobs, "job_stuck_finalizer", {
          run: Effect.scoped(
            Effect.acquireRelease(Effect.void, () => Deferred.await(release)).pipe(Effect.andThen(Effect.never)),
          ),
          cancel: Deferred.succeed(hooked, undefined),
        })

        const fiber = yield* executeTool(tools, call([job.id])).pipe(Effect.forkChild({ startImmediately: true }))
        yield* Deferred.await(hooked)
        yield* TestClock.adjust("2 seconds")
        yield* Effect.yieldNow
        expect(fiber.pollUnsafe()).toBeDefined()
        expect(yield* Fiber.join(fiber)).toMatchObject({
          status: "completed",
          output: `Stopping ${job.id}. Cleanup is still running.`,
        })

        yield* Deferred.succeed(release, undefined)
        yield* untilGone(jobs, job.id)
      }).pipe(Effect.ensuring(Deferred.succeed(release, undefined)))
    }),
  )

  it.effect("returns Cancelled when cleanup finishes inside the budget", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const tools = yield* Tool.Service
      const job = yield* backgroundJob(jobs, "job_fast_cancel", { run: Effect.never, cancel: Effect.void })

      expect(yield* executeTool(tools, call([job.id]))).toMatchObject({
        status: "completed",
        output: `Cancelled ${job.id}.`,
      })
      expect(yield* jobs.get(job.id)).toBeUndefined()
      expect(yield* jobs.pendingBackground).toEqual([])
    }),
  )

  it.effect("reports a job that finished before the cancel without running its hook", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const tools = yield* Tool.Service
      const hookRuns = yield* Ref.make(0)
      const job = yield* backgroundJob(jobs, "job_finished_first", {
        run: Effect.succeed("done"),
        cancel: Ref.update(hookRuns, (count) => count + 1),
      })
      yield* jobs.wait({ id: job.id })

      expect(yield* executeTool(tools, call([job.id]))).toMatchObject({
        status: "completed",
        output: `${job.id} had already finished.`,
      })
      expect(yield* Ref.get(hookRuns)).toBe(0)
    }),
  )

  it.effect("does not let a late cleanup touch a reused job id", () =>
    Effect.gen(function* () {
      const release = yield* Deferred.make<void>()
      yield* Effect.gen(function* () {
        const jobs = yield* Job.Service
        const tools = yield* Tool.Service
        const oldHook = yield* Deferred.make<void>()
        const oldRunStopped = yield* Deferred.make<void>()
        const old = yield* backgroundJob(jobs, "job_reused_cleanup", {
          run: Effect.never.pipe(Effect.onInterrupt(() => Deferred.succeed(oldRunStopped, undefined))),
          cancel: Deferred.succeed(oldHook, undefined).pipe(Effect.andThen(Deferred.await(release))),
        })
        const fiber = yield* executeTool(tools, call([old.id])).pipe(Effect.forkChild({ startImmediately: true }))
        yield* Deferred.await(oldHook)
        yield* TestClock.adjust("2 seconds")
        expect(yield* Fiber.join(fiber)).toMatchObject({
          status: "completed",
          output: `Stopping ${old.id}. Cleanup is still running.`,
        })

        const replacement = yield* backgroundJob(jobs, old.id, {
          run: Effect.never,
          cancel: Effect.void,
        })
        expect(yield* jobs.get(old.id)).toMatchObject({ status: "running", started_at: replacement.started_at })

        yield* Deferred.succeed(release, undefined)
        yield* Deferred.await(oldRunStopped)
        yield* Effect.yieldNow
        expect(yield* jobs.get(old.id)).toMatchObject({ status: "running", started_at: replacement.started_at })

        expect(yield* executeTool(tools, call([old.id], "call-reused"))).toMatchObject({
          status: "completed",
          output: `Cancelled ${old.id}.`,
        })
        expect(yield* jobs.get(old.id)).toBeUndefined()
      }).pipe(Effect.ensuring(Deferred.succeed(release, undefined)))
    }),
  )

  it.effect("uses one shared budget for a batch of stalled cancellations", () =>
    Effect.gen(function* () {
      const release = yield* Deferred.make<void>()
      yield* Effect.gen(function* () {
        const jobs = yield* Job.Service
        const tools = yield* Tool.Service
        const firstEntered = yield* Deferred.make<void>()
        const secondEntered = yield* Deferred.make<void>()
        const stalls: string[] = []
        const start = (id: string, entered: Deferred.Deferred<void>) =>
          backgroundJob(jobs, id, {
            run: Effect.never,
            cancel: Effect.sync(() => void stalls.push(id)).pipe(
              Effect.andThen(Deferred.succeed(entered, undefined)),
              Effect.andThen(Deferred.await(release)),
            ),
          })
        const first = yield* start("job_budget_one", firstEntered)
        const second = yield* start("job_budget_two", secondEntered)
        const fiber = yield* executeTool(tools, call([first.id, second.id])).pipe(
          Effect.forkChild({ startImmediately: true }),
        )
        yield* Deferred.await(firstEntered)
        yield* TestClock.adjust("2 seconds")
        yield* Effect.yieldNow
        expect(fiber.pollUnsafe()).toBeDefined()
        expect(yield* Fiber.join(fiber)).toMatchObject({
          status: "completed",
          output: `Stopping ${first.id}. Cleanup is still running.\nStopping ${second.id}. Cleanup is still running.`,
        })
        yield* Deferred.succeed(release, undefined)
        yield* untilGone(jobs, first.id)
        yield* untilGone(jobs, second.id)
        expect(stalls.sort()).toEqual([first.id, second.id])
      }).pipe(Effect.ensuring(Deferred.succeed(release, undefined)))
    }),
  )
})
