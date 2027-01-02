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
import { eq } from "drizzle-orm"
import { randomBytes } from "node:crypto"
import path from "node:path"
import {
  Cause,
  Context,
  Deferred,
  Effect,
  Fiber,
  Layer,
  Option,
  PlatformError,
  Queue,
  Scheduler,
  Schema,
  Stream,
} from "effect"
import { ChildProcess } from "effect/process"
import { makePeers, makeWorker, type Peers } from "./fixture/machine-worker"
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
      protocol: 3 as const,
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

const service = testEffect(AppNodeBuilder.build(LayerNode.group([Database.node, Machines.node])))

service.effect("lists an added machine and gives its environment while it is offline", () =>
  Effect.gen(function* () {
    const machines = yield* Machines.Service
    const id = yield* machines.add("gpu")
    expect(id).toBe(machineID("gpu"))
    expect(yield* machines.list()).toEqual([Machines.Info.make({ id, status: { type: "unpaired" } })])
    expect((yield* machines.get(id)).id).toBe(id)
  }),
)

service.effect("makes a known machine online with its hello and serves its files", () =>
  Effect.gen(function* () {
    const machines = yield* Machines.Service
    const id = yield* machines.add("gpu")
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

service.effect("reports the worker's version and asks it to update", () =>
  Effect.gen(function* () {
    const machines = yield* Machines.Service
    const id = yield* machines.add("gpu")
    const worker = yield* makeWorker({ connect: (connection) => machines.connect(id, connection) }, makePeers(), {
      os: "linux",
      home: "/home/worker",
      version: "0.1.0",
    })
    yield* worker.restore
    expect(yield* machines.list()).toEqual([
      Machines.Info.make({ id, status: { type: "online", os: "linux", arch: "x64", version: "0.1.0" } }),
    ])
    expect(yield* machines.update(id)).toEqual({
      version: Machine.WORKER_VERSION,
      state: "downloading",
      runningProcesses: 0,
      activeForwards: 0,
    })
    expect(yield* machines.update(id, { version: "0.1.0", mode: "force" })).toMatchObject({ state: "up-to-date" })
    expect(worker.received.filter((message) => message.type === "update")).toEqual([
      { type: "update", req: 1, version: Machine.WORKER_VERSION, mode: "drain" },
      { type: "update", req: 2, version: "0.1.0", mode: "force" },
    ])
    expect(yield* machines.update(id, { version: "../evil" }).pipe(Effect.flip)).toBeInstanceOf(Machine.InvalidVersion)
    expect(yield* machines.update(machineID("ghost")).pipe(Effect.flip)).toBeInstanceOf(Machines.NotFound)
    yield* worker.cut
    expect(yield* machines.update(id).pipe(Effect.flip)).toBeInstanceOf(Machine.NotSent)
  }),
)

service.effect("takes a machine offline when its connection is lost", () =>
  Effect.gen(function* () {
    const machines = yield* Machines.Service
    const id = yield* machines.add("gpu")
    const worker = yield* dial(machines, id)
    yield* worker.restore
    expect((yield* machines.list())[0]?.status.type).toBe("online")
    yield* worker.cut
    expect(yield* machines.list()).toEqual([Machines.Info.make({ id, status: { type: "unpaired" } })])
  }),
)

service.effect("serves the newer of two connections and keeps it when the first one ends", () =>
  Effect.gen(function* () {
    const machines = yield* Machines.Service
    const id = yield* machines.add("gpu")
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
    expect(yield* machines.list()).toEqual([Machines.Info.make({ id, status: { type: "unpaired" } })])
  }),
)

service.effect("refuses a connection for a machine it does not know and serves nothing", () =>
  Effect.gen(function* () {
    const machines = yield* Machines.Service
    const id = yield* machines.add("gpu")
    const sent: Machine.ToWorker[] = []
    const error = yield* machines
      .connect(machineID("ghost"), {
        hello: {
          type: "hello",
          protocol: 3,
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
    expect(yield* machines.list()).toEqual([Machines.Info.make({ id, status: { type: "unpaired" } })])
  }),
)

service.effect("keeps a second machine online and usable when the first goes away", () =>
  Effect.gen(function* () {
    const machines = yield* Machines.Service
    const gpu = yield* machines.add("gpu")
    const box = yield* machines.add("box")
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
      [gpu, "unpaired"],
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
    const id = yield* machines.add("gpu")
    const environment = yield* machines.get(id)
    const worker = yield* dial(machines, id)
    yield* worker.restore
    worker.drop("home", "fs")
    const waiting = yield* Effect.forkChild(environment.files.stat("/work"), { startImmediately: true })
    yield* machines.remove(id)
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
    const id = yield* machines.add("gpu")
    const environment = yield* machines.get(id)
    const worker = yield* dial(machines, id)
    yield* worker.restore
    const handle = yield* environment.spawner.spawn(ChildProcess.make("/bin/sh", ["-c", "make"], { cwd: "/work" }))
    yield* worker.runs[0].print("partial")
    yield* machines.remove(id)
    const exit = yield* handle.exitCode.pipe(Effect.flip)
    expect(cause(exit)).toBeInstanceOf(Machines.NotFound)
    expect(String(cause(exit))).toContain('No machine named "gpu".')
    const output = yield* Stream.runDrain(handle.all).pipe(Effect.flip)
    expect(cause(output)).toBeInstanceOf(Machines.NotFound)
    yield* handle.kill()
  }),
)

service.effect("refuses a bad name and a name it already knows", () =>
  Effect.gen(function* () {
    const machines = yield* Machines.Service
    for (const name of ["", "x", "Gpu", "9gpu", "gpu_1", "local", "g".repeat(64)]) {
      expect(yield* machines.add(name).pipe(Effect.flip)).toBeInstanceOf(Machines.InvalidName)
    }
    const id = yield* machines.add("gpu-2")
    expect(yield* machines.add("gpu-2").pipe(Effect.flip)).toBeInstanceOf(Machines.AlreadyExists)
    const longest = yield* machines.add("g".repeat(63))
    expect(yield* machines.list()).toEqual([
      Machines.Info.make({ id: longest, status: { type: "unpaired" } }),
      Machines.Info.make({ id, status: { type: "unpaired" } }),
    ])
  }),
)

it.effect("keeps known machines across a service rebuild and keeps live state in memory only", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const layers = tempLayers(tmp.path)
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const id = yield* machines.add("gpu")
        const worker = yield* dial(machines, id)
        yield* worker.restore
        expect((yield* machines.list())[0]?.status.type).toBe("online")
      }),
    ).pipe(Effect.provide(layers, { local: true }))
    yield* Effect.gen(function* () {
      const machines = yield* Machines.Service
      const id = machineID("gpu")
      expect(yield* machines.list()).toEqual([Machines.Info.make({ id, status: { type: "unpaired" } })])
      expect((yield* machines.get(id)).id).toBe(id)
    }).pipe(Effect.provide(layers, { local: true }))
  }),
)

it.effect("reports a machine another process added to the same database", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const first = Context.get(yield* Layer.build(tempLayers(tmp.path)), Machines.Service)
        // The second process loaded the empty table before the first one added the machine.
        const second = Context.get(yield* Layer.build(tempLayers(tmp.path)), Machines.Service)
        const id = yield* first.add("gpu")
        expect(yield* second.add("gpu").pipe(Effect.flip)).toBeInstanceOf(Machines.AlreadyExists)
        expect(yield* second.list()).toEqual([Machines.Info.make({ id, status: { type: "unpaired" } })])
        expect((yield* second.get(id)).id).toBe(id)
      }),
    )
  }),
)

