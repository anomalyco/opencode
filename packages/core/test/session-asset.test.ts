import { describe, expect } from "bun:test"
import path from "node:path"
import { eq } from "drizzle-orm"
import { Deferred, Effect, Fiber, Layer, Queue, Stream } from "effect"
import { TestClock } from "effect/testing"
import { Event } from "@opencode/schema/session-asset"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { BlobStore } from "@opencode/core/blob-store"
import { BlobV2Table } from "@opencode/core/blob-store/sql"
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
import { BlobRefTable, SessionMessageTable, SessionPartTable, SessionTable } from "@opencode/core/session/sql"
import { Workspace } from "@opencode/core/workspace"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { makeDurableObjectStorage } from "./fixture/durable-object-storage"
import { promptLocationNode } from "./fixture/prompt-location"
import { globalProjectNode } from "./lib/project"
import { advance, drain } from "./lib/clock"
import { testEffect } from "./lib/effect"

// Sandboxes whose files a test can make slow, failing or cold, each its own memory disk. `refused` and `offline` hold
// `<id>:<path>`: a path the sandbox refuses, as one it may not read, or one it can't check while its link is down.
const sandboxes = new Map<string, Environment.Interface>()
const cold = new Set<string>()
const failing = new Set<string>()
const refused = new Set<string>()
const offline = new Set<string>()
const gates = new Map<string, Effect.Effect<void>>()
/** Every path checked, as `<id>:<path>`. */
const checks: string[] = []
const blockCheck = Effect.fnUntraced(function* (id: string) {
  const entered = yield* Deferred.make<void>()
  const resume = yield* Deferred.make<void>()
  gates.set(id, Deferred.succeed(entered, undefined).pipe(Effect.andThen(Deferred.await(resume))))
  return {
    entered: Deferred.await(entered).pipe(Effect.timeout("5 seconds")),
    resume: Deferred.succeed(resume, undefined),
  }
})

