import { describe, expect } from "bun:test"
import { eq } from "drizzle-orm"
import { Deferred, Effect, Fiber, Layer, Stream } from "effect"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { sqliteLayer } from "@opencode/core/database/sqlite.workerd"
import { Environment } from "@opencode/core/environment/index"
import { Environments } from "@opencode/core/environments"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Machines } from "@opencode/core/machine/machines"
import { Project } from "@opencode/core/project"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionAsset } from "@opencode/core/session/asset"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionExecution } from "@opencode/core/session/execution"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionProjector } from "@opencode/core/session/projector"
import { SessionStore } from "@opencode/core/session/store"
import { SessionMessageTable, SessionTable } from "@opencode/core/session/sql"
import { Workspace } from "@opencode/core/workspace"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { makeDurableObjectStorage } from "./fixture/durable-object-storage"
import { promptLocationNode } from "./fixture/prompt-location"
import { globalProjectNode } from "./lib/project"
import { advance } from "./lib/clock"
import { testEffect } from "./lib/effect"

// Sandboxes whose files a test can make slow, failing or cold, each its own memory disk.
const sandboxes = new Map<string, Environment.Interface>()
const cold = new Set<string>()
const failing = new Set<string>()
const gates = new Map<string, Deferred.Deferred<void>>()
const sandbox = (id: string) => {
  const environment = Environment.make(Environment.ID.make(id), Environment.makeMemoryDriver())
  const files = environment.files
  const wrapped: Environment.Interface = {
    ...environment,
    files: {
      ...files,
      stat: (file) =>
        Effect.gen(function* () {
          const gate = gates.get(id)
          if (gate) yield* Deferred.await(gate)
          if (failing.has(id)) return yield* new Environment.Failed({ path: file, cause: "offline", transient: true })
          return yield* files.stat(file)
        }),
    },
  }
  sandboxes.set(id, wrapped)
  return wrapped
}

const environments = Environments.Service.of({
  get: (id) => Effect.succeed(sandboxes.get(id)!),
  lookup: (id) => Effect.fail(new Machines.NotFound({ machine: id })),
  has: (id) => Effect.succeed(sandboxes.has(id)),
  availability: (id) => Effect.succeed(cold.has(id) ? { _tag: "Cold" } : { _tag: "Ready" }),
})

// Durable Object SQLite, which rejects a statement that binds more than 100 parameters.
const it = testEffect(
  AppNodeBuilder.build(
    LayerNode.group([
      Database.node,
      Bus.node,
      SessionProjector.node,
      SessionStore.node,
      Session.node,
      SessionAsset.node,
    ]),
    [
      Bus.node.replace(Bus.configured({ persist: true })),
      Project.node.replace(globalProjectNode),
      LocationServiceMap.node.replace(promptLocationNode),
      SessionExecution.node.replace(SessionExecution.noopLayer),
      Environments.node.replace(Layer.succeed(Environments.Service, environments)),
      Database.node.replace(
        Database.configuredClient(Layer.suspend(() => sqliteLayer({ storage: makeDurableObjectStorage() }))),
      ),
    ],
  ),
)

const directory = "/p"
const reply = (text: string) =>
  JSON.stringify({
    time: { created: 110, completed: 120 },
    agent: "build",
    model: { providerID: "test", id: "test" },
    content: [{ type: "text", text }],
    finish: "stop",
  })

/** A session in its own sandbox, whose one reply names `clip.mp4`, and a list of it, which follows its events. */
const seed = (id: string, data = reply("Rendered `clip.mp4`"), type: "user" | "assistant" = "assistant") =>
  Effect.gen(function* () {
    const sessions = yield* Session.Service
    const db = (yield* Database.Service).db
    const environment = sandbox(id)
    const session = yield* sessions.create({ location: Location.Ref.make({ directory: AbsolutePath.make(directory) }) })
    yield* db
      .update(SessionTable)
      .set({ workspace_id: Workspace.ID.make(id) })
      .where(eq(SessionTable.id, session.id))
      .run()
    yield* db
      .insert(SessionMessageTable)
      .values({
        id: SessionMessage.ID.make(`msg_${id}`),
        session_id: session.id,
        type,
        seq: 100,
        time_created: 100,
        time_updated: 100,
        data: JSON.parse(data),
      })
      .run()
    return { session, environment }
  })

const listed = (session: Session.Info) =>
  Effect.gen(function* () {
    const assets = yield* SessionAsset.Service
    return (yield* assets.list(session, { limit: 1000 })).data.map((asset) => asset.key)
  })

const write = (environment: Environment.Interface, file: string) =>
  environment.files.mkdir(directory).pipe(Effect.andThen(environment.files.write(file, Uint8Array.of(1))))

/** Every asset event from now on, as `type id`. */
const record = Effect.gen(function* () {
  const bus = yield* Bus.Service
  const events: string[] = []
  yield* bus.subscribe().pipe(
    Stream.runForEach((event) =>
      Effect.sync(() => {
        if (event.type === "session.asset.added" || event.type === "session.asset.updated")
          events.push(`${event.type} ${(event.data as { asset: { id: string } }).asset.id}`)
        if (event.type === "session.asset.removed")
          events.push(`${event.type} ${(event.data as { assetID: string }).assetID}`)
      }),
    ),
    Effect.forkScoped({ startImmediately: true }),
  )
  yield* Effect.yieldNow
  return events
})

const until = (done: () => boolean) =>
  Effect.gen(function* () {
    const deadline = Date.now() + 5_000
    while (!done() && Date.now() < deadline) yield* Effect.sleep("10 millis")
  })

