import { beforeEach, describe, expect } from "bun:test"
import path from "node:path"
import { eq } from "drizzle-orm"
import { Effect, Layer, Stream } from "effect"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { sqliteLayer } from "@opencode/core/database/sqlite.workerd"
import { Environment } from "@opencode/core/environment/index"
import { Environments } from "@opencode/core/environments"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Machine } from "@opencode/core/machine/index"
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
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { makeDurableObjectStorage } from "./fixture/durable-object-storage"
import { promptLocationNode } from "./fixture/prompt-location"
import { globalProjectNode } from "./lib/project"
import { testEffect } from "./lib/effect"

/** Paired machines and sandboxes a test can look at, and whether each one can take work. */
const sandboxes = new Map<string, Environment.Interface>()
const availability = new Map<string, Environments.Availability>()
/** Every availability check, so a test can see whether a machine was consulted again. */
const lookups: string[] = []
/** Every stat a paired machine took, as `<id>:<path>`. */
const touched: string[] = []
/** Whether cross-environment mentions are enabled for the session asset indexer. */
let machinesOn = true

beforeEach(() => {
  sandboxes.clear()
  availability.clear()
  lookups.length = 0
  touched.length = 0
  machinesOn = true
})

/** A machine's memory disk, whose stats are recorded so a test can tell whether it was consulted. */
const machine = (id: string, options?: Environment.Options) => {
  const environment = Environment.make(Environment.ID.make(id), Environment.makeMemoryDriver(), options)
  const files = environment.files
  const recorded: Environment.Interface = {
    ...environment,
    files: {
      ...files,
      stat: (file) =>
        Effect.gen(function* () {
          touched.push(`${id}:${file}`)
          return yield* files.stat(file)
        }),
    },
  }
  sandboxes.set(id, recorded)
  return recorded
}

/** What a machine says it can do now: a stated state, ready while its disk is known, else one that does not exist. */
const state = (id: string): Environments.Availability => {
  const stated = availability.get(id)
  if (stated) return stated
  if (sandboxes.has(id)) return { _tag: "Ready" }
  return { _tag: "Unavailable", error: new Machines.NotFound({ machine: Environment.ID.make(id) }) }
}

const environments = Environments.Service.of({
  get: (id) => Effect.sync(() => sandboxes.get(id) ?? Environment.unavailable(id, new Machines.NotFound({ machine: id }))),
  lookup: (id) =>
    Effect.suspend(() => {
      const found = sandboxes.get(id)
      return found ? Effect.succeed(found) : Effect.fail(new Machines.NotFound({ machine: id }))
    }),
  has: (id) => Effect.succeed(sandboxes.has(id)),
  availability: (id) =>
    Effect.sync(() => {
      lookups.push(id)
      return state(id)
    }),
})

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
      SessionAsset.machinesEnabledNode.replace(
        makeGlobalNode({
          service: SessionAsset.MachinesEnabled,
          layer: Layer.succeed(SessionAsset.MachinesEnabled, Effect.sync(() => machinesOn)),
          deps: [],
        }),
      ),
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

/** A reply whose content is these parts, with no reply text. */
const parts = (content: ReadonlyArray<object>) => JSON.stringify({ ...JSON.parse(reply("")), content })

/** One completed tool call, as a message's content part. */
const call = (id: string, name: string, input: Record<string, unknown>, metadata?: object) => ({
  type: "tool",
  id,
  name,
  state: {
    status: "completed",
    input,
    content: [{ type: "text", text: "ok" }],
    ...(metadata ? { metadata } : {}),
  },
  time: { created: 110, ran: 111, completed: 112 },
})

/** One completed Code Mode run, whose nested calls live in its metadata. */
const execute = (id: string, calls: ReadonlyArray<object>) =>
  call(id, "execute", {}, { toolCalls: calls })

/** A PNG header, which is all a probe needs to say its dimensions. */
const png = (width: number, height: number) =>
  Uint8Array.from([
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a,
    0, 0, 0, 13,
    0x49, 0x48, 0x44, 0x52,
    (width >>> 24) & 0xff, (width >>> 16) & 0xff, (width >>> 8) & 0xff, width & 0xff,
    (height >>> 24) & 0xff, (height >>> 16) & 0xff, (height >>> 8) & 0xff, height & 0xff,
    8, 2, 0, 0, 0,
  ])

