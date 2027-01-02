import { describe, expect } from "bun:test"
import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Flag } from "@opencode/core/flag"
import { Form } from "@opencode/core/form"
import { Job } from "@opencode/core/job"
import { Location } from "@opencode/core/location"
import { Model } from "@opencode/core/model"
import { Permission } from "@opencode/core/permission"
import { SubagentHeartbeatPlugin } from "@opencode/core/plugin/subagent-heartbeat"
import { Project } from "@opencode/core/project"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionSchema } from "@opencode/core/session/schema"
import { SessionStore } from "@opencode/core/session/store"
import type { SessionStep } from "@opencode/plugin/effect/session"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { Deferred, Duration, Effect, Layer } from "effect"
import { TestClock } from "effect/testing"
import { drain } from "../lib/clock"
import { testEffect } from "../lib/effect"
import { host } from "./host"

const locA = Location.Ref.make({ directory: AbsolutePath.make("/work/a") })
const locB = Location.Ref.make({ directory: AbsolutePath.make("/work/b") })
const parent = SessionSchema.ID.make("ses_hb_parent")
const parentB = SessionSchema.ID.make("ses_hb_parent_b")
const child = SessionSchema.ID.make("ses_hb_child")
const grandchild = SessionSchema.ID.make("ses_hb_grandchild")
const parents = new Map<SessionSchema.ID, SessionSchema.ID>([
  [child, parent],
  [grandchild, child],
])
const model = Model.Ref.make({ providerID: Provider.ID.make("test"), id: Model.ID.make("test") })
const agent = Agent.ID.make("general")

const storeLayer = Layer.succeed(SessionStore.Service, {
  get: (id: SessionSchema.ID) =>
    Effect.succeed({
      id,
      parentID: parents.get(id),
      location: id === parentB ? locB : locA,
    } as unknown as SessionSchema.Info),
} as unknown as SessionStore.Interface)

const it = testEffect(
  AppNodeBuilder.build(
    LayerNode.group([SubagentHeartbeatPlugin.trackerNode, Job.node, Bus.node, Database.node, Global.node]),
    [SessionStore.node.replace(storeLayer)],
  ),
)

const waitFor = Effect.fnUntraced(function* (check: Effect.Effect<boolean>) {
  for (let i = 0; i < 200; i++) {
    if (yield* check) return
    yield* Effect.yieldNow
  }
  return yield* Effect.die(new Error("timed out waiting for expected heartbeat state"))
})

const waitForPhase = (jobs: Job.Interface, id: SessionSchema.ID, phase: string | undefined) =>
  waitFor(jobs.get(id).pipe(Effect.map((info) => info?.progress?.phase === phase)))

const register = (
  tracker: SubagentHeartbeatPlugin.TrackerInterface,
  token: symbol,
  enabled: boolean,
  options?: {
    location?: Location.Ref
    permissions?: Array<Pick<Permission.Request, "id" | "sessionID">>
    forms?: Array<Pick<Form.Info, "id" | "sessionID">>
  },
) =>
  tracker.setLocation(token, {
    location: options?.location ?? locA,
    enabled,
    permissions: () => Effect.succeed(options?.permissions ?? []),
    forms: () => Effect.succeed(options?.forms ?? []),
  })

const spawn = Effect.fnUntraced(function* (
  id: SessionSchema.ID,
  options?: { parentID?: SessionSchema.ID; description?: string; held?: boolean },
) {
  const jobs = yield* Job.Service
  const done = yield* Deferred.make<void>()
  yield* jobs.start({
    id,
    type: "subagent",
    title: options?.description ?? "work",
    background: true,
    held: options?.held,
    recovery: {
      kind: "subagent",
      parentSessionID: options?.parentID ?? parent,
      childSessionID: id,
      agent: "general",
      description: options?.description ?? "work",
    },
    run: Deferred.await(done).pipe(Effect.as("")),
  })
  return done
})

const startStep = (bus: Bus.Interface, sessionID: SessionSchema.ID, assistantMessageID = SessionMessage.ID.create()) =>
  bus.publish(SessionEvent.Step.Started, { sessionID, assistantMessageID, agent, model, started: 0 })

