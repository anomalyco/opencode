import { expect } from "bun:test"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Database } from "@opencode/core/database/database"
import { Environment } from "@opencode/core/environment/index"
import { Identity } from "@opencode/core/machine/identity"
import { Machine } from "@opencode/core/machine/index"
import { Machines } from "@opencode/core/machine/machines"
import { Global } from "@opencode/util/global"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Devices, DeviceTable } from "@opencode/core/device/index"
import { randomBytes } from "node:crypto"
import path from "node:path"
import { Cause, Context, Deferred, Effect, Fiber, Layer, PlatformError, Queue, Schema, Stream } from "effect"
import { ChildProcess } from "effect/process"
import { enrollWorker, makeWorker } from "./fixture/machine-worker"
import { tmpdirScoped } from "./fixture/tmpdir"
import { it, testEffect } from "./lib/effect"

const machineID = (name: string) => Environment.ID.make(name)
const bytes = (value: string) => new TextEncoder().encode(value)
const text = (value: Uint8Array) => new TextDecoder().decode(value)
const cause = (error: PlatformError.PlatformError) => error.reason.cause

const dial = (machines: Machines.Interface, id: Environment.ID) =>
  makeWorker({ connect: (connection) => machines.connect(id, connection) })

const connection = (os: string, arch: string) =>
  Effect.map(Queue.unbounded<Exclude<Machine.FromWorker, Machine.Hello>, Cause.Done>(), (queue) => ({
    hello: {
      type: "hello" as const,
      protocol: 5 as const,
      os,
      arch,
      home: "/home/worker",
      instance: Machine.Instance.make(crypto.randomUUID()),
      processes: [],
    },
    send: () => {},
    messages: Stream.fromQueue(queue),
  }))

const tempGlobal = (directory: string) =>
  Global.node.replace(
    Global.layerWith({
      data: directory,
      cache: directory,
      config: directory,
      state: directory,
      tmp: directory,
      bin: directory,
      log: directory,
      repos: directory,
    }),
  )

const buildLayers = (directory: string, replacements: LayerNode.Replacements) =>
  AppNodeBuilder.build(LayerNode.group([Database.node, Devices.node, Machines.node, Identity.node]), [
    tempGlobal(directory),
    ...replacements,
  ])

const tempLayers = (directory: string) =>
  buildLayers(directory, [Database.node.replace(Database.configured({ path: path.join(directory, "opencode.db") }))])

const service = testEffect(AppNodeBuilder.build(LayerNode.group([Database.node, Devices.node, Machines.node])))

service.effect("lists an enrolled machine and gives its environment while it is offline", () =>
  Effect.gen(function* () {
    const machines = yield* Machines.Service
    const id = yield* enrollWorker("gpu")
    expect(id).toBe(machineID("gpu"))
    expect(yield* machines.list()).toEqual([Machines.Info.make({ id, status: { type: "offline" } })])
    expect((yield* machines.get(id)).id).toBe(id)
  }),
)

service.effect("makes a known machine online with its hello and serves its files", () =>
  Effect.gen(function* () {
    const machines = yield* Machines.Service
    const id = yield* enrollWorker("gpu")
    const worker = yield* dial(machines, id)
    yield* worker.restore
    expect(yield* machines.list()).toEqual([
      Machines.Info.make({ id, status: { type: "online", os: "linux", arch: "x64" } }),
    ])
    const environment = yield* machines.get(id)
    yield* environment.files.write("/work/note.txt", bytes("hello"))
    expect(text((yield* environment.files.read("/work/note.txt")).bytes)).toBe("hello")
  }),
)

service.effect("reports the worker's version", () =>
  Effect.gen(function* () {
    const machines = yield* Machines.Service
    const id = yield* enrollWorker("gpu")
    const worker = yield* makeWorker({ connect: (connection) => machines.connect(id, connection) }, {
      os: "linux",
      home: "/home/worker",
      version: "0.1.0",
    })
    yield* worker.restore
    expect(yield* machines.list()).toEqual([
      Machines.Info.make({ id, status: { type: "online", os: "linux", arch: "x64", version: "0.1.0" } }),
    ])
  }),
)

service.effect("takes a machine offline when its connection is lost", () =>
  Effect.gen(function* () {
    const machines = yield* Machines.Service
    const id = yield* enrollWorker("gpu")
    const worker = yield* dial(machines, id)
    yield* worker.restore
    expect((yield* machines.list())[0]?.status.type).toBe("online")
    yield* worker.cut
    expect(yield* machines.list()).toEqual([Machines.Info.make({ id, status: { type: "offline" } })])
  }),
)