const pdf = Uint8Array.from([...new TextEncoder().encode("%PDF-1.7\n%test\n")])

/** Writes a file where the environment's own path rules put it, making its folders. */
const write = (environment: Environment.Interface, file: string, bytes = Uint8Array.of(1)) =>
  environment.files
    .mkdir(environment.path.dirname(file))
    .pipe(Effect.andThen(environment.files.write(file, bytes)))

/** A session with one stored message, server-local unless a workspace sandbox is given. */
const seed = (
  id: string,
  data = reply("Rendered `clip.mp4`"),
  type: "user" | "assistant" = "assistant",
  workspace?: Workspace.ID,
) =>
  Effect.gen(function* () {
    const sessions = yield* Session.Service
    const db = (yield* Database.Service).db
    const environment = machine(workspace ?? Environment.localID)
    const session = yield* sessions.create({ location: Location.Ref.make({ directory: AbsolutePath.make(directory) }) })
    if (workspace)
      yield* db
        .update(SessionTable)
        .set({ workspace_id: workspace })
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
    return (yield* assets.list(session, { limit: 1000 })).data
  })

/** The assets of a session, as the keys they share. */
const keys = (session: Session.Info) => listed(session).pipe(Effect.map((assets) => assets.map((asset) => asset.key)))

const settled = (sessionID: Session.ID) =>
  Bus.Service.use((bus) => bus.publish(SessionEvent.Execution.Succeeded, { sessionID }))

const rename = (sessionID: Session.ID) =>
  Bus.Service.use((bus) => bus.publish(SessionEvent.Renamed, { sessionID, title: "Renamed" }))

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