const sandbox = (id: string) => {
  const environment = Environment.make(Environment.ID.make(id), Environment.makeMemoryDriver())
  const files = environment.files
  const wrapped: Environment.Interface = {
    ...environment,
    home: Effect.succeed("/home/me"),
    files: {
      ...files,
      stat: (file) =>
        Effect.gen(function* () {
          const gate = gates.get(id)
          if (gate) yield* gate
          checks.push(`${id}:${file}`)
          if (failing.has(id) || offline.has(`${id}:${file}`))
            return yield* new Environment.Failed({ path: file, cause: "offline", transient: true })
          if (refused.has(`${id}:${file}`)) return yield* new Environment.Failed({ path: file, cause: "EACCES" })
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
  environment.files
    .mkdir(path.posix.dirname(file))
    .pipe(Effect.andThen(environment.files.write(file, Uint8Array.of(1))))

const insert = (
  sessionID: Session.ID,
  id: string,
  seq: number,
  data: string,
  type: "user" | "assistant" = "assistant",
) =>
  Database.Service.use((database) =>
    database.db
      .insert(SessionMessageTable)
      .values({
        id: SessionMessage.ID.make(id),
        session_id: sessionID,
        type,
        seq,
        time_created: 100,
        time_updated: 100,
        data: JSON.parse(data),
      })
      .run(),
  )

const rename = (sessionID: Session.ID) =>
  Bus.Service.use((bus) => bus.publish(SessionEvent.Renamed, { sessionID, title: "Renamed" }))

const user = (data: string) =>
  JSON.stringify({
    text: "Look",
    files: [{ data, mime: "image/png", source: { type: "inline" } }],
    time: { created: 100 },
  })
const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="

/** Every asset event from now on, as `type id`. Keep early arrivals for the next wait. */
const record = Effect.gen(function* () {
  const bus = yield* Bus.Service
  const events: string[] = []
  const received = yield* Queue.unbounded<string>()
  yield* bus.subscribe([Event.Added, Event.Updated, Event.Removed]).pipe(
    Stream.runForEach((event) =>
      Effect.sync(() => {
        const id = event.type === "session.asset.removed" ? event.data.assetID : event.data.asset.id
        const item = `${event.type} ${id}`
        events.push(item)
        Queue.offerUnsafe(received, item)
      }),
    ),
    Effect.forkScoped({ startImmediately: true }),
  )
  yield* Effect.yieldNow
  const wait = (expected: string) =>
    Queue.take(received).pipe(
      Effect.repeat({ until: (item) => item === expected }),
      Effect.timeoutOrElse({
        duration: "5 seconds",
        orElse: () => Effect.die(new Error(`Missing ${expected}; got ${events.join(", ")}`)),
      }),
    )
  return { events, wait }
})

const settled = (sessionID: Session.ID) =>
  Bus.Service.use((bus) => bus.publish(SessionEvent.Execution.Succeeded, { sessionID }))

describe("SessionAsset", () => {
  it.live("indexes one session's events while another's environment doesn't answer", () =>
    Effect.gen(function* () {
      const { events, wait } = yield* record
      const slow = yield* seed("wrk_slow")
      const fast = yield* seed("wrk_fast")
      yield* write(slow.environment, "/p/clip.mp4")
      expect(yield* listed(slow.session)).toEqual(["file:wrk_slow:/p/clip.mp4"])
      expect(yield* listed(fast.session)).toEqual([])

      const gate = yield* Deferred.make<void>()
      gates.set("wrk_slow", Deferred.await(gate))
      yield* write(fast.environment, "/p/clip.mp4")
      yield* settled(slow.session.id)
      yield* settled(fast.session.id)
      yield* wait("session.asset.added msg_wrk_fast:text:0:0")
      expect(events).toContain("session.asset.added msg_wrk_fast:text:0:0")
      gates.delete("wrk_slow")
      yield* Deferred.succeed(gate, undefined)
    }),
  )

  it.live("a list applies queued events without probing unrelated files, but rebuilds across a gap", () =>
    Effect.gen(function* () {
      const { session, environment } = yield* seed("wrk_queue")
      yield* write(environment, "/p/clip.mp4")
      yield* insert(session.id, "msg_tail", 101, reply("See `tail.png`"))
      expect(yield* listed(session)).toEqual(["file:wrk_queue:/p/clip.mp4"])

      // Hold the worker inside its first file check. A list queues for the same lock before the next event.
      const worker = yield* blockCheck("wrk_queue")
      const before = checks.length
      yield* settled(session.id)
      yield* worker.entered
      const list = yield* listed(session).pipe(Effect.forkChild({ startImmediately: true }))
      yield* rename(session.id)
      yield* worker.resume
      expect(yield* Fiber.join(list)).toEqual(["file:wrk_queue:/p/clip.mp4"])
      expect(checks.slice(before)).toEqual(["wrk_queue:/p/tail.png"])

      // A message persisted without a live event still has to be discovered on the next read.
      yield* insert(session.id, "msg_missed", 105, user(png), "user")
      expect(yield* listed(session)).toHaveLength(2)
      expect(checks.slice(before)).toContain("wrk_queue:/p/clip.mp4")
    }),
  )

  it.live("publishes generated media only when the inbox item is delivered", () =>
    Effect.gen(function* () {
      const { session, environment } = yield* seed("wrk_inbox")
      yield* write(environment, "/p/finished.mp4")
      expect(yield* listed(session)).toEqual([])
      const { wait, events } = yield* record
      const bus = yield* Bus.Service
      const ref = { sessionID: session.id, inboxID: SessionMessage.ID.create() }
      yield* bus.publish(SessionEvent.InboxEnqueued, {
        ...ref,
        item: {
          type: "synthetic",
          delivery: "queue",
          payload: {
            text: "Saved video: /p/finished.mp4.",
            metadata: { source: "generate_video", state: "completed" },
          },
        },
      })
      expect(yield* listed(session)).toEqual([])
      yield* bus.publish(SessionEvent.InboxDelivered, ref)
      const added = `session.asset.added ${ref.inboxID}:generated:0`
      yield* wait(added)
      expect(events).toEqual([added])
      expect(yield* listed(session)).toEqual(["file:wrk_inbox:/p/finished.mp4"])
    }),
  )

  it.live("a cancelled list leaves a queued generation for the worker to publish", () =>
    Effect.gen(function* () {
      const { session, environment } = yield* seed("wrk_cancel")
      yield* write(environment, "/p/output.png")
      expect(yield* listed(session)).toEqual([])
      const { wait, events } = yield* record
      const worker = yield* blockCheck("wrk_cancel")
      yield* settled(session.id)
      yield* worker.entered
      const list = yield* listed(session).pipe(Effect.forkChild({ startImmediately: true }))
      const reader = yield* blockCheck("wrk_cancel")
      const bus = yield* Bus.Service
      const notice = yield* bus.publish(SessionEvent.Synthetic, {
        sessionID: session.id,
        text: "Saved image: /p/output.png (test/image).",
        metadata: { source: "generate_image", state: "completed" },
      })
      yield* worker.resume
      yield* reader.entered
      yield* Fiber.interrupt(list)
      yield* reader.resume
      const added = `session.asset.added ${SessionMessage.ID.fromEvent(notice.id)}:generated:0`
      yield* wait(added)
      expect(yield* listed(session)).toEqual(["file:wrk_cancel:/p/output.png"])
      expect(events).toEqual([added])
    }),
  )

  it.live("a list retries an unavailable file even when a queued event is still backing off", () =>
    Effect.gen(function* () {
      const { session, environment } = yield* seed("wrk_retry")
      yield* write(environment, "/p/clip.mp4")
      yield* insert(session.id, "msg_retry_tail", 101, reply("See `tail.png`"))
      offline.add("wrk_retry:/p/clip.mp4")
      expect(yield* listed(session)).toEqual([])
      offline.delete("wrk_retry:/p/clip.mp4")

      const worker = yield* blockCheck("wrk_retry")
      yield* settled(session.id)
      yield* worker.entered
      const list = yield* listed(session).pipe(Effect.forkChild({ startImmediately: true }))
      yield* rename(session.id)
      yield* worker.resume
      expect(yield* Fiber.join(list)).toEqual(["file:wrk_retry:/p/clip.mp4"])
    }),
  )

  it.live("a ready environment retries home paths after a transient home lookup failure", () =>
    Effect.gen(function* () {
      const { session, environment } = yield* seed("wrk_home_retry", reply("See ~/report.pdf"))
      yield* write(environment, "/home/me/report.pdf")
      sandboxes.set("wrk_home_retry", { ...environment, home: Effect.fail("unavailable") })
      expect(yield* listed(session)).toEqual([])
      sandboxes.set("wrk_home_retry", environment)
      expect(yield* listed(session)).toEqual(["file:wrk_home_retry:/home/me/report.pdf"])
    }),
  )

  it.live("settles the unfinished reply when the run ends without a step end", () =>
    Effect.gen(function* () {
      const { session, environment } = yield* seed("wrk_unfinished")
      yield* write(environment, "/p/still.png")
      yield* insert(
        session.id,
        "msg_unfinished",
        101,
        JSON.stringify({
          time: { created: 130 },
          agent: "build",
          model: { providerID: "test", id: "test" },
          content: [{ type: "text", text: "Rendering `still.png`" }],
        }),
      )
      expect(yield* listed(session)).toEqual([])
      const { wait } = yield* record
      yield* settled(session.id)
      yield* wait("session.asset.added msg_unfinished:text:0:0")
      expect(yield* listed(session)).toEqual(["file:wrk_unfinished:/p/still.png"])
    }),
  )

  it.effect("gives up on a file check that doesn't answer in time", () =>
    Effect.gen(function* () {
      const hung = yield* seed("wrk_hung")
      yield* write(hung.environment, "/p/clip.mp4")
      gates.set("wrk_hung", Effect.never)
      const list = yield* listed(hung.session).pipe(Effect.forkChild({ startImmediately: true }))
      yield* advance(() => list.pollUnsafe() !== undefined)
      // Not checked, so a mention with no bytes waits.
      expect(yield* Fiber.join(list)).toEqual([])
    }),
  )

  it.live("keeps a file's row while its environment fails, and checks it again once it answers", () =>
    Effect.gen(function* () {
      const { events, wait } = yield* record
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
      yield* wait("session.asset.removed msg_wrk_flaky:text:0:0")
    }),
  )

  it.live("follows a session listed while its environment is cold, and checks its files once it is ready", () =>
    Effect.gen(function* () {
      const { events, wait } = yield* record
      cold.add("wrk_cold")
      const sleeping = yield* seed("wrk_cold")
      yield* write(sleeping.environment, "/p/clip.mp4")
      expect(yield* listed(sleeping.session)).toEqual([])

      cold.delete("wrk_cold")
      // An event that names no message is enough.
      yield* Bus.Service.use((bus) =>
        bus.publish(SessionEvent.Renamed, { sessionID: sleeping.session.id, title: "Awake" }),
      )
      yield* wait("session.asset.added msg_wrk_cold:text:0:0")
      expect(events).toContain("session.asset.added msg_wrk_cold:text:0:0")
    }),
  )

  it.live("retries a home-relative file when the sandbox wakes", () =>
    Effect.gen(function* () {
      cold.add("wrk_home")
      const sleeping = yield* seed("wrk_home", reply("See ~/report.pdf"))
      yield* write(sleeping.environment, "/home/me/report.pdf")
      expect(yield* listed(sleeping.session)).toEqual([])
      cold.delete("wrk_home")
      expect(yield* listed(sleeping.session)).toEqual(["file:wrk_home:/home/me/report.pdf"])
    }),
  )

  it.live("tells clients of no row a staged revert hides when it first indexes a session", () =>
    Effect.gen(function* () {
      const { events, wait } = yield* record
      const db = (yield* Database.Service).db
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
      yield* wait("session.asset.added msg_wrk_marker:file:0")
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

  it.live("tries the next place a file may be when the environment refuses one, and counts the message checked", () =>
    Effect.gen(function* () {
      // Rooted at the project, as agents write it: /root/a.png is refused, /p/root/a.png is the file.
      const denied = yield* seed("wrk_denied", reply("Saved `/root/a.png`"))
      refused.add("wrk_denied:/root/a.png")
      yield* write(denied.environment, "/p/root/a.png")
      expect(yield* listed(denied.session)).toEqual(["file:wrk_denied:/p/root/a.png"])
      // Checked, so neither events nor lists check its files again.
      yield* rename(denied.session.id)
      yield* rename(denied.session.id)
      expect(yield* listed(denied.session)).toEqual(["file:wrk_denied:/p/root/a.png"])
      expect(checks.filter((check) => check === "wrk_denied:/p/root/a.png")).toHaveLength(1)
    }),
  )

  it.live("checks again only the messages whose files it could not check", () =>
    Effect.gen(function* () {
      const partly = yield* seed("wrk_partly")
      yield* insert(partly.session.id, "msg_other", 101, reply("And `other.mp4`"))
      yield* write(partly.environment, "/p/clip.mp4")
      yield* write(partly.environment, "/p/other.mp4")
      offline.add("wrk_partly:/p/other.mp4")
      expect(yield* listed(partly.session)).toEqual(["file:wrk_partly:/p/clip.mp4"])

      offline.delete("wrk_partly:/p/other.mp4")
      expect(yield* listed(partly.session)).toEqual(["file:wrk_partly:/p/clip.mp4", "file:wrk_partly:/p/other.mp4"])
      expect(checks.filter((check) => check === "wrk_partly:/p/clip.mp4")).toHaveLength(1)
    }),
  )

  it.effect("waits before events check again files its ready environment could not check", () =>
    Effect.gen(function* () {
      const { events, wait } = yield* record
      const flaky = yield* seed("wrk_backoff")
      yield* write(flaky.environment, "/p/clip.mp4")
      offline.add("wrk_backoff:/p/clip.mp4")
      expect(yield* listed(flaky.session)).toEqual([])

      offline.delete("wrk_backoff:/p/clip.mp4")
      yield* rename(flaky.session.id)
      yield* drain
      expect(events).toEqual([])

      yield* TestClock.adjust("30 seconds")
      yield* rename(flaky.session.id)
      yield* TestClock.withLive(wait("session.asset.added msg_wrk_backoff:text:0:0"))
      expect(events).toEqual(["session.asset.added msg_wrk_backoff:text:0:0"])
    }),
  )

  it.live("tells clients of no change to rows a staged revert hides, and hides them from a stale session", () =>
    Effect.gen(function* () {
      const { events, wait } = yield* record
      const db = (yield* Database.Service).db
      const staged = yield* seed("wrk_staged")
      yield* write(staged.environment, "/p/clip.mp4")
      yield* write(staged.environment, "/p/still.png")
      expect(yield* listed(staged.session)).toEqual(["file:wrk_staged:/p/clip.mp4"])
      yield* db
        .update(SessionTable)
        .set({ revert: { messageID: SessionMessage.ID.make("msg_wrk_staged") } })
        .where(eq(SessionTable.id, staged.session.id))
        .run()

      // A reply settles behind the revert: its file is indexed, and no client hears of it.
      yield* insert(staged.session.id, "msg_behind", 101, reply("Also `still.png`"))
      yield* settled(staged.session.id)
      // And the reply the revert starts at no longer names its file, which no client hears of either.
      yield* db
        .delete(SessionMessageTable)
        .where(eq(SessionMessageTable.id, SessionMessage.ID.make("msg_behind")))
        .run()
      yield* db
        .update(SessionMessageTable)
        .set({ data: JSON.parse(reply("Nothing")) })
        .where(eq(SessionMessageTable.id, SessionMessage.ID.make("msg_wrk_staged")))
        .run()
      yield* settled(staged.session.id)
      // Listed with the session as it was before the revert was staged.
      expect(yield* listed(staged.session)).toEqual([])

      const marker = yield* seed("wrk_staged_marker", user(png), "user")
      yield* listed(marker.session)
      yield* wait("session.asset.added msg_wrk_staged_marker:file:0")
      expect(events.filter((event) => event.includes("wrk_staged") && !event.includes("marker"))).toEqual([
        "session.asset.added msg_wrk_staged:text:0:0",
      ])
    }),
  )

  it.live("links no blob that no message references any more", () =>
    Effect.gen(function* () {
      const db = (yield* Database.Service).db
      const bytes = Buffer.from(png, "base64")
      const blob = (id: BlobStore.ID) =>
        db
          .insert(BlobV2Table)
          .values({
            id,
            hash: BlobStore.Bytes.of(bytes).hash,
            mime: "image/png",
            bytes: bytes.length,
            time_created: 0,
            time_updated: 0,
          })
          .run()
      const blobs = (session: Session.Info) =>
        SessionAsset.Service.use((assets) => assets.list(session)).pipe(
          Effect.map((list) => list.data.map((asset) => asset.blobID)),
        )
      const swept = yield* seed("wrk_swept", user(png), "user")
      yield* blob(BlobStore.ID.create())
      expect(yield* blobs(swept.session)).toEqual([undefined])

      const kept = yield* seed("wrk_kept", user(png), "user")
      const referenced = BlobStore.ID.create()
      yield* blob(referenced)
      yield* db
        .insert(BlobRefTable)
        .values({
          session_id: kept.session.id,
          message_id: SessionMessage.ID.make("msg_wrk_kept"),
          blob_id: referenced,
          seq: 100,
        })
        .run()
      expect(yield* blobs(kept.session)).toEqual([referenced])
    }),
  )
  it.live("includes completed Code Mode document calls without duplicating a returned PDF", () =>
    Effect.gen(function* () {
      const nested = (id: string, calls: object[], files: object[] = []) =>
        JSON.stringify({
          ...JSON.parse(reply("")),
          content: [
            {
              type: "tool",
              id,
              name: "execute",
              state: {
                status: "completed",
                input: {},
                content: [{ type: "text", text: "ok" }, ...files],
                metadata: { toolCalls: calls },
              },
              time: { created: 110, ran: 111, completed: 112 },
            },
          ],
        })
      const first = yield* seed(
        "wrk_script",
        nested("text", [
          { tool: "read", status: "completed", input: { path: "source.rtf" } },
          { tool: "write", status: "error", input: { path: "unchanged.rtf" } },
          { tool: "write", status: "completed", input: { path: "draft.rtf" } },
        ]),
      )
      yield* insert(
        first.session.id,
        "msg_pdf",
        101,
        nested(
          "pdf",
          [
            { tool: "read", status: "completed", input: { path: "sub/report.pdf" } },
            { tool: "read", status: "completed", input: { path: "report.pdf" } },
          ],
          [
            {
              type: "file",
              name: "sub/report.pdf",
              mime: "application/pdf",
              uri: "data:application/pdf;base64,JVBERg==",
            },
          ],
        ),
      )
      yield* insert(first.session.id, "msg_doc_again", 102, reply("Here: report.pdf"))
      for (const name of ["source.rtf", "unchanged.rtf", "draft.rtf", "sub/report.pdf", "report.pdf"])
        yield* write(first.environment, "/p/" + name)
      const assets = yield* SessionAsset.Service
      const before = checks.length
      const result = yield* assets.list(first.session, { distinct: true })
      expect(result.data.map((row) => [row.path, row.source, row.callID])).toEqual([
        ["/p/source.rtf", "tool", "text"],
        ["/p/draft.rtf", "written", "text"],
        ["/p/sub/report.pdf", "tool", "pdf"],
        ["/p/report.pdf", "tool", "pdf"],
      ])
      expect(result.data[2]).toMatchObject({ name: "report.pdf", bytes: 4 })
      expect(checks.slice(before).filter((file) => file === "wrk_script:/p/sub/report.pdf")).toHaveLength(1)
    }),
  )
  it.live("indexes direct reads and nested writes stored as separate tool parts", () =>
    Effect.gen(function* () {
      const db = (yield* Database.Service).db
      for (const name of ["read", "execute"]) {
        const id = "wrk_split_" + name
        const split = yield* seed(id, JSON.stringify({ ...JSON.parse(reply("")), content: [] }))
        const input = { path: "/p/letter.rtf" }
        yield* write(split.environment, input.path)
        yield* db
          .insert(SessionPartTable)
          .values({
            message_id: SessionMessage.ID.make("msg_" + id),
            session_id: split.session.id,
            ordinal: 0,
            type: "tool",
            call_id: "call_rtf",
            time_created: 110,
            time_updated: 110,
            data: {
              type: "tool",
              id: "call_rtf",
              name,
              executed: true,
              state: {
                status: "completed",
                input: name === "read" ? input : {},
                content: [{ type: "text", text: "Hi" }],
                ...(name === "execute"
                  ? { metadata: { toolCalls: [{ tool: "write", status: "completed", input }] } }
                  : {}),
              },
              time: { created: 110, ran: 111, completed: 112 },
            },
          })
          .run()
        expect(yield* listed(split.session)).toEqual([`file:${id}:/p/letter.rtf`])
      }
    }),
  )
})
