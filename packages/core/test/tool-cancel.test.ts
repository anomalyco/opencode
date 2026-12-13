import { describe, expect } from "bun:test"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Flag } from "@opencode/core/flag"
import { Job } from "@opencode/core/job"
import { Location } from "@opencode/core/location"
import { Project } from "@opencode/core/project"
import { Session } from "@opencode/core/session"
import { SessionMessage } from "@opencode/core/session/message"
import { Tool } from "@opencode/core/tool"
import { CancelTool } from "@opencode/core/tool/plugin/cancel"
import { Event } from "@opencode/schema/job"
import { Money } from "@opencode/schema/money"
import { AbsolutePath } from "@opencode/schema/schema"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { DateTime, Deferred, Effect, Fiber, Layer, Ref, Stream } from "effect"
import { TestClock } from "effect/testing"
import { tempGlobalLayer } from "./fixture/global"
import { testEffect } from "./lib/effect"
import { executeTool, registerToolPlugin, toolNodeReplacements } from "./lib/tool"

const owner = Session.ID.make("ses_cancel_tool")
const treeChild = Session.ID.make("ses_cancel_tree_child")
const tree = {
  active: false,
  entered: Deferred.makeUnsafe<void>(),
  release: Deferred.makeUnsafe<void>(),
  waited: Deferred.makeUnsafe<void>(),
}
const treeChildInfo = Session.Info.make({
  id: treeChild,
  parentID: owner,
  projectID: Project.ID.global,
  cost: Money.USD.zero,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: DateTime.makeUnsafe(0), updated: DateTime.makeUnsafe(0) },
  location: Location.Ref.make({ directory: AbsolutePath.make("/project") }),
})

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
        get: (sessionID) =>
          sessionID === treeChild
            ? Effect.succeed(treeChildInfo)
            : Effect.fail(new Session.NotFoundError({ sessionID })),
        list: () => Effect.succeed({ data: [], cursor: {} }),
        active: Effect.sync(() => (tree.active ? new Set<Session.ID>([treeChild]) : new Set<Session.ID>())),
        inbox: () => Effect.succeed([]),
        interrupt: () =>
          Effect.sync(() => {
            tree.active = false
            Deferred.doneUnsafe(tree.entered, Effect.void)
          }).pipe(Effect.andThen(Deferred.await(tree.release)), Effect.as(true)),
        wait: () => Effect.sync(() => Deferred.doneUnsafe(tree.waited, Effect.void)),
        revert: {
          stage: () => Effect.die(new Error("unused session.revert.stage")),
          clear: () => Effect.die(new Error("unused session.revert.clear")),
          commit: () => Effect.die(new Error("unused session.revert.commit")),
        },
      }),
    ),
    Database.node.replace(Database.configured({ path: ":memory:" })),
    Global.node.replace(tempGlobalLayer),
    Flag.node.replace(flags),
  ]),
)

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
  ownerID = owner,
) =>
  jobs.start({
    id,
    type: "codemode",
    title: id,
    background: true,
    recovery: { kind: "codemode", sessionID: ownerID, jobID: id },
    run: input.run,
    ...(input.cancel === undefined ? {} : { cancel: input.cancel }),
  })

