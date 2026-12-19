import { describe, expect } from "bun:test"
import { randomBytes } from "node:crypto"
import fs from "node:fs/promises"
import { tmpdir } from "node:os"
import path from "node:path"
import { Deferred, Effect, Fiber, Layer, Option, Stream } from "effect"
import { TestClock } from "effect/testing"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Environment } from "@opencode/core/environment/index"
import { FileAccess } from "@opencode/core/file-access"
import { FileWrite } from "@opencode/core/file-write"
import { Flag } from "@opencode/core/flag"
import { Machine } from "@opencode/core/machine/index"
import { Join } from "@opencode/core/machine/join"
import { Location } from "@opencode/core/location"
import { Machines } from "@opencode/core/machine/machines"
import { Permission } from "@opencode/core/permission"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { Tool } from "@opencode/core/tool"
import { MachineTools } from "@opencode/core/tool/plugin/machine"
import { Environments } from "@opencode/core/environments"
import { Workspace } from "@opencode/core/workspace"
import { WorkspaceDriver } from "@opencode/core/workspace/driver"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { location } from "./fixture/location"
import { permissionLayer } from "./lib/permission"
import { makePeers, makeWorker, type Peers } from "./fixture/machine-worker"
import { withTempDir } from "./fixture/tmpdir"
import { drain } from "./lib/clock"
import { testEffect } from "./lib/effect"
import { codeModeListings, executeTool, registerToolPlugin, toolIdentity, toolNodeReplacements } from "./lib/tool"

/** Every approval the tools asked for, in order. */
const assertions: Permission.AssertInput[] = []

/** The sandbox provider the graphs bind: a memory filesystem per workspace, shared by every connection to it. */
const workspaceDriver = () => {
  const files = new Map<Workspace.ID, Environment.Driver>()
  return WorkspaceDriver.make({
    create: ({ workspaceID }) => Effect.succeed({ binding: { workspaceID } }),
    connect: ({ workspaceID }) =>
      Effect.sync(() => {
        const existing = files.get(workspaceID)
        if (existing) return existing
        const driver = Environment.makeMemoryDriver()
        files.set(workspaceID, driver)
        return driver
      }),
    suspendForIdle: () => Effect.void,
    destroy: () => Effect.void,
  })
}

const makeGraph = (options?: { readonly environment?: Environment.Interface; readonly directory?: string }) =>
  AppNodeBuilder.build(
    LayerNode.group([
      Environment.node,
      Environments.node,
      Tool.node,
      Machines.node,
      FileAccess.node,
      FileWrite.node,
      Permission.node,
      Workspace.node,
    ]),
    [
      ...toolNodeReplacements(permissionLayer({ assert: (input) => Effect.sync(() => void assertions.push(input)) })),
      WorkspaceDriver.node.replace(WorkspaceDriver.registryNode({ fake: workspaceDriver() })),
      ...(options?.environment
        ? [Environment.node.replace(Layer.succeed(Environment.Service, options.environment))]
        : []),
      Location.node.replace(
        Layer.succeed(
          Location.Service,
          Location.Service.of(location({ directory: AbsolutePath.make(options?.directory ?? tmpdir()) })),
        ),
      ),
    ],
  )

const graph = makeGraph()
const it = testEffect(graph)
// The file tools read machine paths only while the flag is on where they run.
const on = testEffect(Layer.succeed(Flag.Overrides, "machines"))

const setup = (overrides: string) =>
  Effect.gen(function* () {
    yield* registerToolPlugin(MachineTools.Plugin, { event: { subscribe: () => Stream.never } }).pipe(
      Effect.provide(Flag.testLayer([], { overrides })),
    )
    return yield* Tool.Service
  })

const paths = (registry: Tool.Interface) =>
  registry
    .snapshot()
    .pipe(
      Effect.map((snapshot) =>
        snapshot.codeModeCatalog ? codeModeListings(snapshot.codeModeCatalog).map((tool) => tool.path) : [],
      ),
    )

/** Runs `code` in Code Mode, the way the model reaches the machine tools, and returns its text. */
const run = (registry: Tool.Interface, code: string) =>
  executeTool(registry, {
    sessionID: Session.ID.make("ses_machine_tool_test"),
    ...toolIdentity,
    call: { type: "tool-call", id: "call-machine", name: "execute", input: { code } },
  }).pipe(Effect.map((result) => (result.content?.[0]?.type === "text" ? result.content[0].text : "")))

const copyCall = (registry: Tool.Interface, from: string, to: string, id = "call-machine-copy") =>
  executeTool(registry, {
    sessionID: Session.ID.make("ses_machine_tool_test"),
    ...toolIdentity,
    call: { type: "tool-call", id, name: "machine.copy", input: { from, to } },
  })

const list = (registry: Tool.Interface) =>
  run(registry, "return await tools.machine.list()").pipe(Effect.map((text) => JSON.parse(text)))

/** A paired, connected machine whose worker reaches the other fake workers through `peers`. */
const paired = (
  machines: Machines.Interface,
  name: string,
  peers?: Peers,
  options?: {
    readonly describe?: Machine.Connection["describe"]
    readonly writes?: number[]
    readonly gate?: { readonly entered: Deferred.Deferred<void>; readonly release: Deferred.Deferred<void> }
  },
) =>
  Effect.gen(function* () {
    const id = yield* machines.add(name)
    const invite = yield* machines.invite(id, { reach: [{ type: "url", url: "https://home.example" }] })
    yield* machines.join({ secret: Option.getOrThrow(Join.decode(invite)).secret, key: randomBytes(32) })
    let held = false
    const worker = yield* makeWorker(
      {
        connect: (connection) =>
          Effect.gen(function* () {
            const services = yield* Effect.context<never>()
            const send: Machine.Connection["send"] =
              options?.writes || options?.gate
                ? (message) => {
                    if (message.type === "fs" && (message.call === "write" || message.call === "append")) {
                      options.writes?.push(message.bytes.byteLength)
                      if (options.gate && !held) {
                        held = true
                        const gate = options.gate
                        Effect.runForkWith(services)(
                          Deferred.succeed(gate.entered, undefined).pipe(
                            Effect.andThen(Deferred.await(gate.release)),
                            Effect.andThen(Effect.sync(() => connection.send(message))),
                          ),
                        )
                        return
                      }
                    }
                    connection.send(message)
                  }
                : connection.send
            return yield* machines.connect(id, {
              ...connection,
              ...(options?.describe ? { describe: options.describe } : {}),
              send,
            })
          }),
      },
      peers,
    )
    yield* worker.restore
    return { id, worker, files: Environment.makeFiles(worker.files) }
  })