service.effect("serves the newer of two connections and keeps it when the first one ends", () =>
  Effect.gen(function* () {
    const machines = yield* Machines.Service
    const id = yield* enrollWorker("gpu")
    const first = yield* Effect.forkChild(machines.connect(id, yield* connection("darwin", "arm64")), {
      startImmediately: true,
    })
    expect(yield* machines.list()).toEqual([
      Machines.Info.make({ id, status: { type: "online", os: "darwin", arch: "arm64" } }),
    ])
    const second = yield* Effect.forkChild(machines.connect(id, yield* connection("linux", "x64")), {
      startImmediately: true,
    })
    expect(yield* machines.list()).toEqual([
      Machines.Info.make({ id, status: { type: "online", os: "linux", arch: "x64" } }),
    ])
    yield* Fiber.interrupt(first)
    expect(yield* machines.list()).toEqual([
      Machines.Info.make({ id, status: { type: "online", os: "linux", arch: "x64" } }),
    ])
    yield* Fiber.interrupt(second)
    expect(yield* machines.list()).toEqual([Machines.Info.make({ id, status: { type: "offline" } })])
  }),
)

service.effect("refuses a connection for a machine it does not know and serves nothing", () =>
  Effect.gen(function* () {
    const machines = yield* Machines.Service
    const id = yield* enrollWorker("gpu")
    const sent: Machine.ToWorker[] = []
    const error = yield* machines
      .connect(machineID("ghost"), {
        hello: {
          type: "hello",
          protocol: 5,
          os: "linux",
          arch: "x64",
          home: "/home/ghost",
          instance: Machine.Instance.make("ghost"),
          processes: [],
        },
        send: (message) => sent.push(message),
        messages: Stream.fromQueue(yield* Queue.unbounded<Exclude<Machine.FromWorker, Machine.Hello>, Cause.Done>()),
      })
      .pipe(Effect.flip)
    expect(error).toBeInstanceOf(Machines.NotFound)
    expect(error.message).toBe('No machine named "ghost".')
    expect(sent).toEqual([])
    expect(yield* machines.list()).toEqual([Machines.Info.make({ id, status: { type: "offline" } })])
  }),
)

service.effect("keeps a second machine online and usable when the first goes away", () =>
  Effect.gen(function* () {
    const machines = yield* Machines.Service
    const gpu = yield* enrollWorker("gpu")
    const box = yield* enrollWorker("box")
    const first = yield* dial(machines, gpu)
    const second = yield* dial(machines, box)
    yield* first.restore
    yield* second.restore
    const environment = yield* machines.get(box)
    yield* environment.files.write("/work/box.txt", bytes("box"))
    expect(yield* machines.list()).toEqual([
      Machines.Info.make({ id: box, status: { type: "online", os: "linux", arch: "x64" } }),
      Machines.Info.make({ id: gpu, status: { type: "online", os: "linux", arch: "x64" } }),
    ])
    yield* first.cut
    expect((yield* machines.list()).map((machine) => [machine.id, machine.status.type])).toEqual([
      [box, "online"],
      [gpu, "offline"],
    ])
    expect(text((yield* environment.files.read("/work/box.txt")).bytes)).toBe("box")
    expect(yield* (yield* machines.get(gpu)).files.stat("/work").pipe(Effect.flip)).toMatchObject({
      cause: expect.any(Machine.NotSent),
    })
  }),
)

service.effect("removing a connected machine ends its connection and forgets it", () =>
  Effect.gen(function* () {
    const machines = yield* Machines.Service
    const devices = yield* Devices.Service
    const id = yield* enrollWorker("gpu")
    const environment = yield* machines.get(id)
    const worker = yield* dial(machines, id)
    yield* worker.restore
    worker.drop("home", "fs")
    const waiting = yield* Effect.forkChild(environment.files.stat("/work"), { startImmediately: true })
    yield* devices.remove(id)
    const lost = yield* Fiber.join(waiting).pipe(Effect.flip)
    expect(lost._tag === "Environment.Failed" && lost.cause).toBeInstanceOf(Machine.Unknown)
    const later = yield* environment.files.stat("/work").pipe(Effect.flip)
    expect(later._tag === "Environment.Failed" && later.cause).toBeInstanceOf(Machine.NotSent)
    expect(yield* machines.get(id).pipe(Effect.flip)).toBeInstanceOf(Machines.NotFound)
    expect(yield* machines.list()).toEqual([])
    yield* worker.cut
  }),
)