/**
 * Runs `effect` one runtime operation at a time and interrupts it after `steps` of them. Returns false when it finished
 * first, so a caller stepping `steps` up from 0 has interrupted it between every two operations it makes.
 */
const interruptAfter = <A, E>(effect: Effect.Effect<A, E>, steps: number) =>
  Effect.gen(function* () {
    const tasks: Array<() => void> = []
    const scheduler: Scheduler.Scheduler = {
      executionMode: "async",
      // A resumed fiber spends its first operation on the resumption and its second on the work it yielded before, so it
      // yields from its third: one step of real progress per task.
      shouldYield: (fiber) => fiber.currentOpCount > 2,
      makeDispatcher: () => ({
        scheduleTask: (task) => {
          tasks.push(task)
        },
        flush: () => {
          while (tasks.length > 0) tasks.shift()?.()
        },
      }),
    }
    const fiber = yield* Effect.forkChild(effect.pipe(Effect.provideService(Scheduler.Scheduler, scheduler)), {
      startImmediately: true,
    })
    // Every operation these tests interrupt is synchronous (bun:sqlite included), so the fiber is always either done
    // or parked in `tasks`.
    for (let taken = 0; taken < steps && tasks.length > 0; taken++) tasks.shift()?.()
    if (fiber.pollUnsafe()) return false
    fiber.interruptUnsafe()
    while (tasks.length > 0) tasks.shift()?.()
    yield* Fiber.await(fiber)
    return true
  })

/** Whether the machine's row is on disk, and its key, read from the database rather than the service's memory. */
const stored = (id: Environment.ID) =>
  Effect.gen(function* () {
    const db = (yield* Database.Service).db
    return yield* db
      .select({ key: DeviceTable.worker_key })
      .from(DeviceTable)
      .where(eq(DeviceTable.worker_name, id))
      .get()
      .pipe(Effect.orDie)
  })