describe("SessionAsset paired machines", () => {
  it.live("indexes the media a reply names on paired machines and in another environment", () =>
    Effect.gen(function* () {
      const linux = machine("linux", { home: Effect.succeed("/home/worker") })
      const win = machine("win", { path: path.win32 })
      const saved = yield* seed(
        "wrk_machines",
        reply("Saved `linux:/renders/a.png`, `linux:~/clip.mp4`, and `win:C:/Users/me/report.pdf`."),
      )
      yield* write(linux, "/renders/a.png", png(600, 300))
      yield* write(linux, "/home/worker/clip.mp4")
      yield* write(win, path.win32.normalize("C:/Users/me/report.pdf"), pdf)

      const assets = yield* listed(saved.session)
      expect(assets.map((asset) => asset.key)).toEqual([
        "file:linux:/renders/a.png",
        "file:linux:/home/worker/clip.mp4",
        `file:win:${path.win32.normalize("C:/Users/me/report.pdf")}`,
      ])
      expect(assets.map((asset) => asset.environmentID)).toEqual(["linux", "linux", "win"])
      expect(assets.map((asset) => asset.type)).toEqual(["image", "video", "document"])
      expect(assets.map((asset) => asset.mime)).toEqual(["image/png", "video/mp4", "application/pdf"])
      expect(assets[0]?.size).toEqual({ width: 600, height: 300 })
      expect(assets[1]?.size).toBeUndefined()
      expect(assets[2]?.size).toBeUndefined()
      expect(assets.map((asset) => asset.name)).toEqual(["a.png", "clip.mp4", "report.pdf"])
      expect(assets[1]?.source).toBe("reply")
    }),
  )

  it.live("indexes direct and nested Code Mode reads and writes that name a paired machine", () =>
    Effect.gen(function* () {
      const linux = machine("linux", { home: Effect.succeed("/home/worker") })
      const saved = yield* seed(
        "wrk_scripts",
        parts([
          call("call_read", "read", { path: "linux:/work/report.pdf" }),
          call("call_write", "write", { path: "linux:/work/drawn.png" }),
          execute("call_script", [
            { tool: "read", status: "completed", input: { path: "linux:/work/nested.pdf" } },
            { tool: "write", status: "completed", input: { path: "linux:/work/nested.png" } },
          ]),
        ]),
      )
      yield* write(linux, "/work/report.pdf", pdf)
      yield* write(linux, "/work/drawn.png", png(800, 200))
      yield* write(linux, "/work/nested.pdf", pdf)
      yield* write(linux, "/work/nested.png", png(320, 240))

      const assets = yield* listed(saved.session)
      expect(assets.map((asset) => [asset.key, asset.source, asset.type])).toEqual([
        ["file:linux:/work/report.pdf", "tool", "document"],
        ["file:linux:/work/drawn.png", "written", "image"],
        ["file:linux:/work/nested.pdf", "tool", "document"],
        ["file:linux:/work/nested.png", "written", "image"],
      ])
      expect(assets.map((asset) => asset.environmentID)).toEqual(["linux", "linux", "linux", "linux"])
      expect(assets[1]?.size).toEqual({ width: 800, height: 200 })
      expect(assets[3]?.size).toEqual({ width: 320, height: 240 })
    }),
  )

  it.live("indexes machine copies and moves, direct and through Code Mode", () =>
    Effect.gen(function* () {
      const linux = machine("linux", { home: Effect.succeed("/home/worker") })
      const saved = yield* seed(
        "wrk_transfer",
        parts([
          call("call_copy", "machine_copy", { from: "linux:/work/source.png", to: "linux:/work/copied.png" }),
          call("call_move", "machine_move", { from: "linux:/work/source.pdf", to: "/p/moved.pdf" }),
          execute("call_transfer", [
            {
              tool: "machine.copy",
              status: "completed",
              input: { from: "linux:/work/source.png", to: "linux:/work/nested-copied.png" },
            },
            {
              tool: "machine_move",
              status: "completed",
              input: { from: "linux:/work/source.pdf", to: "/p/moved-nested.pdf" },
            },
          ]),
        ]),
      )
      yield* write(linux, "/work/copied.png", png(640, 360))
      yield* write(linux, "/work/nested-copied.png", png(1280, 720))
      yield* write(saved.environment, "/p/moved.pdf", pdf)
      yield* write(saved.environment, "/p/moved-nested.pdf", pdf)

      const assets = yield* listed(saved.session)
      expect(assets.map((asset) => asset.key)).toEqual([
        "file:linux:/work/copied.png",
        "file:local:/p/moved.pdf",
        "file:linux:/work/nested-copied.png",
        "file:local:/p/moved-nested.pdf",
      ])
      expect(assets.map((asset) => [asset.source, asset.type])).toEqual([
        ["written", "image"],
        ["written", "document"],
        ["written", "image"],
        ["written", "document"],
      ])
      expect(assets.map((asset) => asset.environmentID)).toEqual(["linux", "local", "linux", "local"])
      expect(assets[0]?.size).toEqual({ width: 640, height: 360 })
      expect(assets[2]?.size).toEqual({ width: 1280, height: 720 })
    }),
  )

  it.live("indexes an attachment a user message names on a paired machine", () =>
    Effect.gen(function* () {
      const linux = machine("linux", { home: Effect.succeed("/home/worker") })
      const saved = yield* seed(
        "wrk_attachment",
        JSON.stringify({
          text: "See attached",
          files: [],
          metadata: {
            attachments: [{ name: "attached.png", mime: "image/png", path: "linux:/work/attached.png" }],
          },
          time: { created: 100 },
        }),
        "user",
      )
      yield* write(linux, "/work/attached.png", png(400, 300))

      const assets = yield* listed(saved.session)
      expect(assets.map((asset) => [asset.key, asset.source, asset.type, asset.environmentID])).toEqual([
        ["file:linux:/work/attached.png", "user", "image", "linux"],
      ])
      expect(assets[0]?.size).toEqual({ width: 400, height: 300 })
    }),
  )

  it.live("keeps a paired machine's row while it is offline and checks it again once it is ready", () =>
    Effect.gen(function* () {
      const linux = machine("linux", { home: Effect.succeed("/home/worker") })
      const events = yield* record
      const saved = yield* seed(
        "wrk_offline",
        reply("Saved `linux:/renders/early.png` and `linux:/renders/late.png`."),
      )
      yield* write(linux, "/renders/early.png", png(600, 300))
      expect(yield* keys(saved.session)).toEqual(["file:linux:/renders/early.png"])

      // The machine drops its link: its files cannot be checked, and the row it already has stays.
      availability.set("linux", {
        _tag: "Unavailable",
        error: new Machine.NotSent({ machine: Environment.ID.make("linux"), offline: { _tag: "Disconnected" } }),
      })
      yield* settled(saved.session.id)
      expect(yield* keys(saved.session)).toEqual(["file:linux:/renders/early.png"])

      // A transient failure says the same: the message stays unchecked instead of losing its row.
      availability.set("linux", {
        _tag: "Unavailable",
        error: new Environment.Failed({ path: "/renders/early.png", cause: "offline", transient: true }),
      })
      expect(yield* keys(saved.session)).toEqual(["file:linux:/renders/early.png"])

      // It answers again: the file that appeared meanwhile is indexed, and the known one stays.
      yield* write(linux, "/renders/late.png", png(320, 240))
      availability.delete("linux")
      const assets = yield* listed(saved.session)
      expect(assets.map((asset) => asset.key)).toEqual([
        "file:linux:/renders/early.png",
        "file:linux:/renders/late.png",
      ])
      expect(assets[1]?.size).toEqual({ width: 320, height: 240 })
      expect(assets[1]?.id).toBe("msg_wrk_offline:text:0:1")
      yield* until(() => events.includes("session.asset.added msg_wrk_offline:text:0:1"))
      expect(events).toContain("session.asset.added msg_wrk_offline:text:0:1")
      expect(events.filter((event) => event.startsWith("session.asset.removed"))).toEqual([])
    }),
  )

  it.live("indexes local and paired-machine mentions in the interleaved order the reply names them", () =>
    Effect.gen(function* () {
      const linux = machine("linux", { home: Effect.succeed("/home/worker") })
      const saved = yield* seed(
        "wrk_interleaved",
        reply("Saved `local1.png`, `linux:/renders/remote.png`, and `local2.png`."),
      )
      yield* write(saved.environment, "/p/local1.png", png(100, 100))
      yield* write(linux, "/renders/remote.png", png(200, 100))
      yield* write(saved.environment, "/p/local2.png", png(300, 100))

      const assets = yield* listed(saved.session)
      expect(assets.map((asset) => asset.key)).toEqual([
        "file:local:/p/local1.png",
        "file:linux:/renders/remote.png",
        "file:local:/p/local2.png",
      ])
      expect(assets.map((asset) => asset.environmentID)).toEqual(["local", "linux", "local"])
    }),
  )

  it.live("a sandboxed session does not index cross-environment attachments or paths", () =>
    Effect.gen(function* () {
      machinesOn = true
      const linux = machine("linux", { home: Effect.succeed("/home/worker") })
      const saved = yield* seed(
        "wrk_sandbox",
        reply("Rendered `linux:/renders/a.png` and `local:/tmp/a.png`."),
        "assistant",
        Workspace.ID.make("wrk_sandbox"),
      )
      const local = machine(Environment.localID)
      yield* write(linux, "/renders/a.png", png(600, 300))
      yield* write(local, "/tmp/a.png", png(400, 300))

      expect(yield* keys(saved.session)).toEqual([])
      expect(touched.filter((check) => check.startsWith("linux:"))).toEqual([])
    }),
  )

  it.live("a server-local session with machines disabled does not index paired-machine files", () =>
    Effect.gen(function* () {
      machinesOn = false
      const linux = machine("linux", { home: Effect.succeed("/home/worker") })
      const saved = yield* seed("wrk_disabled", reply("Rendered `linux:/renders/a.png`."))
      yield* write(linux, "/renders/a.png", png(600, 300))

      expect(yield* keys(saved.session)).toEqual([])
      expect(lookups.filter((id) => id === "linux")).toEqual([])
      expect(touched.filter((check) => check.startsWith("linux:"))).toEqual([])
    }),
  )

  it.live("ignores a machine that does not exist without leaving the message unchecked", () =>
    Effect.gen(function* () {
      const saved = yield* seed("wrk_ghost", reply("Sadly `ghost:/nope.png` is gone."))
      expect(yield* keys(saved.session)).toEqual([])
      // An unknown machine holds no file: the message counts as checked, so it is looked up only once.
      expect(lookups.filter((id) => id === "ghost")).toHaveLength(1)

      // If it were left unchecked, this list would look for the machine again and index the file it now holds.
      const ghost = machine("ghost", { home: Effect.succeed("/home/ghost") })
      yield* write(ghost, "/nope.png", png(100, 100))
      yield* rename(saved.session.id)
      expect(yield* keys(saved.session)).toEqual([])
      expect(lookups.filter((id) => id === "ghost")).toHaveLength(1)
      expect(touched.filter((check) => check.startsWith("ghost:"))).toEqual([])
    }),
  )
})