const untilGone = (jobs: Job.Interface, id: string) =>
  Effect.gen(function* () {
    for (let attempt = 0; attempt < 20; attempt++) {
      if ((yield* jobs.get(id)) === undefined) return
      yield* Effect.yieldNow
    }
    yield* Effect.die(new Error(`job ${id} did not leave the registry`))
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
        yield* bus.subscribe(Event.Updated).pipe(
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
        const followUp = yield* backgroundJob(jobs, "job_after_stopping", { run: Effect.never, cancel: Effect.void })
        expect(yield* executeTool(tools, call([followUp.id], "call-after-stopping"))).toMatchObject({
          output: `Cancelled ${followUp.id}.`,
        })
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
        const finalizerEntered = yield* Deferred.make<void>()
        const job = yield* backgroundJob(jobs, "job_stuck_finalizer", {
          run: Effect.scoped(
            Effect.acquireRelease(Effect.void, () =>
              Deferred.succeed(finalizerEntered, undefined).pipe(Effect.andThen(Deferred.await(release))),
            ).pipe(Effect.andThen(Effect.never)),
          ),
          cancel: Deferred.succeed(hooked, undefined),
        })

        const fiber = yield* executeTool(tools, call([job.id])).pipe(Effect.forkChild({ startImmediately: true }))
        yield* Deferred.await(hooked)
        yield* Deferred.await(finalizerEntered)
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

  it.effect("cancels a running reused id instead of its older finished row", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const tools = yield* Tool.Service
      const hookRuns = yield* Ref.make(0)
      const older = yield* backgroundJob(jobs, "job_shadowed", { run: Effect.succeed("done") })
      yield* jobs.wait({ id: older.id })
      yield* backgroundJob(jobs, "job_shadowed", {
        run: Effect.never,
        cancel: Ref.update(hookRuns, (count) => count + 1),
      })

      expect(yield* executeTool(tools, call([older.id]))).toMatchObject({
        status: "completed",
        output: `Cancelled ${older.id}.`,
      })
      expect(yield* Ref.get(hookRuns)).toBe(1)
      expect(yield* jobs.get(older.id)).toBeUndefined()
      if (older.notificationID) yield* jobs.completeBackground(older.notificationID)
    }),
  )

  it.effect("joins the newest stalled generation when a job id is reused", () =>
    Effect.gen(function* () {
      const releaseOne = yield* Deferred.make<void>()
      const releaseTwo = yield* Deferred.make<void>()
      yield* Effect.gen(function* () {
        const jobs = yield* Job.Service
        const tools = yield* Tool.Service
        const enteredOne = yield* Deferred.make<void>()
        const enteredTwo = yield* Deferred.make<void>()
        const old = yield* backgroundJob(jobs, "job_two_generations", {
          run: Effect.never,
          cancel: Deferred.succeed(enteredOne, undefined).pipe(Effect.andThen(Deferred.await(releaseOne))),
        })
        const stop = (entered: Deferred.Deferred<void>, id: string, callID: string) =>
          Effect.gen(function* () {
            const fiber = yield* executeTool(tools, call([id], callID)).pipe(
              Effect.forkChild({ startImmediately: true }),
            )
            yield* Deferred.await(entered)
            yield* TestClock.adjust("2 seconds")
            yield* Effect.yieldNow
            expect(fiber.pollUnsafe()).toBeDefined()
            return yield* Fiber.join(fiber)
          })
        expect(yield* stop(enteredOne, old.id, "call-generation-one")).toMatchObject({
          output: `Stopping ${old.id}. Cleanup is still running.`,
        })

        yield* backgroundJob(jobs, old.id, {
          run: Effect.never,
          cancel: Deferred.succeed(enteredTwo, undefined).pipe(Effect.andThen(Deferred.await(releaseTwo))),
        })
        expect(yield* stop(enteredTwo, old.id, "call-generation-two")).toMatchObject({
          output: `Stopping ${old.id}. Cleanup is still running.`,
        })

        const again = yield* executeTool(tools, call([old.id], "call-generation-again")).pipe(
          Effect.forkChild({ startImmediately: true }),
        )
        yield* Effect.yieldNow
        yield* TestClock.adjust("2 seconds")
        expect(again.pollUnsafe()).toBeDefined()
        expect(yield* Fiber.join(again)).toMatchObject({
          output: `Stopping ${old.id}. Cleanup is still running.`,
        })

        yield* Deferred.succeed(releaseOne, undefined)
        yield* Deferred.succeed(releaseTwo, undefined)
        yield* untilGone(jobs, old.id)
      }).pipe(
        Effect.ensuring(Deferred.succeed(releaseOne, undefined)),
        Effect.ensuring(Deferred.succeed(releaseTwo, undefined)),
      )
    }),
  )

  it.effect("keeps reporting stopping after the job leaves backgroundJobs", () =>
    Effect.gen(function* () {
      const release = yield* Deferred.make<void>()
      yield* Effect.gen(function* () {
        const jobs = yield* Job.Service
        const tools = yield* Tool.Service
        const entered = yield* Deferred.make<void>()
        const hookDone = yield* Deferred.make<void>()
        const hookRuns = yield* Ref.make(0)
        const job = yield* backgroundJob(jobs, "job_removed_from_listing", {
          run: Effect.never,
          cancel: Ref.update(hookRuns, (count) => count + 1).pipe(
            Effect.andThen(Deferred.succeed(entered, undefined)),
            Effect.andThen(Deferred.await(release)),
            Effect.ensuring(Deferred.succeed(hookDone, undefined)),
          ),
        })

        const first = yield* executeTool(tools, call([job.id])).pipe(Effect.forkChild({ startImmediately: true }))
        yield* Deferred.await(entered)
        yield* TestClock.adjust("2 seconds")
        yield* Effect.yieldNow
        expect(first.pollUnsafe()).toBeDefined()
        expect(yield* Fiber.join(first)).toMatchObject({
          output: `Stopping ${job.id}. Cleanup is still running.`,
        })

        yield* jobs.cancelSession(owner, { quiet: true })
        expect((yield* jobs.backgroundJobs).some((item) => item.id === job.id)).toBe(false)

        const again = yield* executeTool(tools, call([job.id], "call-after-removal")).pipe(
          Effect.forkChild({ startImmediately: true }),
        )
        yield* Effect.yieldNow
        yield* TestClock.adjust("2 seconds")
        expect(again.pollUnsafe()).toBeDefined()
        expect(yield* Fiber.join(again)).toMatchObject({
          output: `Stopping ${job.id}. Cleanup is still running.`,
        })
        expect(yield* Ref.get(hookRuns)).toBe(1)

        yield* Deferred.succeed(release, undefined)
        yield* Deferred.await(hookDone)
        yield* Effect.yieldNow
      }).pipe(Effect.ensuring(Deferred.succeed(release, undefined)))
    }),
  )

  it.effect("returns a fast cancel beside a stalled one in the same batch", () =>
    Effect.gen(function* () {
      const release = yield* Deferred.make<void>()
      yield* Effect.gen(function* () {
        const jobs = yield* Job.Service
        const tools = yield* Tool.Service
        const entered = yield* Deferred.make<void>()
        const stalled = yield* backgroundJob(jobs, "job_batch_stalled", {
          run: Effect.never,
          cancel: Deferred.succeed(entered, undefined).pipe(Effect.andThen(Deferred.await(release))),
        })
        const fast = yield* backgroundJob(jobs, "job_batch_fast", { run: Effect.never, cancel: Effect.void })
        const fiber = yield* executeTool(tools, call([stalled.id, fast.id])).pipe(
          Effect.forkChild({ startImmediately: true }),
        )
        yield* Deferred.await(entered)
        yield* TestClock.adjust("2 seconds")
        yield* Effect.yieldNow
        expect(fiber.pollUnsafe()).toBeDefined()
        expect(yield* Fiber.join(fiber)).toMatchObject({
          output: `Stopping ${stalled.id}. Cleanup is still running.\nCancelled ${fast.id}.`,
        })

        yield* Deferred.succeed(release, undefined)
        yield* untilGone(jobs, stalled.id)
        expect(yield* jobs.get(fast.id)).toBeUndefined()
      }).pipe(Effect.ensuring(Deferred.succeed(release, undefined)))
    }),
  )

  it.effect("does not cancel another session's job with the same id", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const tools = yield* Tool.Service
      const other = Session.ID.make("ses_cancel_other")
      const job = yield* backgroundJob(jobs, "job_other_owner", { run: Effect.never, cancel: Effect.void }, other)

      expect(yield* executeTool(tools, call([job.id]))).toMatchObject({
        status: "completed",
        output: `No running background work with id ${job.id}.`,
      })
      expect(yield* jobs.get(job.id)).toMatchObject({ status: "running" })
      yield* jobs.cancel(job.id, { quiet: true })
      yield* untilGone(jobs, job.id)
    }),
  )

  it.effect("stops a nested subagent tree under the same budget", () =>
    Effect.gen(function* () {
      tree.active = true
      tree.entered = Deferred.makeUnsafe<void>()
      tree.release = Deferred.makeUnsafe<void>()
      tree.waited = Deferred.makeUnsafe<void>()
      const tools = yield* Tool.Service
      const fiber = yield* executeTool(tools, call([treeChild])).pipe(Effect.forkChild({ startImmediately: true }))
      yield* Deferred.await(tree.entered)
      yield* TestClock.adjust("2 seconds")
      yield* Effect.yieldNow
      expect(fiber.pollUnsafe()).toBeDefined()
      expect(yield* Fiber.join(fiber)).toMatchObject({
        output: `Stopping ${treeChild}. Cleanup is still running.`,
      })

      yield* Deferred.succeed(tree.release, undefined)
      yield* Deferred.await(tree.waited)
      yield* Effect.yieldNow
      yield* TestClock.adjust("2 seconds")
      expect(yield* executeTool(tools, call([treeChild], "call-tree-finished"))).toMatchObject({
        output: `No running background work with id ${treeChild}.`,
      })
    }).pipe(Effect.ensuring(Deferred.succeed(tree.release, undefined))),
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
        yield* Deferred.await(secondEntered)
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