service.effect("removing a machine fails a running process at once", () =>
  Effect.gen(function* () {
    const machines = yield* Machines.Service
    const devices = yield* Devices.Service
    const id = yield* enrollWorker("gpu")
    const environment = yield* machines.get(id)
    const worker = yield* dial(machines, id)
    yield* worker.restore
    const handle = yield* environment.spawner.spawn(ChildProcess.make("/bin/sh", ["-c", "make"], { cwd: "/work" }))
    yield* worker.runs[0].print("partial")
    yield* devices.remove(id)
    const exit = yield* handle.exitCode.pipe(Effect.flip)
    expect(cause(exit)).toBeInstanceOf(Machines.NotFound)
    expect(String(cause(exit))).toContain('No machine named "gpu".')
    const output = yield* Stream.runDrain(handle.all).pipe(Effect.flip)
    expect(cause(output)).toBeInstanceOf(Machines.NotFound)
    yield* handle.kill()
  }),
)

it.effect("validates machine names with Machines.Name", () =>
  Effect.sync(() => {
    for (const name of ["", "x", "Gpu", "9gpu", "gpu_1", "local", "g".repeat(64)]) {
      expect(Schema.is(Machines.Name)(name)).toBe(false)
    }
    expect(Schema.is(Machines.Name)("gpu-2")).toBe(true)
    expect(Schema.is(Machines.Name)("g".repeat(63))).toBe(true)
  }),
)

it.effect("keeps known machines across a service rebuild and keeps live state in memory only", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const layers = tempLayers(tmp.path)
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const id = yield* enrollWorker("gpu")
        const worker = yield* dial(machines, id)
        yield* worker.restore
        expect((yield* machines.list())[0]?.status.type).toBe("online")
      }),
    ).pipe(Effect.provide(layers, { local: true }))
    yield* Effect.gen(function* () {
      const machines = yield* Machines.Service
      const id = machineID("gpu")
      expect(yield* machines.list()).toEqual([Machines.Info.make({ id, status: { type: "offline" } })])
      expect((yield* machines.get(id)).id).toBe(id)
    }).pipe(Effect.provide(layers, { local: true }))
  }),
)

it.effect("reports a machine another process added to the same database", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const firstCtx = yield* Layer.build(tempLayers(tmp.path))
        const firstDevices = Context.get(firstCtx, Devices.Service)
        // The second process loaded the empty table before the first one enrolled the machine.
        const second = Context.get(yield* Layer.build(tempLayers(tmp.path)), Machines.Service)
        const id = machineID("gpu")
        yield* firstDevices.enrollP2pDevice({ role: "worker", key: randomBytes(32), fixedWorkerName: id })
        expect(yield* second.list()).toEqual([Machines.Info.make({ id, status: { type: "offline" } })])
        expect((yield* second.get(id)).id).toBe(id)
      }),
    )
  }),
)