const bytes = (value: string) => new TextEncoder().encode(value)
const text = (value: Uint8Array) => new TextDecoder().decode(value)
const slash = (value: string) => value.replaceAll("\\", "/")
/** Every approval the tools asked for, in order, as `action resource` rows. */
const approvals = () => assertions.flatMap((input) => input.resources.map((resource) => `${input.action} ${resource}`))
/** The filesystem root, so the in-memory environments below still get absolute paths on every platform. */
const filesystemRoot = path.parse(process.cwd()).root

describe("MachineTools", () => {
  it.effect("registers nothing while the flag is off", () =>
    Effect.gen(function* () {
      const registry = yield* setup("-machines")
      expect(yield* registry.list()).toEqual([])
      expect(yield* paths(registry)).toEqual([])
    }),
  )

  it.effect("is registered and returns an empty list while there are no machines", () =>
    Effect.gen(function* () {
      const registry = yield* setup("machines")
      expect(yield* paths(registry)).toEqual([
        "machine.copy",
        "machine.forward",
        "machine.list",
        "machine.move",
        "machine.unforward",
      ])
      expect(yield* list(registry)).toEqual({ machines: [] })
    }),
  )

  it.effect("lists a connected machine and one still waiting to join", () =>
    Effect.gen(function* () {
      const registry = yield* setup("machines")
      const machines = yield* Machines.Service
      const gpu = yield* machines.add("gpu")
      yield* machines.add("pro")
      const invite = yield* machines.invite(gpu, { reach: [{ type: "url", url: "https://home.example" }] })
      yield* machines.join({ secret: Option.getOrThrow(Join.decode(invite)).secret, key: randomBytes(32) })
      const worker = yield* makeWorker({ connect: (connection) => machines.connect(gpu, connection) })
      yield* worker.restore

      expect(yield* list(registry)).toEqual({
        machines: [
          { id: "gpu", status: { type: "online", os: "linux", arch: "x64" } },
          { id: "pro", status: { type: "unpaired" } },
        ],
      })
    }),
  )

  on.effect("copies and moves a file between two machines over their peer link", () =>
    Effect.gen(function* () {
      const registry = yield* setup("machines")
      const machines = yield* Machines.Service
      const peers = makePeers()
      const gpu = yield* paired(machines, "gpu", peers)
      const pro = yield* paired(machines, "pro", peers)
      yield* gpu.files.mkdir("/data")
      yield* pro.files.mkdir("/srv")
      yield* gpu.files.write("/data/a.bin", bytes("weights"))

      assertions.length = 0
      expect(
        yield* run(registry, `return await tools.machine.copy({ from: "gpu:/data/a.bin", to: "pro:/srv/a.bin" })`),
      ).toContain("pro:/srv/a.bin")
      expect(assertions.flatMap((input) => input.resources.map((resource) => `${input.action} ${resource}`))).toEqual([
        "external_directory gpu:/data/*",
        "external_directory pro:/srv/*",
        "read gpu:/data/a.bin",
        "edit pro:/srv/a.bin",
      ])
      expect(text((yield* pro.files.read("/srv/a.bin")).bytes)).toBe("weights")
      expect(text((yield* gpu.files.read("/data/a.bin")).bytes)).toBe("weights")
      // The receiver was told where to write before the sender was told to send.
      const receive = pro.worker.received.find((message) => message.type === "peer-receive")
      const send = gpu.worker.received.find((message) => message.type === "peer-send")
      expect(receive).toMatchObject({ path: "/srv/a.bin" })
      expect(send).toMatchObject({ path: "/data/a.bin", token: receive?.type === "peer-receive" ? receive.token : "" })

      assertions.length = 0
      yield* run(registry, `return await tools.machine.move({ from: "gpu:/data/a.bin", to: "pro:/srv/b.bin" })`)
      expect(assertions.map((input) => `${input.action} ${input.resources.join(" ")}`)).toContain(
        "edit gpu:/data/a.bin",
      )
      expect(text((yield* pro.files.read("/srv/b.bin")).bytes)).toBe("weights")
      expect(yield* gpu.files.stat("/data/a.bin").pipe(Effect.flip)).toBeInstanceOf(Environment.NotFound)
      // One link served both.
      expect(gpu.worker.received.filter((message) => message.type === "peer-connect")).toHaveLength(1)
    }).pipe(Effect.provide(graph)),
  )

  on.effect("streams a transfer with a workspace through this server rather than for a peer link", () =>
    withTempDir((tmp) => {
      const work = path.join(tmp.path, "work")
      return Effect.gen(function* () {
        yield* Effect.promise(() => fs.mkdir(work, { recursive: true }))
        const registry = yield* setup("machines")
        const machines = yield* Machines.Service
        const workspaces = yield* Workspace.Service
        const environments = yield* Environments.Service
        const gpu = yield* paired(machines, "gpu", makePeers())
        yield* gpu.files.mkdir("/srv")

        const first = Environment.ID.make("wrk_machine_copy")
        const second = Environment.ID.make("wrk_machine_copy_2")
        yield* workspaces.create({ id: Workspace.ID.make(first), provider: "fake" })
        yield* workspaces.create({ id: Workspace.ID.make(second), provider: "fake" })
        const sandbox = yield* environments.get(first)
        yield* sandbox.files.write("/data.bin", bytes("from-workspace"))
        const destination = yield* environments.get(second)
        yield* destination.files.mkdir("/out")

        expect(
          yield* run(
            registry,
            `return await tools.machine.copy({ from: "wrk_machine_copy:/data.bin", to: "gpu:/srv/data.bin" })`,
          ),
        ).toContain("gpu:/srv/data.bin")
        expect(text((yield* gpu.files.read("/srv/data.bin")).bytes)).toBe("from-workspace")

        // A sandbox is not a machine on this home, so even two of them stream through the server.
        yield* run(
          registry,
          `return await tools.machine.copy({ from: "gpu:/srv/data.bin", to: "wrk_machine_copy_2:/out/copy.bin" })`,
        )
        expect(text((yield* destination.files.read("/out/copy.bin")).bytes)).toBe("from-workspace")
        expect(gpu.worker.received.map((message) => message.type)).not.toContain("peer-connect")
      }).pipe(Effect.provide(makeGraph({ directory: work })))
    }),
  )

  on.effect("maps a port on one machine to a port on another until unforwarded", () =>
    Effect.gen(function* () {
      const registry = yield* setup("machines")
      const machines = yield* Machines.Service
      const peers = makePeers()
      yield* paired(machines, "gpu", peers)
      yield* paired(machines, "pro", peers)

      const { id } = JSON.parse(
        yield* run(
          registry,
          `return await tools.machine.forward({ from: { machine: "pro", port: 3000 }, to: { machine: "gpu", port: 8000 } })`,
        ),
      )
      const [token] = [...peers.forwards.keys()]
      expect(peers.forwards.get(token)).toMatchObject({ port: 3000 })
      expect(peers.allows.get(token)).toMatchObject({ port: 8000 })

      expect(
        JSON.parse(yield* run(registry, `return await tools.machine.unforward({ id: ${JSON.stringify(id)} })`)),
      ).toEqual({
        removed: true,
      })
      expect(peers.forwards.size).toBe(0)
      expect(peers.allows.size).toBe(0)
    }).pipe(Effect.provide(graph)),
  )

  on.effect("reports a cleanup id when a forward reply is lost", () =>
    Effect.gen(function* () {
      const registry = yield* setup("machines")
      const machines = yield* Machines.Service
      const peers = makePeers()
      const gpu = yield* paired(machines, "gpu", peers)
      const pro = yield* paired(machines, "pro", peers)
      const from = { machine: gpu.id, port: 3000 }
      const to = { machine: pro.id, port: 8000 }
      const initial = yield* machines.forward(from, to)
      yield* machines.unforward(initial)
      pro.worker.drop("home", "peer")
      const pending = yield* Effect.forkChild(
        run(
          registry,
          `return await tools.machine.forward({ from: { machine: "gpu", port: 3000 }, to: { machine: "pro", port: 8000 } })`,
        ),
        { startImmediately: true },
      )
      yield* Effect.yieldNow
      expect(peers.allows.size).toBe(1)
      yield* TestClock.adjust("60 seconds")
      expect(pending.pollUnsafe()).toBeDefined()
      const output = yield* Fiber.join(pending)
      expect(output).toContain("machine.unforward")
      const id = output.match(/[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}/)?.[0]
      if (!id) throw new Error("the tool must report the forward cleanup id")
      const cleanup = yield* run(registry, `return await tools.machine.unforward({ id: ${JSON.stringify(id)} })`)
      expect(cleanup).toContain(id)
      expect(cleanup).toContain("cannot be confirmed")
      expect(peers.allows.size).toBe(0)
      expect(
        JSON.parse(
          yield* run(registry, `return await tools.machine.unforward({ id: ${JSON.stringify(id)}, force: true })`),
        ),
      ).toEqual({ removed: true })
    }).pipe(Effect.provide(graph)),
  )

  on.effect("keeps a cleanup id available when an unforward reply is lost", () =>
    Effect.gen(function* () {
      const registry = yield* setup("machines")
      const machines = yield* Machines.Service
      const peers = makePeers()
      const gpu = yield* paired(machines, "gpu", peers)
      const pro = yield* paired(machines, "pro", peers)
      const id = yield* machines.forward({ machine: gpu.id, port: 3000 }, { machine: pro.id, port: 8000 })
      pro.worker.drop("home", "peer")
      const pending = yield* Effect.forkChild(
        run(registry, `return await tools.machine.unforward({ id: ${JSON.stringify(id)} })`),
        { startImmediately: true },
      )
      yield* TestClock.adjust("60 seconds")
      expect(pending.pollUnsafe()).toBeDefined()
      const output = yield* Fiber.join(pending)
      expect(output).toContain(id)
      expect(output).toContain("machine.unforward")
      expect(
        JSON.parse(yield* run(registry, `return await tools.machine.unforward({ id: ${JSON.stringify(id)} })`)),
      ).toEqual({
        removed: true,
      })
      expect(peers.allows.size).toBe(0)
      expect(peers.forwards.size).toBe(0)
    }).pipe(Effect.provide(graph)),
  )

  on.effect("rejects wildcard or reserved machine names in machine.forward before asking permission", () =>
    Effect.gen(function* () {
      const registry = yield* setup("machines")
      assertions.length = 0
      for (const bad of [
        `return await tools.machine.forward({ from: { machine: "*", port: 3000 }, to: { machine: "gpu", port: 8000 } })`,
        `return await tools.machine.forward({ from: { machine: "pro", port: 3000 }, to: { machine: "*", port: 8000 } })`,
        `return await tools.machine.forward({ from: { machine: "local", port: 3000 }, to: { machine: "gpu", port: 8000 } })`,
      ]) {
        expect(yield* run(registry, bad)).toContain("machine:")
      }
      expect(assertions).toEqual([])
    }).pipe(Effect.provide(graph)),
  )

  on.effect("copies a machine file to this server in chunks, replacing what was there", () =>
    withTempDir((tmp) => {
      const work = path.join(tmp.path, "work")
      return Effect.gen(function* () {
        yield* Effect.promise(() => fs.mkdir(work, { recursive: true }))
        const out = path.join(tmp.path, "out.bin")
        yield* Effect.promise(() => fs.writeFile(out, "old"))
        const registry = yield* setup("machines")
        const machines = yield* Machines.Service
        const gpu = yield* paired(machines, "gpu", makePeers())
        yield* gpu.files.mkdir("/data")
        const weights = randomBytes(4 * 1024 * 1024 + 512)
        yield* gpu.files.write("/data/weights.bin", weights)
        yield* gpu.files.write("/data/empty.bin", new Uint8Array(0))

        assertions.length = 0
        expect(
          yield* run(
            registry,
            `return await tools.machine.copy({ from: "gpu:/data/weights.bin", to: ${JSON.stringify(out)} })`,
          ),
        ).toContain(slash(out))
        expect(approvals()).toEqual([
          "external_directory gpu:/data/*",
          `external_directory ${slash(path.join(tmp.path, "*"))}`,
          "read gpu:/data/weights.bin",
          `edit ${slash(out)}`,
        ])
        expect(new Uint8Array(yield* Effect.promise(() => fs.readFile(out)))).toEqual(weights)
        expect((yield* gpu.files.read("/data/weights.bin")).bytes).toEqual(weights)

        const empty = path.join(tmp.path, "empty.bin")
        yield* run(
          registry,
          `return await tools.machine.copy({ from: "gpu:/data/empty.bin", to: ${JSON.stringify(empty)} })`,
        )
        expect((yield* Effect.promise(() => fs.stat(empty))).size).toBe(0)
      }).pipe(Effect.provide(makeGraph({ directory: work })))
    }),
  )

  on.effect("streams a machine file through this server in four-megabyte chunks and leaves no temporary file", () => {
    const work = path.join(filesystemRoot, "opencode-machine-chunks")
    const base = Environment.make(Environment.localID, Environment.makeMemoryDriver(), { local: true })
    const writes: Array<{ readonly op: "write" | "append"; readonly bytes: number }> = []
    const environment = {
      ...base,
      files: {
        ...base.files,
        write: (file: string, chunk: Uint8Array) => {
          writes.push({ op: "write", bytes: chunk.byteLength })
          return base.files.write(file, chunk)
        },
        append: (file: string, chunk: Uint8Array) => {
          writes.push({ op: "append", bytes: chunk.byteLength })
          return base.files.append(file, chunk)
        },
      },
    }
    return Effect.gen(function* () {
      yield* environment.files.mkdir(work)
      const registry = yield* setup("machines")
      const machines = yield* Machines.Service
      const gpu = yield* paired(machines, "gpu", makePeers())
      yield* gpu.files.write("/big.bin", new Uint8Array(4 * 1024 * 1024 + 100))
      yield* gpu.files.write("/empty.bin", new Uint8Array(0))

      yield* run(
        registry,
        `return await tools.machine.copy({ from: "gpu:/big.bin", to: ${JSON.stringify(path.join(work, "out.bin"))} })`,
      )
      expect(writes[0]?.op).toBe("write")
      expect(writes.slice(1).every((w) => w.op === "append")).toBe(true)
      expect(writes.every((w) => w.bytes <= 1024 * 1024)).toBe(true)
      expect(writes.reduce((sum, w) => sum + w.bytes, 0)).toBe(4 * 1024 * 1024 + 100)
      expect((yield* environment.files.stat(path.join(work, "out.bin"))).size).toBe(4 * 1024 * 1024 + 100)

      const beforeEmpty = writes.length
      yield* run(
        registry,
        `return await tools.machine.copy({ from: "gpu:/empty.bin", to: ${JSON.stringify(path.join(work, "empty.bin"))} })`,
      )
      expect(writes.slice(beforeEmpty)).toEqual([{ op: "write", bytes: 0 }])
      expect((yield* environment.files.stat(path.join(work, "empty.bin"))).size).toBe(0)
      expect((yield* environment.files.list(work)).every((entry) => !entry.name.startsWith(".opencode-copy-"))).toBe(
        true,
      )
    }).pipe(Effect.provide(makeGraph({ environment, directory: work })))
  })

  on.effect("copies from this server to a machine and moves the source away", () =>
    withTempDir((tmp) => {
      const work = path.join(tmp.path, "work")
      return Effect.gen(function* () {
        yield* Effect.promise(() => fs.mkdir(work, { recursive: true }))
        const source = path.join(tmp.path, "source.bin")
        yield* Effect.promise(() => fs.writeFile(source, "weights"))
        const registry = yield* setup("machines")
        const machines = yield* Machines.Service
        const gpu = yield* paired(machines, "gpu", makePeers())
        yield* gpu.files.mkdir("/srv")

        assertions.length = 0
        yield* run(
          registry,
          `return await tools.machine.copy({ from: ${JSON.stringify(source)}, to: "gpu:/srv/copy.bin" })`,
        )
        expect(approvals()).toEqual([
          `external_directory ${slash(path.join(tmp.path, "*"))}`,
          "external_directory gpu:/srv/*",
          `read ${slash(source)}`,
          "edit gpu:/srv/copy.bin",
        ])
        expect(text((yield* gpu.files.read("/srv/copy.bin")).bytes)).toBe("weights")
        expect(yield* Effect.promise(() => fs.readFile(source, "utf8"))).toBe("weights")

        assertions.length = 0
        yield* run(
          registry,
          `return await tools.machine.move({ from: ${JSON.stringify(source)}, to: "gpu:/srv/moved.bin" })`,
        )
        expect(approvals()).toContain(`edit ${slash(source)}`)
        expect(text((yield* gpu.files.read("/srv/moved.bin")).bytes)).toBe("weights")
        expect(
          yield* Effect.promise(() =>
            fs.stat(source).then(
              () => true,
              () => false,
            ),
          ),
        ).toBe(false)
      }).pipe(Effect.provide(makeGraph({ directory: work })))
    }),
  )

  on.effect("refuses to copy or move within the same machine before asking permission", () =>
    Effect.gen(function* () {
      const registry = yield* setup("machines")
      const machines = yield* Machines.Service
      const gpu = yield* paired(machines, "gpu", makePeers())
      yield* gpu.files.mkdir("/data")
      yield* gpu.files.write("/data/a.bin", bytes("keep"))
      yield* gpu.worker.files.symlink("/data", "/alias")
      assertions.length = 0
      for (const tool of ["copy", "move"]) {
        expect(
          yield* run(
            registry,
            `return await tools.machine.${tool}({ from: "gpu:/data/a.bin", to: "gpu:/alias/a.bin" })`,
          ),
        ).toContain("must be on different machines")
        expect(
          yield* run(
            registry,
            `return await tools.machine.${tool}({ from: "gpu:/data/a.bin", to: "gpu:/data/b.bin" })`,
          ),
        ).toContain("must be on different machines")
      }
      expect(assertions).toEqual([])
      expect(text((yield* gpu.files.read("/data/a.bin")).bytes)).toBe("keep")
    }).pipe(Effect.provide(graph)),
  )

  on.effect("refuses a transfer with both paths on this server before asking permission", () =>
    Effect.gen(function* () {
      const registry = yield* setup("machines")
      assertions.length = 0
      expect(
        yield* run(registry, `return await tools.machine.copy({ from: "/tmp/a.bin", to: "/tmp/b.bin" })`),
      ).toContain("At least one path must be on a machine")
      expect(assertions).toEqual([])
    }).pipe(Effect.provide(graph)),
  )

  on.effect("refuses a transfer through a server with no local filesystem before asking permission", () =>
    Effect.gen(function* () {
      const registry = yield* setup("machines")
      const machines = yield* Machines.Service
      yield* paired(machines, "gpu", makePeers())
      assertions.length = 0
      expect(
        yield* run(registry, `return await tools.machine.copy({ from: "gpu:/a.bin", to: "/tmp/a.bin" })`),
      ).toContain("This server has no local filesystem")
      expect(assertions).toEqual([])
    }).pipe(Effect.provide(makeGraph({ environment: Environment.bare() }))),
  )

  on.effect("refuses a directory source, a directory destination and a missing destination directory", () =>
    withTempDir((tmp) => {
      const work = path.join(tmp.path, "work")
      return Effect.gen(function* () {
        yield* Effect.promise(() => fs.mkdir(work, { recursive: true }))
        const localFile = path.join(tmp.path, "local.bin")
        const localDir = path.join(tmp.path, "local-dir")
        yield* Effect.promise(() => fs.writeFile(localFile, "weights"))
        yield* Effect.promise(() => fs.mkdir(localDir, { recursive: true }))

        const registry = yield* setup("machines")
        const machines = yield* Machines.Service
        const gpu = yield* paired(machines, "gpu", makePeers())
        yield* gpu.files.mkdir("/data")
        yield* gpu.files.mkdir("/data/dir")
        yield* gpu.files.mkdir("/srv")
        yield* gpu.files.write("/data/a.bin", bytes("weights"))

        expect(
          yield* run(
            registry,
            `return await tools.machine.copy({ from: "gpu:/data/dir", to: ${JSON.stringify(path.join(tmp.path, "out.bin"))} })`,
          ),
        ).toContain("Source gpu:/data/dir is a directory, not a file")
        expect(
          yield* run(
            registry,
            `return await tools.machine.copy({ from: ${JSON.stringify(localFile)}, to: "gpu:/data/dir" })`,
          ),
        ).toContain("Destination gpu:/data/dir is a directory, not a file")
        expect(
          yield* run(
            registry,
            `return await tools.machine.copy({ from: "gpu:/data/a.bin", to: ${JSON.stringify(localDir)} })`,
          ),
        ).toContain("is a directory, not a file")
        expect(
          yield* run(
            registry,
            `return await tools.machine.copy({ from: ${JSON.stringify(localFile)}, to: "gpu:/missing/out.bin" })`,
          ),
        ).toContain("Destination directory for gpu:/missing/out.bin does not exist")
        expect(yield* gpu.files.list("/srv")).toEqual([])
        expect((yield* gpu.files.list("/data")).map((entry) => entry.name).toSorted()).toEqual(["a.bin", "dir"])
      }).pipe(Effect.provide(makeGraph({ directory: work })))
    }),
  )

  on.effect("leaves the destination and no temporary file behind when the stream fails", () => {
    const work = path.join(filesystemRoot, "opencode-machine-failure")
    const base = Environment.make(Environment.localID, Environment.makeMemoryDriver(), { local: true })
    const source = path.join(work, "big.bin")
    const environment = {
      ...base,
      files: {
        ...base.files,
        read: (file: string, range?: { offset: number; length: number }) =>
          range !== undefined && range.offset > 0
            ? Effect.fail(new Environment.Failed({ path: file, cause: new Error("connection dropped") }))
            : base.files.read(file, range),
      },
    }
    return Effect.gen(function* () {
      yield* environment.files.write(source, new Uint8Array(4 * 1024 * 1024 + 10))
      const registry = yield* setup("machines")
      const machines = yield* Machines.Service
      const gpu = yield* paired(machines, "gpu", makePeers())
      yield* gpu.files.write("/out.bin", bytes("old"))

      expect(
        yield* run(
          registry,
          `return await tools.machine.copy({ from: ${JSON.stringify(source)}, to: "gpu:/out.bin" })`,
        ),
      ).toContain("Unable to copy")
      expect(text((yield* gpu.files.read("/out.bin")).bytes)).toBe("old")
      expect((yield* gpu.files.list("/")).map((entry) => entry.name)).toEqual(["out.bin"])
    }).pipe(Effect.provide(makeGraph({ environment, directory: work })))
  })

  on.effect("preserves existing local file permissions on overwrite and uses default umask for new files", () =>
    withTempDir((tmp) => {
      if (process.platform === "win32") return Effect.void
      const work = path.join(tmp.path, "work")
      return Effect.gen(function* () {
        yield* Effect.promise(() => fs.mkdir(work, { recursive: true }))
        const secret = path.join(tmp.path, "secret.key")
        const script = path.join(tmp.path, "run.sh")
        const fresh = path.join(tmp.path, "fresh.bin")
        const baseline = path.join(tmp.path, "baseline.bin")
        yield* Effect.promise(async () => {
          await fs.writeFile(secret, "old", { mode: 0o600 })
          await fs.chmod(secret, 0o600)
          await fs.writeFile(script, "#!/bin/sh", { mode: 0o755 })
          await fs.chmod(script, 0o755)
          await fs.writeFile(baseline, "default-umask")
        })
        const registry = yield* setup("machines")
        const machines = yield* Machines.Service
        const gpu = yield* paired(machines, "gpu", makePeers())
        yield* gpu.files.write("/payload.bin", bytes("updated"))

        yield* run(
          registry,
          `return await tools.machine.copy({ from: "gpu:/payload.bin", to: ${JSON.stringify(secret)} })`,
        )
        yield* run(
          registry,
          `return await tools.machine.copy({ from: "gpu:/payload.bin", to: ${JSON.stringify(script)} })`,
        )
        yield* run(
          registry,
          `return await tools.machine.copy({ from: "gpu:/payload.bin", to: ${JSON.stringify(fresh)} })`,
        )

        const defaultMode = (yield* Effect.promise(() => fs.stat(baseline))).mode & 0o777
        expect((yield* Effect.promise(() => fs.stat(secret))).mode & 0o777).toBe(0o600)
        expect((yield* Effect.promise(() => fs.stat(script))).mode & 0o777).toBe(0o755)
        expect((yield* Effect.promise(() => fs.stat(fresh))).mode & 0o777).toBe(defaultMode)
      }).pipe(Effect.provide(makeGraph({ directory: work })))
    }),
  )

  on.effect(
    "waits for an in-flight write or append to settle before removing the temporary file on interruption",
    () => {
      const work = path.join(filesystemRoot, "opencode-machine-interrupt")
      const base = Environment.make(Environment.localID, Environment.makeMemoryDriver(), { local: true })
      return Effect.gen(function* () {
        for (const stage of ["write", "append"] as const) {
          const entered = yield* Deferred.make<void>()
          const release = yield* Deferred.make<void>()
          const order: string[] = []
          const environment = {
            ...base,
            files: {
              ...base.files,
              write: (file: string, chunk: Uint8Array) =>
                stage === "write" && file.includes(".opencode-copy-")
                  ? Deferred.succeed(entered, undefined).pipe(
                      Effect.andThen(Deferred.await(release)),
                      Effect.andThen(base.files.write(file, chunk)),
                      Effect.tap(() => Effect.sync(() => void order.push("write-done"))),
                    )
                  : base.files.write(file, chunk),
              append: (file: string, chunk: Uint8Array) =>
                stage === "append" && file.includes(".opencode-copy-")
                  ? Deferred.succeed(entered, undefined).pipe(
                      Effect.andThen(Deferred.await(release)),
                      Effect.andThen(base.files.append(file, chunk)),
                      Effect.tap(() => Effect.sync(() => void order.push("append-done"))),
                    )
                  : base.files.append(file, chunk),
              remove: (file: string) =>
                base.files.remove(file).pipe(
                  Effect.tap(() =>
                    Effect.sync(() => {
                      if (file.includes(".opencode-copy-")) order.push("remove")
                    }),
                  ),
                ),
            },
          }
          yield* Effect.gen(function* () {
            yield* environment.files.mkdir(work)
            const registry = yield* setup("machines")
            const machines = yield* Machines.Service
            const gpu = yield* paired(machines, "gpu", makePeers())
            yield* gpu.files.write("/big.bin", new Uint8Array(4 * 1024 * 1024 + 10))
            const dest = path.join(work, `out-${stage}.bin`)
            yield* environment.files.write(dest, bytes("keep"))

            const copy = yield* Effect.forkChild(copyCall(registry, "gpu:/big.bin", dest, "call-machine-interrupt"), {
              startImmediately: true,
            })
            yield* Deferred.await(entered)
            const interrupting = yield* Effect.forkChild(Fiber.interrupt(copy), { startImmediately: true })
            yield* Effect.yieldNow
            yield* Deferred.succeed(release, undefined)
            yield* Fiber.join(interrupting)

            expect(order).toEqual([`${stage}-done`, "remove"])
            expect(text((yield* environment.files.read(dest)).bytes)).toBe("keep")
            expect(
              (yield* environment.files.list(work)).every((entry) => !entry.name.startsWith(".opencode-copy-")),
            ).toBe(true)
          }).pipe(Effect.provide(makeGraph({ environment, directory: work })))
        }
      })
    },
  )

  on.effect("registers no machine tools inside a workspace sandbox Location", () =>
    Effect.gen(function* () {
      const registry = yield* setup("machines")
      expect(yield* registry.list()).toEqual([])
      expect(yield* paths(registry)).toEqual([])
    }).pipe(
      Effect.provide(
        makeGraph({
          environment: Environment.workspace(Workspace.ID.make("wrk_sandbox"), Environment.makeMemoryDriver()),
        }),
      ),
    ),
  )

  on.effect("still registers machine tools on a bare server Location", () =>
    Effect.gen(function* () {
      const registry = yield* setup("machines")
      expect(yield* paths(registry)).toEqual([
        "machine.copy",
        "machine.forward",
        "machine.list",
        "machine.move",
        "machine.unforward",
      ])
    }).pipe(Effect.provide(makeGraph({ environment: Environment.bare() }))),
  )

  const relayedDescribe =
    (rtt = 180): NonNullable<Machine.Connection["describe"]> =>
    () => ({ type: "iroh", route: { path: "relayed", rtt } })
  const makePayload = (size: number) => new Uint8Array(size).map((_, index) => index % 251)

  const expectConcurrentUploads = (input: {
    readonly dir: string
    readonly payloadBytes: number
    readonly customRelays?: boolean
    readonly firstDescribe: NonNullable<Machine.Connection["describe"]>
    readonly secondDescribe: NonNullable<Machine.Connection["describe"]>
    readonly expectedChunks: number[]
  }) => {
    const work = path.join(filesystemRoot, input.dir)
    const base = Environment.make(Environment.localID, Environment.makeMemoryDriver(), { local: true })
    return Effect.gen(function* () {
      yield* base.files.mkdir(work)
      const payload = makePayload(input.payloadBytes)
      const source = path.join(work, "payload.bin")
      yield* base.files.write(source, payload)
      const registry = yield* setup("machines")
      const machines = yield* Machines.Service
      if (input.customRelays) machines.configureRelays("custom")
      const gpuEntered = yield* Deferred.make<void>()
      const proEntered = yield* Deferred.make<void>()
      const release = yield* Deferred.make<void>()
      const gpuWrites: number[] = []
      const proWrites: number[] = []
      const gpu = yield* paired(machines, "gpu", undefined, {
        describe: input.firstDescribe,
        writes: gpuWrites,
        gate: { entered: gpuEntered, release },
      })
      const pro = yield* paired(machines, "pro", undefined, {
        describe: input.secondDescribe,
        writes: proWrites,
        gate: { entered: proEntered, release },
      })
      yield* gpu.files.mkdir("/out")
      yield* pro.files.mkdir("/out")

      const copyGpu = yield* Effect.forkChild(copyCall(registry, source, "gpu:/out/a.bin", "call-gpu"), {
        startImmediately: true,
      })
      const copyPro = yield* Effect.forkChild(copyCall(registry, source, "pro:/out/b.bin", "call-pro"), {
        startImmediately: true,
      })
      // Both chunks overlap in flight before either is released.
      yield* Deferred.await(gpuEntered)
      yield* Deferred.await(proEntered)
      yield* Deferred.succeed(release, undefined)
      yield* Fiber.join(copyGpu)
      yield* Fiber.join(copyPro)

      expect(gpuWrites).toEqual(input.expectedChunks)
      expect(proWrites).toEqual(input.expectedChunks)
      expect((yield* gpu.files.read("/out/a.bin")).bytes).toEqual(payload)
      expect((yield* pro.files.read("/out/b.bin")).bytes).toEqual(payload)
    }).pipe(Effect.provide(makeGraph({ environment: base, directory: work })))
  }

  on.effect("uses 64 KiB chunks and home-global serialization when copying to relayed Iroh machines", () => {
    const work = path.join(filesystemRoot, "opencode-machine-relay-governor")
    const base = Environment.make(Environment.localID, Environment.makeMemoryDriver(), { local: true })
    const source = path.join(work, "payload.bin")
    const proChunkRead = Deferred.makeUnsafe<void>()
    let sourceReads = 0
    const environment = {
      ...base,
      files: {
        ...base.files,
        read: (file: string, range?: { readonly offset: number; readonly length: number }) =>
          base.files.read(file, range).pipe(
            Effect.tap(() => {
              // 1st read is copyGpu chunk 0; 2nd read is copyPro chunk 0 right before entering transferPolicy.gateWrite.
              if (file === source && ++sourceReads === 2) Deferred.doneUnsafe(proChunkRead, Effect.void)
              return Effect.void
            }),
          ),
      },
    }
    return Effect.gen(function* () {
      yield* base.files.mkdir(work)
      const payload = makePayload(150_000)
      yield* base.files.write(source, payload)

      const registry = yield* setup("machines")
      const machines = yield* Machines.Service
      const gpuEntered = yield* Deferred.make<void>()
      const releaseGpu = yield* Deferred.make<void>()
      const gpuWriteSizes: number[] = []
      const proWriteSizes: number[] = []

      const relayed = relayedDescribe(180)
      const gpu = yield* paired(machines, "gpu", undefined, {
        describe: relayed,
        writes: gpuWriteSizes,
        gate: { entered: gpuEntered, release: releaseGpu },
      })
      const pro = yield* paired(machines, "pro", undefined, { describe: relayed, writes: proWriteSizes })
      yield* gpu.files.mkdir("/out")
      yield* pro.files.mkdir("/out")

      const copyGpu = yield* Effect.forkChild(copyCall(registry, source, "gpu:/out/a.bin", "call-relay-gpu"), {
        startImmediately: true,
      })
      yield* Deferred.await(gpuEntered)

      // Start a second copy to a different relayed machine while gpu's first chunk is still in flight.
      const copyPro = yield* Effect.forkChild(copyCall(registry, source, "pro:/out/b.bin", "call-relay-pro"), {
        startImmediately: true,
      })
      // Wait until copyPro reads its first chunk, then let its fiber run all the way up to the relay gate.
      yield* Deferred.await(proChunkRead)
      yield* drain
      // Without the home-global relay gate, copyPro's in-memory write would already have entered proWriteSizes.
      expect(proWriteSizes).toEqual([])

      yield* Deferred.succeed(releaseGpu, undefined)
      yield* Fiber.join(copyGpu)
      yield* Fiber.join(copyPro)

      expect(gpuWriteSizes).toEqual([64 * 1024, 64 * 1024, 150_000 - 128 * 1024])
      expect(proWriteSizes).toEqual([64 * 1024, 64 * 1024, 150_000 - 128 * 1024])
      expect((yield* gpu.files.read("/out/a.bin")).bytes).toEqual(payload)
      expect((yield* pro.files.read("/out/b.bin")).bytes).toEqual(payload)
    }).pipe(Effect.provide(makeGraph({ environment, directory: work })))
  })

  on.effect("uses 256 KiB chunks and allows concurrent relayed uploads when custom relays are configured", () =>
    expectConcurrentUploads({
      dir: "opencode-machine-custom-relay-copy",
      payloadBytes: 300_000,
      customRelays: true,
      firstDescribe: relayedDescribe(40),
      secondDescribe: relayedDescribe(40),
      expectedChunks: [256 * 1024, 300_000 - 256 * 1024],
    }),
  )

  on.effect("uses 64 KiB chunks when copying from a relayed Iroh source to this server", () => {
    const work = path.join(filesystemRoot, "opencode-machine-relayed-source-copy")
    const base = Environment.make(Environment.localID, Environment.makeMemoryDriver(), { local: true })
    const localWrites: number[] = []
    const environment = {
      ...base,
      files: {
        ...base.files,
        write: (file: string, chunk: Uint8Array) => {
          localWrites.push(chunk.byteLength)
          return base.files.write(file, chunk)
        },
        append: (file: string, chunk: Uint8Array) => {
          localWrites.push(chunk.byteLength)
          return base.files.append(file, chunk)
        },
      },
    }
    return Effect.gen(function* () {
      yield* environment.files.mkdir(work)
      const payload = makePayload(150_000)
      const registry = yield* setup("machines")
      const machines = yield* Machines.Service
      const gpu = yield* paired(machines, "gpu", makePeers(), { describe: relayedDescribe(180) })
      yield* gpu.files.mkdir("/src")
      yield* gpu.files.write("/src/payload.bin", payload)

      const dest = path.join(work, "out.bin")
      yield* run(
        registry,
        `return await tools.machine.copy({ from: "gpu:/src/payload.bin", to: ${JSON.stringify(dest)} })`,
      )

      const readLengths = gpu.worker.received.flatMap((message) =>
        message.type === "fs" && message.call === "read" && message.path === "/src/payload.bin" && message.range
          ? [message.range.length]
          : [],
      )
      expect(readLengths).toEqual([64 * 1024, 64 * 1024, 64 * 1024])
      expect(localWrites).toEqual([64 * 1024, 64 * 1024, 150_000 - 128 * 1024])
      expect((yield* environment.files.read(dest)).bytes).toEqual(payload)
    }).pipe(Effect.provide(makeGraph({ environment, directory: work })))
  })

  on.effect("keeps 4 MiB chunks and parallel copies untouched on direct Iroh and WebSocket links", () =>
    expectConcurrentUploads({
      dir: "opencode-machine-direct-copy",
      payloadBytes: 150_000,
      firstDescribe: () => ({ type: "iroh", route: { path: "direct", rtt: 12 } }),
      secondDescribe: () => ({ type: "websocket" }),
      expectedChunks: [150_000],
    }),
  )

  on.effect("re-evaluates chunkBytes per chunk when a link switches between relayed and direct mid-copy", () => {
    const work = path.join(filesystemRoot, "opencode-machine-relay-failover-copy")
    const base = Environment.make(Environment.localID, Environment.makeMemoryDriver(), { local: true })
    const source = path.join(work, "payload.bin")
    let pathMode: "relayed" | "direct" = "relayed"
    let reads = 0
    const environment = {
      ...base,
      files: {
        ...base.files,
        read: (file: string, range?: { readonly offset: number; readonly length: number }) =>
          base.files.read(file, range).pipe(
            Effect.tap(() => {
              if (file === source && ++reads === 1) pathMode = "direct"
              return Effect.void
            }),
          ),
      },
    }
    return Effect.gen(function* () {
      yield* base.files.mkdir(work)
      const payload = makePayload(200_000)
      yield* base.files.write(source, payload)

      const registry = yield* setup("machines")
      const machines = yield* Machines.Service
      const gpuWrites: number[] = []
      const gpu = yield* paired(machines, "gpu", undefined, {
        describe: () => ({ type: "iroh", route: { path: pathMode, rtt: pathMode === "relayed" ? 180 : 12 } }),
        writes: gpuWrites,
      })
      yield* gpu.files.mkdir("/out")

      yield* copyCall(registry, source, "gpu:/out/failover.bin", "call-failover")

      expect(gpuWrites).toEqual([64 * 1024, 200_000 - 64 * 1024])
      expect((yield* gpu.files.read("/out/failover.bin")).bytes).toEqual(payload)
    }).pipe(Effect.provide(makeGraph({ environment, directory: work })))
  })

  on.effect("shrinks readAhead chunks when a direct download fails over to relayed mid-copy", () => {
    const work = path.join(filesystemRoot, "opencode-machine-download-failover-copy")
    const base = Environment.make(Environment.localID, Environment.makeMemoryDriver(), { local: true })
    let pathMode: "relayed" | "direct" = "direct"
    const writtenChunks: number[] = []
    const environment = {
      ...base,
      files: {
        ...base.files,
        write: (file: string, bytes: Uint8Array) => {
          writtenChunks.push(bytes.length)
          pathMode = "relayed"
          return base.files.write(file, bytes)
        },
        append: (file: string, bytes: Uint8Array) => {
          writtenChunks.push(bytes.length)
          return base.files.append(file, bytes)
        },
      },
    }
    return Effect.gen(function* () {
      yield* base.files.mkdir(work)
      const payload = makePayload(2 * 1024 * 1024)
      const registry = yield* setup("machines")
      const machines = yield* Machines.Service
      const gpu = yield* paired(machines, "gpu", undefined, {
        describe: () => ({ type: "iroh", route: { path: pathMode, rtt: pathMode === "relayed" ? 180 : 12 } }),
      })
      yield* gpu.files.mkdir("/src")
      yield* gpu.files.write("/src/big.bin", payload)

      const dest = path.join(work, "big.bin")
      yield* copyCall(registry, "gpu:/src/big.bin", dest, "call-download-failover")

      expect(writtenChunks.at(-1)).toBeLessThanOrEqual(64 * 1024)
      expect((yield* base.files.read(dest)).bytes).toEqual(payload)
    }).pipe(Effect.provide(makeGraph({ environment, directory: work })))
  })
})