const settled = (sessionID: Session.ID) =>
  Bus.Service.use((bus) => bus.publish(SessionEvent.Execution.Succeeded, { sessionID }))

describe("SessionAsset", () => {
  it.live("indexes one session's events while another's environment doesn't answer", () =>
    Effect.gen(function* () {
      const events = yield* record
      const slow = yield* seed("wrk_slow")
      const fast = yield* seed("wrk_fast")
      yield* write(slow.environment, "/p/clip.mp4")
      expect(yield* listed(slow.session)).toEqual(["file:wrk_slow:/p/clip.mp4"])
      expect(yield* listed(fast.session)).toEqual([])

      const gate = yield* Deferred.make<void>()
      gates.set("wrk_slow", gate)
      yield* write(fast.environment, "/p/clip.mp4")
      yield* settled(slow.session.id)
      yield* settled(fast.session.id)
      yield* until(() => events.includes("session.asset.added msg_wrk_fast:text:0:0"))
      expect(events).toContain("session.asset.added msg_wrk_fast:text:0:0")
      gates.delete("wrk_slow")
      yield* Deferred.succeed(gate, undefined)
    }),
  )

  it.effect("gives up on a file check that doesn't answer in time", () =>
    Effect.gen(function* () {
      const hung = yield* seed("wrk_hung")
      yield* write(hung.environment, "/p/clip.mp4")
      gates.set("wrk_hung", yield* Deferred.make<void>())
      const list = yield* listed(hung.session).pipe(Effect.forkChild({ startImmediately: true }))
      yield* advance(() => list.pollUnsafe() !== undefined)
      // Not checked, so a mention with no bytes waits.
      expect(yield* Fiber.join(list)).toEqual([])
    }),
  )

  it.live("keeps a file's row while its environment fails, and checks it again once it answers", () =>
    Effect.gen(function* () {
      const events = yield* record
      const flaky = yield* seed("wrk_flaky")
      yield* write(flaky.environment, "/p/clip.mp4")
      expect(yield* listed(flaky.session)).toEqual(["file:wrk_flaky:/p/clip.mp4"])

      failing.add("wrk_flaky")
      yield* settled(flaky.session.id)
      // A list waits for the session's writer, so the event is handled by then.
      expect(yield* listed(flaky.session)).toEqual(["file:wrk_flaky:/p/clip.mp4"])
      expect(events.filter((event) => event.startsWith("session.asset.removed"))).toEqual([])

      // It answers again, and the file is gone: nothing happened in the session, yet the next list checks.
      failing.delete("wrk_flaky")
      yield* flaky.environment.files.remove("/p/clip.mp4")
      expect(yield* listed(flaky.session)).toEqual([])
      expect(events).toContain("session.asset.removed msg_wrk_flaky:text:0:0")
    }),
  )

  it.live("follows a session listed while its environment is cold, and checks its files once it is ready", () =>
    Effect.gen(function* () {
      const events = yield* record
      cold.add("wrk_cold")
      const sleeping = yield* seed("wrk_cold")
      yield* write(sleeping.environment, "/p/clip.mp4")
      expect(yield* listed(sleeping.session)).toEqual([])

      cold.delete("wrk_cold")
      // An event that names no message is enough.
      yield* Bus.Service.use((bus) =>
        bus.publish(SessionEvent.Renamed, { sessionID: sleeping.session.id, title: "Awake" }),
      )
      yield* until(() => events.includes("session.asset.added msg_wrk_cold:text:0:0"))
      expect(events).toContain("session.asset.added msg_wrk_cold:text:0:0")
    }),
  )

  it.live("tells clients of no row a staged revert hides when it first indexes a session", () =>
    Effect.gen(function* () {
      const events = yield* record
      const db = (yield* Database.Service).db
      const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
      const user = (data: string) =>
        JSON.stringify({
          text: "Look",
          files: [{ data, mime: "image/png", source: { type: "inline" } }],
          time: { created: 100 },
        })
      const reverted = yield* seed("wrk_reverted", user(png), "user")
      yield* db
        .insert(SessionMessageTable)
        .values({
          id: SessionMessage.ID.make("msg_later"),
          session_id: reverted.session.id,
          type: "user",
          seq: 101,
          time_created: 100,
          time_updated: 100,
          data: JSON.parse(user(Buffer.from("other").toString("base64"))),
        })
        .run()
      yield* db
        .update(SessionTable)
        .set({ revert: { messageID: SessionMessage.ID.make("msg_later") } })
        .where(eq(SessionTable.id, reverted.session.id))
        .run()
      const sessions = yield* Session.Service
      const assets = yield* SessionAsset.Service
      const shown = yield* assets.list(yield* sessions.get(reverted.session.id))
      expect(shown.data.map((asset) => asset.id)).toEqual(["msg_wrk_reverted:file:0"])
      // Events reach subscribers in order, so a later session's first list marks the end of this one's.
      const marker = yield* seed("wrk_marker", user(png), "user")
      yield* listed(marker.session)
      yield* until(() => events.includes("session.asset.added msg_wrk_marker:file:0"))
      expect(events.filter((event) => !event.includes("wrk_marker"))).toEqual([
        "session.asset.added msg_wrk_reverted:file:0",
      ])
    }),
  )

  it.live("looks up the blobs of more media than one statement may bind", () =>
    Effect.gen(function* () {
      const files = Array.from({ length: 120 }, (_, index) => ({
        data: Buffer.from(`image ${index}`).toString("base64"),
        mime: "image/png",
        source: { type: "inline" },
      }))
      const many = yield* seed("wrk_many", JSON.stringify({ text: "Look", files, time: { created: 100 } }), "user")
      expect(yield* listed(many.session)).toHaveLength(120)
    }),
  )
})
