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
const treeGrandchild = Session.ID.make("ses_cancel_tree_grandchild")
const tree = {
  active: false,
  interrupts: 0,
  entered: Deferred.makeUnsafe<void>(),
  grandchildEntered: Deferred.makeUnsafe<void>(),
  grandchildWaited: Deferred.makeUnsafe<void>(),
  release: Deferred.makeUnsafe<void>(),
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
const treeGrandchildInfo = Session.Info.make({
  id: treeGrandchild,
  parentID: treeChild,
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
        get: (sessionID) => {
          if (sessionID === treeChild) return Effect.succeed(treeChildInfo)
          if (sessionID === treeGrandchild) return Effect.succeed(treeGrandchildInfo)
          return Effect.fail(new Session.NotFoundError({ sessionID }))
        },
        list: (input) =>
          Effect.succeed({ data: input?.parentID === treeChild ? [treeGrandchildInfo] : [], cursor: {} }),
        active: Effect.sync(() =>
          tree.active ? new Set<Session.ID>([treeChild, treeGrandchild]) : new Set<Session.ID>(),
        ),
        inbox: () => Effect.succeed([]),
        interrupt: (sessionID) =>
          Effect.sync(() => {
            tree.interrupts += 1
            if (sessionID === treeGrandchild) {
              Deferred.doneUnsafe(tree.grandchildEntered, Effect.void)
              return
            }
            tree.active = false
            Deferred.doneUnsafe(tree.entered, Effect.void)
          }).pipe(Effect.andThen(Deferred.await(tree.release)), Effect.as(true)),
        wait: (sessionID) =>
          Effect.sync(() => {
            if (sessionID === treeGrandchild) Deferred.doneUnsafe(tree.grandchildWaited, Effect.void)
          }),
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

const cancelTool = (tools: Tool.Interface, ids: ReadonlyArray<string>, callID = "call-cancel") =>
  executeTool(tools, call(ids, callID))

const withRelease = <A, E, R>(release: Deferred.Deferred<void>, effect: Effect.Effect<A, E, R>) =>
  effect.pipe(Effect.ensuring(Deferred.succeed(release, undefined)))

const stall = (entered: Deferred.Deferred<void>, release: Deferred.Deferred<void>) =>
  Deferred.succeed(entered, undefined).pipe(Effect.andThen(Deferred.await(release)))

const pastBudget = Effect.gen(function* () {
  yield* Effect.yieldNow
  yield* TestClock.adjust("2 seconds")
  yield* Effect.yieldNow
})

const stopAfterBudget = (
  tools: Tool.Interface,
  ids: ReadonlyArray<string>,
  entered: Deferred.Deferred<void>,
  callID = "call-cancel",
) =>
  Effect.gen(function* () {
    const fiber = yield* cancelTool(tools, ids, callID).pipe(Effect.forkChild({ startImmediately: true }))
    yield* Deferred.await(entered)
    yield* pastBudget
    expect(fiber.pollUnsafe()).toBeDefined()
    return yield* Fiber.join(fiber)
  })

describe("cancel tool stopping", () => {
  it.effect("returns Stopping after the shared budget when a cancel hook stalls, and joins a repeated cancel", () => {
    const release = Deferred.makeUnsafe<void>()
    return withRelease(
      release,
      Effect.gen(function* () {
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
          cancel: Ref.update(hookRuns, (count) => count + 1).pipe(Effect.andThen(stall(entered, release))),
        })

        expect(yield* stopAfterBudget(tools, [job.id], entered)).toMatchObject({
          status: "completed",
          output: `Stopping ${job.id}. Cleanup is still running.`,
        })
        expect(yield* Ref.get(hookRuns)).toBe(1)
        expect(yield* Deferred.isDone(release)).toBe(false)
        const followUp = yield* backgroundJob(jobs, "job_after_stopping", { run: Effect.never, cancel: Effect.void })
        expect(yield* cancelTool(tools, [followUp.id], "call-after-stopping")).toMatchObject({
          output: `Cancelled ${followUp.id}.`,
        })
        expect(yield* jobs.get(followUp.id)).toBeUndefined()
        expect(yield* jobs.pendingBackground).toEqual([])
        expect(yield* Deferred.isDone(release)).toBe(false)

        yield* jobs.cancelSession(owner, { quiet: true })
        expect((yield* jobs.backgroundJobs).some((item) => item.id === job.id)).toBe(false)

        expect(yield* stopAfterBudget(tools, [job.id], entered, "call-cancel-again")).toMatchObject({
          status: "completed",
          output: `Stopping ${job.id}. Cleanup is still running.`,
        })
        expect(yield* Ref.get(hookRuns)).toBe(1)

        yield* Deferred.succeed(release, undefined)
        yield* untilGone(jobs, job.id)
        yield* Effect.yieldNow
        expect(yield* Ref.get(cancelledEvents)).toBe(1)
        expect(yield* jobs.pendingBackground).toEqual([])
      }),
    )
  })

  it.effect("returns Stopping when a committed cancel is held by a scope finalizer", () => {
    const release = Deferred.makeUnsafe<void>()
    return withRelease(
      release,
      Effect.gen(function* () {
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

        const fiber = yield* cancelTool(tools, [job.id]).pipe(Effect.forkChild({ startImmediately: true }))
        yield* Deferred.await(hooked)
        yield* Deferred.await(finalizerEntered)
        yield* pastBudget
        expect(fiber.pollUnsafe()).toBeDefined()
        expect(yield* Fiber.join(fiber)).toMatchObject({
          status: "completed",
          output: `Stopping ${job.id}. Cleanup is still running.`,
        })

        yield* Deferred.succeed(release, undefined)
        yield* untilGone(jobs, job.id)
      }),
    )
  })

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

      expect(yield* cancelTool(tools, [job.id])).toMatchObject({
        status: "completed",
        output: `${job.id} had already finished.`,
      })
      expect(yield* Ref.get(hookRuns)).toBe(0)
    }),
  )

  it.effect("does not let a late cleanup touch a reused job id", () => {
    const release = Deferred.makeUnsafe<void>()
    return withRelease(
      release,
      Effect.gen(function* () {
        const jobs = yield* Job.Service
        const tools = yield* Tool.Service
        const oldHook = yield* Deferred.make<void>()
        const oldRunStopped = yield* Deferred.make<void>()
        const old = yield* backgroundJob(jobs, "job_reused_cleanup", {
          run: Effect.never.pipe(Effect.onInterrupt(() => Deferred.succeed(oldRunStopped, undefined))),
          cancel: stall(oldHook, release),
        })
        expect(yield* stopAfterBudget(tools, [old.id], oldHook)).toMatchObject({
          status: "completed",
          output: `Stopping ${old.id}. Cleanup is still running.`,
        })

        const replacement = yield* backgroundJob(jobs, old.id, { run: Effect.never, cancel: Effect.void })
        expect(yield* jobs.get(old.id)).toMatchObject({ status: "running", started_at: replacement.started_at })

        yield* Deferred.succeed(release, undefined)
        yield* Deferred.await(oldRunStopped)
        yield* Effect.yieldNow
        expect(yield* jobs.get(old.id)).toMatchObject({ status: "running", started_at: replacement.started_at })

        expect(yield* cancelTool(tools, [old.id], "call-reused")).toMatchObject({
          status: "completed",
          output: `Cancelled ${old.id}.`,
        })
        expect(yield* jobs.get(old.id)).toBeUndefined()
      }),
    )
  })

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

      expect(yield* cancelTool(tools, [older.id])).toMatchObject({
        status: "completed",
        output: `Cancelled ${older.id}.`,
      })
      expect(yield* Ref.get(hookRuns)).toBe(1)
      expect(yield* jobs.get(older.id)).toBeUndefined()
      if (older.notificationID) yield* jobs.completeBackground(older.notificationID)
    }),
  )

  it.effect("reports a reused job that finished instead of joining an older stalled cleanup", () => {
    const release = Deferred.makeUnsafe<void>()
    return withRelease(
      release,
      Effect.gen(function* () {
        const jobs = yield* Job.Service
        const tools = yield* Tool.Service
        const entered = yield* Deferred.make<void>()
        const hookDone = yield* Deferred.make<void>()
        const old = yield* backgroundJob(jobs, "job_reused_finished", {
          run: Effect.never,
          cancel: stall(entered, release).pipe(Effect.ensuring(Deferred.succeed(hookDone, undefined))),
        })
        expect(yield* stopAfterBudget(tools, [old.id], entered)).toMatchObject({
          output: `Stopping ${old.id}. Cleanup is still running.`,
        })

        const replacement = yield* backgroundJob(jobs, old.id, { run: Effect.succeed("done") })
        yield* jobs.wait({ id: old.id })
        expect(yield* jobs.get(old.id)).toMatchObject({ status: "completed", started_at: replacement.started_at })

        expect(yield* stopAfterBudget(tools, [old.id], entered, "call-reused-finished")).toMatchObject({
          output: `${old.id} had already finished.`,
        })

        yield* Deferred.succeed(release, undefined)
        yield* Deferred.await(hookDone)
        yield* Effect.yieldNow
      }),
    )
  })

  it.effect("joins the newest stalled generation when a job id is reused", () => {
    const releaseOne = Deferred.makeUnsafe<void>()
    const releaseTwo = Deferred.makeUnsafe<void>()
    return withRelease(
      releaseOne,
      withRelease(
        releaseTwo,
        Effect.gen(function* () {
          const jobs = yield* Job.Service
          const tools = yield* Tool.Service
          const enteredOne = yield* Deferred.make<void>()
          const enteredTwo = yield* Deferred.make<void>()
          const oneDone = yield* Deferred.make<void>()
          const old = yield* backgroundJob(jobs, "job_two_generations", {
            run: Effect.never,
            cancel: stall(enteredOne, releaseOne).pipe(Effect.ensuring(Deferred.succeed(oneDone, undefined))),
          })
          expect(yield* stopAfterBudget(tools, [old.id], enteredOne, "call-generation-one")).toMatchObject({
            output: `Stopping ${old.id}. Cleanup is still running.`,
          })

          yield* backgroundJob(jobs, old.id, { run: Effect.never, cancel: stall(enteredTwo, releaseTwo) })
          expect(yield* stopAfterBudget(tools, [old.id], enteredTwo, "call-generation-two")).toMatchObject({
            output: `Stopping ${old.id}. Cleanup is still running.`,
          })

          // Gen 1's hook has finished by the repeated call, so only joining gen 2 can still report Stopping.
          yield* Deferred.succeed(releaseOne, undefined)
          yield* Deferred.await(oneDone)
          expect(yield* stopAfterBudget(tools, [old.id], enteredTwo, "call-generation-again")).toMatchObject({
            output: `Stopping ${old.id}. Cleanup is still running.`,
          })

          yield* Deferred.succeed(releaseTwo, undefined)
          yield* untilGone(jobs, old.id)
        }),
      ),
    )
  })

  it.effect("uses one shared budget for a batch and reports the member that settled", () => {
    const release = Deferred.makeUnsafe<void>()
    return withRelease(
      release,
      Effect.gen(function* () {
        const jobs = yield* Job.Service
        const tools = yield* Tool.Service
        const firstEntered = yield* Deferred.make<void>()
        const secondEntered = yield* Deferred.make<void>()
        const fastEntered = yield* Deferred.make<void>()
        const fastRelease = yield* Deferred.make<void>()
        const stalls: string[] = []
        const start = (id: string, entered: Deferred.Deferred<void>, release: Deferred.Deferred<void>) =>
          backgroundJob(jobs, id, {
            run: Effect.never,
            cancel: Effect.sync(() => void stalls.push(id)).pipe(Effect.andThen(stall(entered, release))),
          })
        const first = yield* start("job_budget_one", firstEntered, release)
        const fast = yield* start("job_batch_fast", fastEntered, fastRelease)
        const second = yield* start("job_budget_two", secondEntered, release)
        const fiber = yield* cancelTool(tools, [first.id, fast.id, second.id]).pipe(
          Effect.forkChild({ startImmediately: true }),
        )
        yield* Deferred.await(firstEntered)
        yield* Deferred.await(secondEntered)
        yield* Deferred.await(fastEntered)
        yield* Deferred.succeed(fastRelease, undefined)
        yield* Effect.yieldNow
        expect(fiber.pollUnsafe()).toBeUndefined()
        yield* pastBudget
        expect(fiber.pollUnsafe()).toBeDefined()
        expect(yield* Fiber.join(fiber)).toMatchObject({
          status: "completed",
          output: `Stopping ${first.id}. Cleanup is still running.\nCancelled ${fast.id}.\nStopping ${second.id}. Cleanup is still running.`,
        })
        yield* Deferred.succeed(release, undefined)
        yield* untilGone(jobs, first.id)
        yield* untilGone(jobs, second.id)
        expect(yield* jobs.get(fast.id)).toBeUndefined()
        expect(stalls.sort()).toEqual([fast.id, first.id, second.id])
      }),
    )
  })

  it.effect("does not cancel another session's job with the same id", () =>
    Effect.gen(function* () {
      const jobs = yield* Job.Service
      const tools = yield* Tool.Service
      const other = Session.ID.make("ses_cancel_other")
      const job = yield* backgroundJob(jobs, "job_other_owner", { run: Effect.never, cancel: Effect.void }, other)

      expect(yield* cancelTool(tools, [job.id])).toMatchObject({
        status: "completed",
        output: `No running background work with id ${job.id}.`,
      })
      expect(yield* jobs.get(job.id)).toMatchObject({ status: "running" })
      yield* jobs.cancel(job.id, { quiet: true })
      yield* untilGone(jobs, job.id)
    }),
  )

  it.effect("stops a nested subagent tree under the same budget and joins a repeated stop", () => {
    tree.active = true
    tree.interrupts = 0
    tree.entered = Deferred.makeUnsafe<void>()
    tree.grandchildEntered = Deferred.makeUnsafe<void>()
    tree.grandchildWaited = Deferred.makeUnsafe<void>()
    tree.release = Deferred.makeUnsafe<void>()
    return withRelease(
      tree.release,
      Effect.gen(function* () {
        const tools = yield* Tool.Service
        expect(yield* stopAfterBudget(tools, [treeChild], tree.entered)).toMatchObject({
          output: `Stopping ${treeChild}. Cleanup is still running.`,
        })
        expect(yield* stopAfterBudget(tools, [treeChild], tree.entered, "call-tree-again")).toMatchObject({
          output: `Stopping ${treeChild}. Cleanup is still running.`,
        })
        expect(tree.interrupts).toBe(1)

        yield* Deferred.succeed(tree.release, undefined)
        yield* Deferred.await(tree.grandchildEntered)
        yield* Deferred.await(tree.grandchildWaited)
        yield* Effect.yieldNow
        expect(tree.interrupts).toBe(2)
        expect(yield* cancelTool(tools, [treeChild], "call-tree-finished")).toMatchObject({
          output: `No running background work with id ${treeChild}.`,
        })
      }).pipe(
        Effect.ensuring(
          Effect.sync(() => {
            tree.active = false
          }),
        ),
      ),
    )
  })
})