it.effect("an interrupted remove forgets the machine on disk and in memory, or in neither", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const devices = yield* Devices.Service
        let steps = 0
        for (; steps < 10_000; steps++) {
          const id = yield* machines.add(`gpu-${steps}`)
          const key = new Uint8Array(randomBytes(32))
          yield* devices.enrollP2pDevice({ role: "worker", key, fixedWorkerName: id })
          if (!(yield* interruptAfter(machines.remove(id), steps))) break
          const known = (yield* machines.list()).some((machine) => machine.id === id)
          const paired = Option.isSome(yield* machines.identify(key).pipe(Effect.option))
          const row = yield* stored(id)
          expect([steps, known, paired]).toEqual([steps, row !== undefined, row !== undefined])
        }
        expect(steps).toBeGreaterThan(10)
        expect(steps).toBeLessThan(10_000)
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("an interrupted add knows the machine on disk and in memory, or in neither", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        let steps = 0
        for (; steps < 10_000; steps++) {
          const id = machineID(`gpu-${steps}`)
          if (!(yield* interruptAfter(machines.add(id), steps))) break
          const known = (yield* machines.list()).some((machine) => machine.id === id)
          expect([steps, known]).toEqual([steps, (yield* stored(id)) !== undefined])
        }
        expect(steps).toBeGreaterThan(10)
        expect(steps).toBeLessThan(10_000)
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

/** A paired machine whose fake worker reaches the others through `peers`, and that machine's key as the home stores it. */
const pairedPeer = (machines: Machines.Interface, name: string, peers: Peers) =>
  Effect.gen(function* () {
    const devices = yield* Devices.Service
    const id = yield* machines.add(name)
    const key = randomBytes(32)
    yield* devices.enrollP2pDevice({ role: "worker", key, fixedWorkerName: id })
    const worker = yield* makeWorker({ connect: (connection) => machines.connect(id, connection) }, peers)
    yield* worker.restore
    return { id, worker, key: key.toString("base64url"), files: Environment.makeFiles(worker.files) }
  })

it.effect("links two machines once, the sender dialling the receiver's key, keeping the link across reconnects", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const peers = makePeers()
        const gpu = yield* pairedPeer(machines, "gpu", peers)
        const pro = yield* pairedPeer(machines, "pro", peers)
        yield* gpu.files.write("/a", bytes("one"))
        yield* machines.copy({ machine: gpu.id, path: "/a" }, { machine: pro.id, path: "/b" })
        yield* machines.copy({ machine: gpu.id, path: "/a" }, { machine: pro.id, path: "/c" })
        expect(text((yield* pro.files.read("/c")).bytes)).toBe("one")
        const connects = gpu.worker.received.filter((message) => message.type === "peer-connect")
        const accepts = pro.worker.received.filter((message) => message.type === "peer-accept")
        expect(connects).toEqual([expect.objectContaining({ key: pro.key })])
        expect(accepts).toEqual([expect.objectContaining({ key: gpu.key, link: connects[0]?.link })])

        // The link outlives the worker's connection to the home: the next hello lists it, so it is used again.
        yield* pro.worker.restore
        yield* machines.copy({ machine: gpu.id, path: "/a" }, { machine: pro.id, path: "/d" })
        expect(gpu.worker.received.filter((message) => message.type === "peer-connect")).toHaveLength(1)
        // A new worker process has none, so the two are linked again.
        yield* pro.worker.restart
        yield* machines.copy({ machine: gpu.id, path: "/a" }, { machine: pro.id, path: "/e" })
        expect(gpu.worker.received.filter((message) => message.type === "peer-connect")).toHaveLength(2)

        // Removing a machine closes the link on the one that stays, so the removed worker keeps no way into it.
        yield* machines.remove(gpu.id)
        const link = gpu.worker.received.filter((message) => message.type === "peer-connect").at(-1)?.link
        expect(pro.worker.received.filter((message) => message.type === "peer-close").at(-1)).toMatchObject({ link })
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("revokes the receive when the send fails", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const peers = makePeers()
        const gpu = yield* pairedPeer(machines, "gpu", peers)
        const pro = yield* pairedPeer(machines, "pro", peers)
        const error = yield* machines
          .copy({ machine: gpu.id, path: "/missing" }, { machine: pro.id, path: "/b" })
          .pipe(Effect.flip)
        expect(error).toBeInstanceOf(Machine.PeerFailed)
        expect(peers.receives.size).toBe(0)
        expect(pro.worker.received.map((message) => message.type)).toContain("peer-revoke")
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("revokes the receive when a copy is interrupted before the send is answered", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const peers = makePeers()
        const gpu = yield* pairedPeer(machines, "gpu", peers)
        const pro = yield* pairedPeer(machines, "pro", peers)
        yield* gpu.files.write("/a", bytes("one"))
        // Link first, then the sender never hears about this transfer.
        yield* machines.copy({ machine: gpu.id, path: "/a" }, { machine: pro.id, path: "/b" })
        gpu.worker.drop("worker", "peer-send")
        const copying = yield* Effect.forkChild(
          machines.copy({ machine: gpu.id, path: "/a" }, { machine: pro.id, path: "/c" }),
          { startImmediately: true },
        )
        while (peers.receives.size === 0) yield* Effect.yieldNow
        yield* Fiber.interrupt(copying)
        expect(peers.receives.size).toBe(0)
        expect(pro.worker.received.map((message) => message.type)).toContain("peer-revoke")
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("refuses a peer link to the same machine or to one that never paired", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const gpu = yield* pairedPeer(machines, "gpu", makePeers())
        const pro = yield* machines.add("pro")
        const same = yield* machines
          .copy({ machine: gpu.id, path: "/a" }, { machine: gpu.id, path: "/b" })
          .pipe(Effect.flip)
        expect(same).toMatchObject({ _tag: "Machine.PeerFailed", reason: "both ends are on the same machine" })
        const unpaired = yield* machines
          .forward({ machine: gpu.id, port: 3000 }, { machine: pro, port: 8000 })
          .pipe(Effect.flip)
        expect(unpaired).toMatchObject({ _tag: "Machine.PeerFailed", machine: pro, reason: "not paired" })
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("lets a transfer finish when the sender's answer is lost, without revoking it", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const peers = makePeers()
        const gpu = yield* pairedPeer(machines, "gpu", peers)
        const pro = yield* pairedPeer(machines, "pro", peers)
        yield* gpu.files.write("/a", bytes("one"))
        // Link first, so the next answer gpu gives is the one to its send.
        yield* machines.copy({ machine: gpu.id, path: "/a" }, { machine: pro.id, path: "/b" })
        gpu.worker.drop("home", "peer")
        const copying = yield* Effect.forkChild(
          machines.copy({ machine: gpu.id, path: "/a" }, { machine: pro.id, path: "/c" }),
          { startImmediately: true },
        )
        while (Option.isNone(yield* pro.files.stat("/c").pipe(Effect.option))) yield* Effect.yieldNow
        yield* gpu.worker.cut
        expect(yield* Fiber.join(copying).pipe(Effect.flip)).toBeInstanceOf(Machine.Unknown)
        // A lost answer is no failure: the transfer finished between the workers, and its receive is left to complete.
        expect(text((yield* pro.files.read("/c")).bytes)).toBe("one")
        expect(pro.worker.received.map((message) => message.type)).not.toContain("peer-revoke")
        expect(peers.receives.size).toBe(0)
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("disconnects and unlinks a machine whose key is replaced", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const devices = yield* Devices.Service
        const peers = makePeers()
        const gpuClient = yield* devices.createTokenClient({ name: "gpu" })
        const gpuKey = randomBytes(32)
        const gpuLinked = yield* devices.linkWorker({ deviceId: gpuClient.device.id, key: gpuKey, name: "gpu" })
        const gpuId = machineID(gpuLinked.workerId)
        const gpuWorker = yield* makeWorker({ connect: (connection) => machines.connect(gpuId, connection) }, peers)
        yield* gpuWorker.restore
        const gpu = { id: gpuId, worker: gpuWorker, key: gpuKey.toString("base64url"), files: Environment.makeFiles(gpuWorker.files) }
        const pro = yield* pairedPeer(machines, "pro", peers)
        yield* gpu.files.write("/a", bytes("one"))
        yield* machines.copy({ machine: gpu.id, path: "/a" }, { machine: pro.id, path: "/b" })
        const link = requestSent(gpu.worker.received, "peer-connect")!.link
        const forward = yield* machines.forward({ machine: gpu.id, port: 3000 }, { machine: pro.id, port: 8000 })

        const replacement = randomBytes(32)
        yield* devices.linkWorker({ deviceId: gpuClient.device.id, key: replacement })

        // The worker the old key proved no longer serves the machine, and its processes and forward went with it.
        expect((yield* machines.list()).find((machine) => machine.id === gpu.id)?.status).toEqual({ type: "offline" })
        expect(yield* machines.identify(Buffer.from(gpu.key, "base64url")).pipe(Effect.flip)).toBeInstanceOf(
          Machines.UnknownKey,
        )
        expect(yield* machines.identify(replacement)).toBe(gpu.id)
        expect(yield* machines.unforward(forward)).toBe(false)
        // The machine that stays closes the link, since the replaced worker keeps no way into it.
        expect(pro.worker.received.filter((message) => message.type === "peer-close").at(-1)).toMatchObject({ link })

        // The key pairs a worker again, and the machine serves it.
        const restarted = yield* makeWorker({ connect: (connection) => machines.connect(gpu.id, connection) }, peers)
        yield* restarted.restore
        expect((yield* machines.list()).find((machine) => machine.id === gpu.id)?.status).toMatchObject({
          type: "online",
        })
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("closes on reconnect a link its worker kept through the machine's removal", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const peers = makePeers()
        const gpu = yield* pairedPeer(machines, "gpu", peers)
        const pro = yield* pairedPeer(machines, "pro", peers)
        yield* gpu.files.write("/a", bytes("one"))
        yield* machines.copy({ machine: gpu.id, path: "/a" }, { machine: pro.id, path: "/b" })
        const link = requestSent(gpu.worker.received, "peer-connect")!.link
        // The peer is away, so the close the removal sends for its link never reaches it.
        yield* pro.worker.cut
        yield* machines.remove(gpu.id)
        expect(pro.worker.received.map((message) => message.type)).not.toContain("peer-close")
        // Another machine connecting in between must not clear the close still pending for `pro`.
        yield* pairedPeer(machines, "box", peers)
        yield* pro.worker.restore
        // Its hello still lists the link, which this home no longer has: it is closed on the worker as it reconnects.
        expect(pro.worker.received.filter((message) => message.type === "peer-close").at(-1)).toMatchObject({ link })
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
        const gpu = yield* machines.add("gpu")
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
          yield* devices.enrollP2pDevice({ role: "worker", key, fixedWorkerName: gpu }).pipe(Effect.flip),
        ).toBeInstanceOf(Devices.KeyAlreadyPaired)
        expect(yield* machines.identify(key)).toBe(machineID("box"))
        expect((yield* machines.list()).find((machine) => machine.id === gpu)?.status).toEqual({ type: "unpaired" })
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("leaves a live link alone when its worker reconnects to a home that never ended it", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const layers = tempLayers(tmp.path)
    const key = new Uint8Array(32).fill(9)
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const devices = yield* Devices.Service
        const id = yield* machines.add("gpu")
        yield* devices.enrollP2pDevice({ role: "worker", key, fixedWorkerName: id })
      }),
    ).pipe(Effect.provide(layers, { local: true }))
    // A home starting with no links in memory, as after a restart or a wake, still knows the machine it paired.
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const sent: Machine.ToWorker[] = []
        const replies = yield* Queue.unbounded<Exclude<Machine.FromWorker, Machine.Hello>, Cause.Done>()
        const link = Machine.PeerLink.make(crypto.randomUUID())
        yield* Effect.forkChild(
          machines.connect(machineID("gpu"), {
            hello: {
              type: "hello",
              protocol: 3,
              os: "linux",
              arch: "x64",
              home: "/home/worker",
              instance: Machine.Instance.make(crypto.randomUUID()),
              processes: [],
              links: [link],
            },
            send: (message) => void sent.push(message),
            messages: Stream.fromQueue(replies),
          }),
          { startImmediately: true },
        )
        // Nothing this home ended, so nothing to close: the worker keeps the link it reconnects with.
        expect(sent).toEqual([])
        expect((yield* machines.list())[0]?.status).toMatchObject({ type: "online" })
      }),
    ).pipe(Effect.provide(layers, { local: true }))
  }),
)