it.effect("disconnects a machine whose key is replaced", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const devices = yield* Devices.Service
        const gpuClient = yield* devices.createTokenClient({ name: "gpu" })
        const gpuKey = randomBytes(32)
        const gpuLinked = yield* devices.linkWorker({ deviceId: gpuClient.device.id, key: gpuKey, name: "gpu" })
        const gpuId = machineID(gpuLinked.workerId)
        const gpuWorker = yield* makeWorker({ connect: (connection) => machines.connect(gpuId, connection) })
        yield* gpuWorker.restore
        expect((yield* machines.list()).find((machine) => machine.id === gpuId)?.status).toMatchObject({
          type: "online",
        })

        const replacement = randomBytes(32)
        yield* devices.linkWorker({ deviceId: gpuClient.device.id, key: replacement })

        expect((yield* machines.list()).find((machine) => machine.id === gpuId)?.status).toEqual({ type: "offline" })
        expect(yield* machines.identify(gpuKey).pipe(Effect.flip)).toBeInstanceOf(Machines.UnknownKey)
        expect(yield* machines.identify(replacement)).toBe(gpuId)

        const restarted = yield* makeWorker({ connect: (connection) => machines.connect(gpuId, connection) })
        yield* restarted.restore
        expect((yield* machines.list()).find((machine) => machine.id === gpuId)?.status).toMatchObject({
          type: "online",
        })
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("sees a key another process paired directly in SQLite and refuses pairing it to another name", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const devices = yield* Devices.Service
        const db = (yield* Database.Service).db
        const key = new Uint8Array(32).fill(9)
        yield* db
          .insert(DeviceTable)
          .values({
            id: Devices.generateDeviceId(),
            worker_name: machineID("box"),
            worker_key: Buffer.from(key).toString("base64url"),
            time_created: 0,
          })
          .run()
          .pipe(Effect.orDie)
        expect(
          yield* devices.enrollP2pDevice({ role: "worker", key, fixedWorkerName: "gpu" }).pipe(Effect.flip),
        ).toBeInstanceOf(Devices.KeyAlreadyPaired)
        expect(yield* machines.identify(key)).toBe(machineID("box"))
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("computes pure relayPolicy throughput and concurrency limits for direct and relayed links", () =>
  Effect.sync(() => {
    expect(Machines.relayPolicy(false)).toEqual({ chunkBytes: 4 * 1024 * 1024, permits: undefined })
    expect(Machines.relayPolicy(true)).toEqual({ chunkBytes: 256 * 1024, permits: 4 })
  }),
)

it.effect("applies transferPolicy symmetrically for chunkBytes and read/write gates, and re-evaluates on failover", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const gpu = yield* enrollWorker("gpu")
        const pro = yield* enrollWorker("pro")
        const routes = new Map<Environment.ID, "direct" | "relayed">([
          [gpu, "relayed"],
          [pro, "direct"],
        ])
        const connectWithRoute = (id: Environment.ID) =>
          Effect.gen(function* () {
            const replies = yield* Queue.unbounded<Exclude<Machine.FromWorker, Machine.Hello>, Cause.Done>()
            yield* Effect.forkChild(
              machines.connect(id, {
                hello: {
                  type: "hello",
                  protocol: 5,
                  os: "linux",
                  arch: "x64",
                  home: "/home/worker",
                  instance: Machine.Instance.make(crypto.randomUUID()),
                  processes: [],
                },
                send: () => {},
                messages: Stream.fromQueue(replies),
                describe: () => ({ type: "p2p", route: { path: routes.get(id) ?? "direct", rtt: 120 } }),
              }),
              { startImmediately: true },
            )
            while (!(yield* Effect.match(machines.ready(id), { onFailure: () => false, onSuccess: () => true }))) {
              yield* Effect.yieldNow
            }
            return replies
          })

        yield* connectWithRoute(gpu)
        yield* connectWithRoute(pro)

        const fromRelayed = machines.transferPolicy({ source: gpu })
        const toRelayed = machines.transferPolicy({ target: gpu })
        const relayedToDirect = machines.transferPolicy({ source: gpu, target: pro })
        const directToRelayed = machines.transferPolicy({ source: pro, target: gpu })
        const directOnly = machines.transferPolicy({ source: pro, target: pro })
        const localOnly = machines.transferPolicy({})

        expect(fromRelayed.chunkBytes()).toBe(256 * 1024)
        expect(toRelayed.chunkBytes()).toBe(256 * 1024)
        expect(relayedToDirect.chunkBytes()).toBe(256 * 1024)
        expect(directToRelayed.chunkBytes()).toBe(256 * 1024)
        expect(directOnly.chunkBytes()).toBe(4 * 1024 * 1024)
        expect(localOnly.chunkBytes()).toBe(4 * 1024 * 1024)

        // Home-global 4-permit write gate on relayed links; direct or local targets pass through unthrottled.
        const releaseWrites = yield* Deferred.make<void>()
        const entered = yield* Effect.forEach([0, 1, 2, 3], () => Deferred.make<void>())
        let fifthEntered = false
        let localWriteRan = false
        let directWriteRan = false
        const holders = yield* Effect.forEach(entered, (gate) =>
          Effect.forkChild(
            toRelayed.gateWrite(Deferred.succeed(gate, undefined).pipe(Effect.andThen(Deferred.await(releaseWrites)))),
            { startImmediately: true },
          ),
        )
        yield* Effect.forEach(entered, (gate) => Deferred.await(gate))

        routes.set(pro, "relayed")
        const toPro = machines.transferPolicy({ target: pro })
        const fifth = yield* Effect.forkChild(
          toPro.gateWrite(Effect.sync(() => void (fifthEntered = true))),
          { startImmediately: true },
        )
        yield* Effect.yieldNow
        expect(fifthEntered).toBe(false)

        // A relayed source writing to local disk (no target machine) is not blocked by the upload gate.
        yield* fromRelayed.gateWrite(Effect.sync(() => void (localWriteRan = true)))
        expect(localWriteRan).toBe(true)

        // Relayed sources share a separate home-global 4-permit read gate (never deadlocking against the write gate).
        let readRan = false
        yield* fromRelayed.gateRead(Effect.sync(() => void (readRan = true)))
        expect(readRan).toBe(true)

        // Failover: pro upgrades back to direct mid-transfer; the same policy handle unthrottles immediately.
        routes.set(pro, "direct")
        expect(toPro.chunkBytes()).toBe(4 * 1024 * 1024)
        yield* toPro.gateWrite(Effect.sync(() => void (directWriteRan = true)))
        expect(directWriteRan).toBe(true)

        yield* Deferred.succeed(releaseWrites, undefined)
        yield* Effect.forEach(holders, Fiber.join)
        yield* Fiber.join(fifth)
        expect(fifthEntered).toBe(true)

        // Failover from relayed to direct on gpu updates existing handles back to 4 MiB.
        routes.set(gpu, "direct")
        expect(fromRelayed.chunkBytes()).toBe(4 * 1024 * 1024)
        expect(toRelayed.chunkBytes()).toBe(4 * 1024 * 1024)
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)