describe("SubagentHeartbeatPlugin", () => {
  it.effect("throttles routine notices at 2m age and 3m interval, and skips settling jobs", () =>
    Effect.gen(function* () {
      const bus = yield* Bus.Service
      const jobs = yield* Job.Service
      const tracker = yield* SubagentHeartbeatPlugin.Tracker
      yield* register(tracker, Symbol("a"), true)

      const done = yield* spawn(child, { description: "fix <tag> & test" })
      const msg = SessionMessage.ID.create()
      yield* startStep(bus, child, msg)
      yield* bus.publish(SessionEvent.Tool.Input.Started, { sessionID: child, assistantMessageID: msg, id: "c1", name: "shell" })
      yield* bus.publish(SessionEvent.Tool.Called, { sessionID: child, assistantMessageID: msg, id: "c1", input: {}, executed: false })
      yield* waitForPhase(jobs, child, "tool")
      expect((yield* jobs.get(child))?.progress).toEqual({ phase: "tool", message: "step 1 · shell" })

      yield* TestClock.adjust(Duration.millis(SubagentHeartbeatPlugin.MIN_AGE_MS - 1))
      expect(yield* tracker.notice(parent)).toBeUndefined()

      yield* TestClock.adjust(Duration.millis(1))
      const first = yield* tracker.notice(parent)
      expect(first).toContain("- ses_hb_child (general, 2m, step 1, shell): fix &lt;tag&gt; &amp; test")
      expect(first?.startsWith("<system-update>\n") && first.endsWith("\n</system-update>")).toBe(true)

      yield* TestClock.adjust(Duration.millis(SubagentHeartbeatPlugin.INTERVAL_MS - 1))
      expect(yield* tracker.notice(parent)).toBeUndefined()

      yield* TestClock.adjust(Duration.millis(1))
      expect(yield* tracker.notice(parent)).toContain("ses_hb_child (general, 5m, step 1, shell")

      yield* jobs.prepareSubagentReport(child)
      yield* TestClock.adjust(Duration.minutes(5))
      expect(yield* tracker.notice(parent)).toBeUndefined()
      yield* Deferred.succeed(done, undefined)
    }),
  )

  it.effect("reports quiet after 5m without events and stays active on streaming deltas", () =>
    Effect.gen(function* () {
      const bus = yield* Bus.Service
      const jobs = yield* Job.Service
      const tracker = yield* SubagentHeartbeatPlugin.Tracker
      yield* register(tracker, Symbol("a"), true)

      const done = yield* spawn(child)
      const msg = SessionMessage.ID.create()
      yield* startStep(bus, child, msg)
      yield* waitForPhase(jobs, child, "running")

      yield* TestClock.adjust(Duration.minutes(4))
      yield* bus.publish(SessionEvent.Reasoning.Delta, { sessionID: child, assistantMessageID: msg, ordinal: 0, delta: "..." })
      yield* drain
      yield* TestClock.adjust(Duration.minutes(2))
      expect(yield* tracker.notice(parent)).not.toContain("quiet")

      yield* TestClock.adjust(Duration.minutes(3))
      const quiet = yield* tracker.notice(parent)
      expect(quiet).toContain("quiet means no recent events, not failure")
      expect(quiet).toContain("quiet 5m")
      yield* Deferred.succeed(done, undefined)
    }),
  )

  it.effect("surfaces a live permission wait after 15s dwell and clears it once dropped without a reply", () =>
    Effect.gen(function* () {
      const bus = yield* Bus.Service
      const jobs = yield* Job.Service
      const tracker = yield* SubagentHeartbeatPlugin.Tracker
      const permissions: Array<Pick<Permission.Request, "id" | "sessionID">> = []
      yield* register(tracker, Symbol("a"), true, { permissions })

      const done = yield* spawn(child)
      const msg = SessionMessage.ID.create()
      yield* startStep(bus, child, msg)
      const id = Permission.ID.create()
      permissions.push({ id, sessionID: child })
      yield* bus.publish(Permission.Event.Asked, { id, sessionID: child, action: "shell", resources: ["*"] })
      yield* waitForPhase(jobs, child, "permission")

      yield* TestClock.adjust(Duration.millis(SubagentHeartbeatPlugin.BLOCKED_DWELL_MS - 1))
      expect(yield* tracker.notice(parent)).toBeUndefined()

      yield* TestClock.adjust(Duration.millis(1))
      expect(yield* tracker.notice(parent)).toContain("waiting on permission")

      // Still pending after a step boundary (e.g. backgrounded Code Mode script): remains blocked.
      yield* bus.publish(SessionEvent.Step.Failed, { sessionID: child, assistantMessageID: msg, error: { type: "aborted", message: "x" } })
      yield* TestClock.adjust(Duration.millis(SubagentHeartbeatPlugin.BLOCKED_DWELL_MS))
      expect(yield* tracker.notice(parent)).toBeUndefined()

      // Dropped by an interrupted Permission.assert (no permission.replied): clears on the next boundary.
      permissions.length = 0
      yield* bus.publish(SessionEvent.Step.Failed, { sessionID: child, assistantMessageID: msg, error: { type: "aborted", message: "x" } })
      yield* waitForPhase(jobs, child, "running")
      expect(yield* tracker.notice(parent)).toContain("thinking")
      yield* Deferred.succeed(done, undefined)
    }),
  )

  it.effect("reads prior descendant waits on a newly held job and ignores a just-cancelled form", () =>
    Effect.gen(function* () {
      const bus = yield* Bus.Service
      const jobs = yield* Job.Service
      const tracker = yield* SubagentHeartbeatPlugin.Tracker
      const formID = Form.ID.create()
      // Keep the form in the list during form.cancelled to match Form.cancel publishing before Cache.set.
      const forms = [{ id: formID, sessionID: grandchild }]
      yield* register(tracker, Symbol("a"), true, { forms })

      const done = yield* spawn(child, { held: true })
      yield* waitForPhase(jobs, child, "question")

      yield* bus.publish(Form.Event.Cancelled, { id: formID, sessionID: grandchild })
      yield* waitForPhase(jobs, child, "held")
      expect((yield* jobs.get(child))?.progress).toEqual({ phase: "held", message: "waiting on background work" })
      yield* Deferred.succeed(done, undefined)
    }),
  )

  it.effect("isolates Job.Progress per Location and clears it when disabled", () =>
    Effect.gen(function* () {
      const bus = yield* Bus.Service
      const jobs = yield* Job.Service
      const tracker = yield* SubagentHeartbeatPlugin.Tracker
      const tokenA = Symbol("a")
      yield* register(tracker, tokenA, true, { location: locA })
      yield* register(tracker, Symbol("b"), false, { location: locB })

      const childB = SessionSchema.ID.make("ses_hb_child_b")
      const doneA = yield* spawn(child)
      const doneB = yield* spawn(childB, { parentID: parentB })
      yield* startStep(bus, childB)
      yield* startStep(bus, child)
      yield* waitForPhase(jobs, child, "running")
      expect((yield* jobs.get(childB))?.progress).toBeUndefined()

      yield* register(tracker, tokenA, false, { location: locA })
      expect((yield* jobs.get(child))?.progress).toBeUndefined()

      yield* Deferred.succeed(doneA, undefined)
      yield* Deferred.succeed(doneB, undefined)
    }),
  )

  it.effect("gates hidden experimental.step notices on subagent_heartbeat", () =>
    Effect.gen(function* () {
      const done = yield* spawn(child)
      yield* TestClock.adjust(Duration.millis(SubagentHeartbeatPlugin.MIN_AGE_MS))

      const locInfo = new Location.Info({
        directory: locA.directory,
        project: { id: Project.ID.global, directory: locA.directory, canonical: locA.directory },
      })
      const emptyPerm = Layer.succeed(Permission.Service, { list: () => Effect.succeed([]) } as unknown as Permission.Interface)
      const emptyForm = Layer.succeed(Form.Service, { list: () => Effect.succeed([]) } as unknown as Form.Interface)
      const runHook = (channel: "latest" | "dev") =>
        Effect.scoped(
          Effect.gen(function* () {
            const hooks: Array<(event: SessionStep) => Effect.Effect<void>> = []
            yield* SubagentHeartbeatPlugin.Plugin.effect(
              host({
                session: {
                  hook: ((name: string, fn: (event: SessionStep) => Effect.Effect<void>) =>
                    Effect.sync(() => {
                      if (name === "experimental.step") hooks.push(fn)
                    })) as never,
                },
              }),
            )
            const event: SessionStep = { sessionID: parent, first: true, messages: [] }
            yield* Effect.forEach(hooks, (fn) => fn(event))
            return event.messages
          }).pipe(
            Effect.provide(Layer.mergeAll(Flag.testLayer([], { app: { channel } }), Layer.succeed(Location.Service, locInfo), emptyPerm, emptyForm)),
          ),
        )

      expect(yield* runHook("latest")).toEqual([])
      const messages = yield* runHook("dev")
      expect(messages).toHaveLength(1)
      expect(messages[0]?.description).toBeUndefined()
      expect(messages[0]?.metadata).toEqual({ source: SubagentHeartbeatPlugin.SOURCE })
      yield* Deferred.succeed(done, undefined)
    }),
  )
})