/** A machine paired with a key the test holds, for connections the test drives itself. */
const pairedWith = (machines: Machines.Interface, name: string) =>
  Effect.gen(function* () {
    const devices = yield* Devices.Service
    const id = yield* machines.add(name)
    const key = randomBytes(32)
    yield* devices.enrollP2pDevice({ role: "worker", key, fixedWorkerName: id })
    return { id, key }
  })

/**
 * A machine served by a connection the test drives: what it sends is kept, and every peer request is answered at once
 * unless the test holds that type to answer it later.
 */
const driven = (machines: Machines.Interface, id: Environment.ID, hold: ReadonlyArray<Machine.PeerCall["type"]> = []) =>
  Effect.gen(function* () {
    const sent: Machine.ToWorker[] = []
    const replies = yield* Queue.unbounded<Exclude<Machine.FromWorker, Machine.Hello>, Cause.Done>()
    yield* Effect.forkChild(
      machines.connect(id, {
        hello: {
          type: "hello",
          protocol: 3,
          os: "linux",
          arch: "x64",
          home: "/home/worker",
          instance: Machine.Instance.make(crypto.randomUUID()),
          processes: [],
        },
        send: (message) => {
          sent.push(message)
          if (Schema.is(Machine.PeerCall)(message) && !hold.includes(message.type))
            Queue.offerUnsafe(replies, { type: "peer", req: message.req, ok: true })
        },
        messages: Stream.fromQueue(replies),
      }),
      { startImmediately: true },
    )
    return { sent, replies }
  })

/** The last request of `type` a driven machine sent, with the `req` that answers it. */
const requestSent = <T extends Machine.PeerCall["type"]>(sent: ReadonlyArray<Machine.ToWorker>, type: T) => {
  const message = [...sent].reverse().find((candidate) => candidate.type === type)
  if (message === undefined || !Schema.is(Machine.PeerCall)(message)) return undefined
  return message as Extract<Machine.PeerCall, { readonly type: T }>
}

/** Waits until `condition` holds, failing the test rather than hanging when it never does. */
const waitFor = (condition: () => boolean) =>
  Effect.gen(function* () {
    for (let attempts = 0; attempts < 10_000 && !condition(); attempts++) yield* Effect.yieldNow
    expect(condition()).toBe(true)
  })

/** Waits until an effect holds, failing the test rather than hanging when it never does. */
const waitUntil = <E>(condition: Effect.Effect<boolean, E>) =>
  Effect.gen(function* () {
    for (let attempts = 0; attempts < 10_000; attempts++) {
      if (yield* condition) return
      yield* Effect.yieldNow
    }
    expect(yield* condition).toBe(true)
  })

const answer = (
  replies: Queue.Queue<Exclude<Machine.FromWorker, Machine.Hello>, Cause.Done>,
  request: Machine.PeerCall,
) => Queue.offerUnsafe(replies, { type: "peer", req: request.req, ok: true })

it.effect("closes a link it made when its receiver was removed while linking", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const gpu = yield* pairedWith(machines, "gpu")
        const pro = yield* pairedWith(machines, "pro")
        const sender = yield* driven(machines, gpu.id, ["peer-accept", "peer-connect"])
        const receiver = yield* driven(machines, pro.id, ["peer-accept", "peer-connect"])
        const copying = yield* Effect.forkChild(
          machines.copy({ machine: gpu.id, path: "/a" }, { machine: pro.id, path: "/b" }),
          { startImmediately: true },
        )
        yield* waitFor(() => requestSent(sender.sent, "peer-connect") !== undefined)
        const accept = requestSent(receiver.sent, "peer-accept")!
        answer(receiver.replies, accept)
        // The accept is delivered, so the receiver holds nothing this removal has to fail.
        yield* Effect.yieldNow
        yield* machines.remove(pro.id)
        const connect = requestSent(sender.sent, "peer-connect")!
        answer(sender.replies, connect)
        expect(yield* Fiber.join(copying).pipe(Effect.flip)).toBeInstanceOf(Machines.NotFound)
        // The worker that is left closes the link instead of a zombie entry being kept for the removed one.
        expect(sender.sent.filter((message) => message.type === "peer-close")).toEqual([
          expect.objectContaining({ link: connect.link }),
        ])
        expect(sender.sent.map((message) => message.type)).not.toContain("peer-receive")
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("records no forward whose receiver was removed while it was granted", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const gpu = yield* pairedWith(machines, "gpu")
        const pro = yield* pairedWith(machines, "pro")
        const listener = yield* driven(machines, gpu.id, ["peer-forward"])
        const receiver = yield* driven(machines, pro.id, ["peer-allow"])
        const forwarding = yield* Effect.forkChild(
          machines.forward({ machine: gpu.id, port: 3000 }, { machine: pro.id, port: 8000 }),
          { startImmediately: true },
        )
        yield* waitFor(() => requestSent(receiver.sent, "peer-allow") !== undefined)
        const allow = requestSent(receiver.sent, "peer-allow")!
        answer(receiver.replies, allow)
        yield* waitFor(() => requestSent(listener.sent, "peer-forward") !== undefined)
        const forward = requestSent(listener.sent, "peer-forward")!
        // The listen was granted, then the receiver went away before the forward was recorded.
        yield* machines.remove(pro.id)
        answer(listener.replies, forward)
        expect(yield* Fiber.join(forwarding).pipe(Effect.flip)).toBeInstanceOf(Machines.NotFound)
        const revoked = listener.sent.flatMap((message) => (message.type === "peer-revoke" ? [message.token] : []))
        expect(revoked).toContain(allow.token)
        expect(listener.sent.map((message) => message.type)).toContain("peer-close")
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("attributes PeerFailed to fromID when fromID is removed, re-added, and re-paired with the same key while linking", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const gpu = yield* pairedWith(machines, "gpu")
        const pro = yield* pairedWith(machines, "pro")
        const sender = yield* driven(machines, gpu.id, ["peer-connect"])
        const receiver = yield* driven(machines, pro.id, ["peer-accept"])
        const forwarding = yield* Effect.forkChild(
          machines.forward({ machine: gpu.id, port: 3000 }, { machine: pro.id, port: 8000 }),
          { startImmediately: true },
        )
        yield* waitFor(
          () =>
            requestSent(sender.sent, "peer-connect") !== undefined &&
            requestSent(receiver.sent, "peer-accept") !== undefined,
        )
        const connect = requestSent(sender.sent, "peer-connect")!
        const accept = requestSent(receiver.sent, "peer-accept")!
        answer(sender.replies, connect)
        yield* Effect.yieldNow
        yield* machines.remove(gpu.id)
        const devices = yield* Devices.Service
        const readded = yield* machines.add("gpu")
        yield* devices.enrollP2pDevice({ role: "worker", key: gpu.key, fixedWorkerName: readded })
        answer(receiver.replies, accept)
        const error = yield* Fiber.join(forwarding).pipe(Effect.flip)
        expect(error).toBeInstanceOf(Machine.PeerFailed)
        if (error instanceof Machine.PeerFailed) expect(error.machine).toBe(gpu.id)
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("revokes the granted listen when the machine forwarding it goes offline", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const gpu = yield* pairedWith(machines, "gpu")
        const pro = yield* pairedWith(machines, "pro")
        const listener = yield* driven(machines, gpu.id)
        const receiver = yield* driven(machines, pro.id, ["peer-allow"])
        const forwarding = yield* Effect.forkChild(
          machines.forward({ machine: gpu.id, port: 3000 }, { machine: pro.id, port: 8000 }),
          { startImmediately: true },
        )
        yield* waitFor(() => requestSent(receiver.sent, "peer-allow") !== undefined)
        const allow = requestSent(receiver.sent, "peer-allow")!
        // The listening machine leaves before it is asked to listen, so its grant is the only thing to take back.
        Queue.endUnsafe(listener.replies)
        yield* waitUntil(Effect.match(machines.ready(gpu.id), { onFailure: () => true, onSuccess: () => false }))
        answer(receiver.replies, allow)
        expect(yield* Fiber.join(forwarding).pipe(Effect.flip)).toBeInstanceOf(Machine.NotSent)
        expect(receiver.sent.flatMap((message) => (message.type === "peer-revoke" ? [message.token] : []))).toEqual([
          allow.token,
        ])
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("an interrupted remove still closes peer links whenever the machine was removed", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const pro = yield* pairedWith(machines, "pro")
        let steps = 0
        for (; steps < 10_000; steps++) {
          const gpu = yield* pairedWith(machines, `gpu-${steps}`)
          const sender = yield* driven(machines, gpu.id)
          const receiver = yield* driven(machines, pro.id)
          yield* machines.copy({ machine: gpu.id, path: "/a" }, { machine: pro.id, path: "/b" })
          const link = requestSent(sender.sent, "peer-connect")!.link
          // Keep `pro` offline during `interruptAfter` so `remove` has no async peer reply to park on.
          Queue.endUnsafe(receiver.replies)
          yield* waitUntil(Effect.match(machines.ready(pro.id), { onFailure: () => true, onSuccess: () => false }))
          const interrupted = yield* interruptAfter(machines.remove(gpu.id), steps)
          const known = (yield* machines.list()).some((machine) => machine.id === gpu.id)
          if (!known) {
            const reconnected = yield* driven(machines, pro.id)
            yield* waitFor(() => requestSent(reconnected.sent, "peer-close")?.link === link)
            Queue.endUnsafe(reconnected.replies)
            yield* waitUntil(Effect.match(machines.ready(pro.id), { onFailure: () => true, onSuccess: () => false }))
          }
          if (!interrupted) break
        }
        expect(steps).toBeGreaterThan(10)
        expect(steps).toBeLessThan(10_000)
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("forgets a live close once peer answers without peer-closed, including ok: false", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const pro = yield* pairedWith(machines, "pro")

        // 1. Live `peer-close` answered `ok: true` without `peer-closed` must not replay on reconnect.
        const gpuA = yield* pairedWith(machines, "gpu-a")
        const senderA = yield* driven(machines, gpuA.id)
        const first = yield* driven(machines, pro.id)
        yield* machines.copy({ machine: gpuA.id, path: "/a" }, { machine: pro.id, path: "/b" })
        const linkA = requestSent(senderA.sent, "peer-connect")!.link
        yield* machines.remove(gpuA.id)
        expect(first.sent.some((message) => message.type === "peer-close" && message.link === linkA)).toBe(true)
        Queue.endUnsafe(first.replies)
        yield* waitUntil(Effect.match(machines.ready(pro.id), { onFailure: () => true, onSuccess: () => false }))
        const second = yield* driven(machines, pro.id, ["peer-close"])
        yield* Effect.yieldNow
        expect(second.sent.map((message) => message.type)).not.toContain("peer-close")

        // 2. Live `peer-close` answered `ok: false` (e.g. worker built without Iroh) must also be forgotten.
        const gpuB = yield* pairedWith(machines, "gpu-b")
        const senderB = yield* driven(machines, gpuB.id)
        yield* machines.copy({ machine: gpuB.id, path: "/a" }, { machine: pro.id, path: "/b" })
        const linkB = requestSent(senderB.sent, "peer-connect")!.link
        const removing = yield* Effect.forkChild(machines.remove(gpuB.id), { startImmediately: true })
        yield* waitFor(() => requestSent(second.sent, "peer-close")?.link === linkB)
        const closeReq = requestSent(second.sent, "peer-close")!
        Queue.offerUnsafe(second.replies, {
          type: "peer",
          req: closeReq.req,
          ok: false,
          message: "built without Iroh",
        })
        yield* Fiber.join(removing)
        Queue.endUnsafe(second.replies)
        yield* waitUntil(Effect.match(machines.ready(pro.id), { onFailure: () => true, onSuccess: () => false }))
        const third = yield* driven(machines, pro.id)
        yield* Effect.yieldNow
        expect(third.sent.map((message) => message.type)).not.toContain("peer-close")
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("replays unanswered closes even when absent from hello.links and forgets them on any peer answer", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const gpu = yield* pairedWith(machines, "gpu")
        const pro = yield* pairedWith(machines, "pro")
        const sender = yield* driven(machines, gpu.id)
        const first = yield* driven(machines, pro.id)
        yield* machines.copy({ machine: gpu.id, path: "/a" }, { machine: pro.id, path: "/b" })
        const link = requestSent(sender.sent, "peer-connect")!.link
        // Cut pro before removing gpu so the peer-close stays queued for pro's next connection.
        Queue.endUnsafe(first.replies)
        yield* waitUntil(Effect.match(machines.ready(pro.id), { onFailure: () => true, onSuccess: () => false }))
        yield* machines.remove(gpu.id)
        expect(first.sent.map((message) => message.type)).not.toContain("peer-close")

        // Reconnect with no hello.links and answer `ok: false` (e.g. a worker built without Iroh): the close is
        // still replayed and forgotten once answered, so a subsequent reconnect does not replay it again.
        const second = yield* driven(machines, pro.id, ["peer-close"])
        yield* waitFor(() => requestSent(second.sent, "peer-close")?.link === link)
        const closeReq = requestSent(second.sent, "peer-close")!
        Queue.offerUnsafe(second.replies, {
          type: "peer",
          req: closeReq.req,
          ok: false,
          message: "built without Iroh",
        })
        yield* Effect.yieldNow
        Queue.endUnsafe(second.replies)
        yield* waitUntil(Effect.match(machines.ready(pro.id), { onFailure: () => true, onSuccess: () => false }))
        const third = yield* driven(machines, pro.id)
        yield* Effect.yieldNow
        expect(third.sent.map((message) => message.type)).not.toContain("peer-close")
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("computes pure relayPolicy throughput and concurrency limits across direct, public, and custom modes", () =>
  Effect.sync(() => {
    expect(Machines.relayPolicy(false, "public")).toEqual({ chunkBytes: 4 * 1024 * 1024, permits: undefined })
    expect(Machines.relayPolicy(false, "custom")).toEqual({ chunkBytes: 4 * 1024 * 1024, permits: undefined })
    expect(Machines.relayPolicy(true, "public")).toEqual({ chunkBytes: 64 * 1024, permits: 1 })
    expect(Machines.relayPolicy(true, "custom")).toEqual({ chunkBytes: 256 * 1024, permits: 4 })
  }),
)

it.effect("applies transferPolicy symmetrically for chunkBytes and read/write gates, and re-evaluates on failover", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const gpu = yield* pairedWith(machines, "gpu")
        const pro = yield* pairedWith(machines, "pro")
        const routes = new Map<Environment.ID, "direct" | "relayed">([
          [gpu.id, "relayed"],
          [pro.id, "direct"],
        ])
        const connectWithRoute = (id: Environment.ID) =>
          Effect.gen(function* () {
            const replies = yield* Queue.unbounded<Exclude<Machine.FromWorker, Machine.Hello>, Cause.Done>()
            yield* Effect.forkChild(
              machines.connect(id, {
                hello: {
                  type: "hello",
                  protocol: 3,
                  os: "linux",
                  arch: "x64",
                  home: "/home/worker",
                  instance: Machine.Instance.make(crypto.randomUUID()),
                  processes: [],
                },
                send: () => {},
                messages: Stream.fromQueue(replies),
                describe: () => ({ type: "blood-p2p", route: { path: routes.get(id) ?? "direct", rtt: 120 } }),
              }),
              { startImmediately: true },
            )
            yield* waitUntil(Effect.match(machines.ready(id), { onFailure: () => false, onSuccess: () => true }))
            return replies
          })

        yield* connectWithRoute(gpu.id)
        yield* connectWithRoute(pro.id)

        // Source/target symmetry for chunk sizing on public relays.
        const fromRelayed = machines.transferPolicy({ source: gpu.id })
        const toRelayed = machines.transferPolicy({ target: gpu.id })
        const relayedToDirect = machines.transferPolicy({ source: gpu.id, target: pro.id })
        const directToRelayed = machines.transferPolicy({ source: pro.id, target: gpu.id })
        const directOnly = machines.transferPolicy({ source: pro.id, target: pro.id })
        const localOnly = machines.transferPolicy({})

        expect(fromRelayed.chunkBytes()).toBe(64 * 1024)
        expect(toRelayed.chunkBytes()).toBe(64 * 1024)
        expect(relayedToDirect.chunkBytes()).toBe(64 * 1024)
        expect(directToRelayed.chunkBytes()).toBe(64 * 1024)
        expect(directOnly.chunkBytes()).toBe(4 * 1024 * 1024)
        expect(localOnly.chunkBytes()).toBe(4 * 1024 * 1024)

        // Home-global 1-permit write gating on public relays; direct or local targets pass through unthrottled.
        const firstEntered = yield* Deferred.make<void>()
        const releaseFirst = yield* Deferred.make<void>()
        let secondEntered = false
        let localWriteRan = false
        let directWriteRan = false

        const first = yield* Effect.forkChild(
          toRelayed.gateWrite(Deferred.succeed(firstEntered, undefined).pipe(Effect.andThen(Deferred.await(releaseFirst)))),
          { startImmediately: true },
        )
        yield* Deferred.await(firstEntered)

        // A second relayed target blocks behind the home-global public permit.
        routes.set(pro.id, "relayed")
        const toPro = machines.transferPolicy({ target: pro.id })
        const second = yield* Effect.forkChild(
          toPro.gateWrite(Effect.sync(() => void (secondEntered = true))),
          { startImmediately: true },
        )
        yield* Effect.yieldNow
        expect(secondEntered).toBe(false)

        // A relayed source writing to local disk (no target machine) is not blocked by the upload gate.
        yield* fromRelayed.gateWrite(Effect.sync(() => void (localWriteRan = true)))
        expect(localWriteRan).toBe(true)

        // Relayed sources share a separate home-global read gate (never deadlocking against the write gate).
        const readEntered = yield* Deferred.make<void>()
        const releaseRead = yield* Deferred.make<void>()
        let secondReadEntered = false
        const firstRead = yield* Effect.forkChild(
          fromRelayed.gateRead(
            Deferred.succeed(readEntered, undefined).pipe(Effect.andThen(Deferred.await(releaseRead))),
          ),
          { startImmediately: true },
        )
        yield* Deferred.await(readEntered)
        const fromPro = machines.transferPolicy({ source: pro.id })
        const secondRead = yield* Effect.forkChild(
          fromPro.gateRead(Effect.sync(() => void (secondReadEntered = true))),
          { startImmediately: true },
        )
        yield* Effect.yieldNow
        expect(secondReadEntered).toBe(false)

        // Failover: pro upgrades back to direct mid-transfer; the same policy handle unthrottles immediately.
        routes.set(pro.id, "direct")
        expect(toPro.chunkBytes()).toBe(4 * 1024 * 1024)
        let directReadRan = false
        yield* fromPro.gateRead(Effect.sync(() => void (directReadRan = true)))
        expect(directReadRan).toBe(true)
        yield* Deferred.succeed(releaseRead, undefined)
        yield* Fiber.join(firstRead)
        yield* Fiber.join(secondRead)
        expect(secondReadEntered).toBe(true)
        yield* toPro.gateWrite(Effect.sync(() => void (directWriteRan = true)))
        expect(directWriteRan).toBe(true)

        yield* Deferred.succeed(releaseFirst, undefined)
        yield* Fiber.join(first)
        yield* Fiber.join(second)
        expect(secondEntered).toBe(true)

        // Switching to custom relays updates existing handles to 256 KiB and 4 concurrent permits.
        machines.configureRelays("custom")
        expect(fromRelayed.chunkBytes()).toBe(256 * 1024)
        expect(toRelayed.chunkBytes()).toBe(256 * 1024)

        const releaseCustom = yield* Deferred.make<void>()
        const entered = yield* Effect.forEach([0, 1, 2, 3], () => Deferred.make<void>())
        let fifthEntered = false
        const holders = yield* Effect.forEach(entered, (gate) =>
          Effect.forkChild(
            toRelayed.gateWrite(Deferred.succeed(gate, undefined).pipe(Effect.andThen(Deferred.await(releaseCustom)))),
            { startImmediately: true },
          ),
        )
        yield* Effect.forEach(entered, (gate) => Deferred.await(gate))

        const fifth = yield* Effect.forkChild(
          toRelayed.gateWrite(Effect.sync(() => void (fifthEntered = true))),
          { startImmediately: true },
        )
        yield* Effect.yieldNow
        expect(fifthEntered).toBe(false)

        yield* Deferred.succeed(releaseCustom, undefined)
        yield* Effect.forEach(holders, Fiber.join)
        yield* Fiber.join(fifth)
        expect(fifthEntered).toBe(true)

        // Failover from relayed to direct on gpu updates existing handles back to 4 MiB.
        routes.set(gpu.id, "direct")
        expect(fromRelayed.chunkBytes()).toBe(4 * 1024 * 1024)
        expect(toRelayed.chunkBytes()).toBe(4 * 1024 * 1024)
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)
