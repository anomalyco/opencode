import { expect } from "bun:test"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Database } from "@opencode/core/database/database"
import { Environment } from "@opencode/core/environment/index"
import { KV } from "@opencode/core/kv"
import { Identity } from "@opencode/core/machine/identity"
import { Join } from "@opencode/core/machine/join"
import { Machine } from "@opencode/core/machine/index"
import { Machines } from "@opencode/core/machine/machines"
import { Global } from "@opencode/util/global"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { MachineTable } from "@opencode/core/machine/sql"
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
  Logger,
  Option,
  PlatformError,
  Queue,
  Scheduler,
  Schema,
  Scope,
  Stream,
} from "effect"
import { ChildProcess } from "effect/process"
import { TestClock } from "effect/testing"
import { makePeers, makeWorker, type Peers } from "./fixture/machine-worker"
import { tmpdirScoped } from "./fixture/tmpdir"
import { it, testEffect } from "./lib/effect"

const machineID = (name: string) => Environment.ID.make(name)
const bytes = (value: string) => new TextEncoder().encode(value)
const text = (value: Uint8Array) => new TextDecoder().decode(value)
const cause = (error: PlatformError.PlatformError) => error.reason.cause

const dial = (machines: Machines.Interface, id: Environment.ID) =>
  makeWorker({ connect: (connection) => machines.connect(id, connection) })

/** The recovery id of an unconfirmed forward, read from the error's value rather than its message. */
const forwardID = (error: Machines.PeerError) => {
  if (!(error instanceof Machines.ForwardUnknown)) throw new Error("expected the forward recovery error")
  return error.forwardID
}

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
  AppNodeBuilder.build(LayerNode.group([Database.node, KV.node, Machines.node, Identity.node]), [
    tempGlobal(directory),
    ...replacements,
  ])

const tempLayers = (directory: string) =>
  buildLayers(directory, [Database.node.replace(Database.configured({ path: path.join(directory, "opencode.db") }))])

// Holds the first write of a `join` or the delete of a `remove` so a test can interleave another call while it waits.
const holdBuilder = <T extends object>(
  builder: T,
  gate: Deferred.Deferred<void>,
  entered: Deferred.Deferred<void>,
): T =>
  new Proxy(builder, {
    get(target, property) {
      const value = (target as unknown as Record<PropertyKey, unknown>)[property]
      if (typeof value !== "function") return value
      const call = value as (...args: unknown[]) => unknown
      if (property === "get" || property === "run")
        return (...args: unknown[]) =>
          Deferred.succeed(entered, undefined).pipe(
            Effect.andThen(Deferred.await(gate)),
            Effect.andThen(call.apply(target, args) as Effect.Effect<unknown>),
          )
      return (...args: unknown[]) => holdBuilder(call.apply(target, args) as object, gate, entered)
    },
  })

const holdWrites = (db: Database.Interface["db"], gate: Deferred.Deferred<void>, entered: Deferred.Deferred<void>) =>
  new Proxy(db, {
    get(target, property) {
      const value = (target as unknown as Record<PropertyKey, unknown>)[property]
      if (typeof value !== "function") return value
      const call = value as (...args: unknown[]) => unknown
      // KV writes pass through: a join spends its join string before it reaches the machine table.
      if (property === "update" || property === "delete")
        return (...args: unknown[]) =>
          args[0] === MachineTable
            ? holdBuilder(call.apply(target, args) as object, gate, entered)
            : call.apply(target, args)
      return call.bind(target)
    },
  })

const gatedDatabase = (directory: string, gate: Deferred.Deferred<void>, entered: Deferred.Deferred<void>) =>
  Layer.effect(
    Database.Service,
    Effect.gen(function* () {
      const real = yield* Database.Service
      return Database.Service.of({ db: holdWrites(real.db, gate, entered) })
    }),
  ).pipe(
    Layer.provide(
      Database.layer({ path: path.join(directory, "opencode.db") }).pipe(
        Layer.provide(Layer.succeed(Global.Service, Global.make({ data: directory, state: directory }))),
      ),
    ),
  )

const gatedIdentity = (key: Uint8Array, gate: Deferred.Deferred<void>, entered: Deferred.Deferred<void>) => {
  let calls = 0
  return Layer.succeed(Identity.Service, {
    // The first invite loads the key as usual; the second parks between its yields and its checks.
    publicKey: () =>
      Effect.suspend(() => {
        calls++
        if (calls < 2) return Effect.succeed(key)
        return Deferred.succeed(entered, undefined).pipe(
          Effect.andThen(Deferred.await(gate)),
          Effect.andThen(Effect.succeed(key)),
        )
      }),
    sign: () => Effect.die("unused"),
    seed: () => Effect.die("unused"),
  })
}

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

const invite = (machines: Machines.Interface, id: Environment.ID, replace = false) =>
  machines
    .invite(id, { reach: [{ type: "url", url: "https://home.example" }], replace })
    .pipe(Effect.map((text) => Option.getOrThrow(Join.decode(text))))

it.effect("pairs a machine from a printed join string and identifies it after a rebuild", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const layers = tempLayers(tmp.path)
    const key = new Uint8Array(32).fill(9)
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const id = yield* machines.add("gpu")
        const printed = yield* invite(machines, id)
        expect(printed.home).toEqual(yield* (yield* Identity.Service).publicKey())
        expect(printed.reach).toEqual([{ type: "url", url: "https://home.example" }])
        expect(yield* machines.join({ secret: printed.secret, key })).toBe(id)
        expect(yield* machines.list()).toEqual([Machines.Info.make({ id, status: { type: "offline" } })])
        expect(yield* machines.identify(key)).toBe(id)
        const worker = yield* dial(machines, id)
        yield* worker.restore
        expect(yield* machines.list()).toEqual([
          Machines.Info.make({ id, status: { type: "online", os: "linux", arch: "x64" } }),
        ])
        yield* worker.cut
      }),
    ).pipe(Effect.provide(layers, { local: true }))
    yield* Effect.gen(function* () {
      const machines = yield* Machines.Service
      expect(yield* machines.identify(key)).toBe(machineID("gpu"))
      expect((yield* machines.list())[0]?.status.type).toBe("offline")
    }).pipe(Effect.provide(layers, { local: true }))
  }),
)

it.effect("honours a join string printed before the service was rebuilt and spends it once", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const layers = tempLayers(tmp.path)
    const key = new Uint8Array(32).fill(9)
    const printed = yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const id = yield* machines.add("gpu")
        return yield* invite(machines, id)
      }),
    ).pipe(Effect.provide(layers, { local: true }))
    // A cold service, as after a Durable Object eviction, still honours the string the old one printed.
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        expect(yield* machines.join({ secret: printed.secret, key })).toBe(machineID("gpu"))
        expect(
          yield* machines.join({ secret: printed.secret, key: new Uint8Array(32).fill(7) }).pipe(Effect.flip),
        ).toBeInstanceOf(Machines.InvalidJoin)
      }),
    ).pipe(Effect.provide(layers, { local: true }))
    // Spent on the KV side too: a third service cannot redeem it again.
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        expect(yield* machines.identify(key)).toBe(machineID("gpu"))
        expect(
          yield* machines.join({ secret: printed.secret, key: new Uint8Array(32).fill(7) }).pipe(Effect.flip),
        ).toBeInstanceOf(Machines.InvalidJoin)
      }),
    ).pipe(Effect.provide(layers, { local: true }))
  }),
)

it.effect("clears a stored join string when its machine is removed", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const layers = tempLayers(tmp.path)
    const printed = yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const id = yield* machines.add("gpu")
        const printed = yield* invite(machines, id)
        yield* machines.remove(id)
        return printed
      }),
    ).pipe(Effect.provide(layers, { local: true }))
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        yield* machines.add("gpu")
        expect(
          yield* machines.join({ secret: printed.secret, key: new Uint8Array(32).fill(9) }).pipe(Effect.flip),
        ).toBeInstanceOf(Machines.InvalidJoin)
      }),
    ).pipe(Effect.provide(layers, { local: true }))
  }),
)

it.effect("refuses a stored join string that expired while the service was away", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const layers = tempLayers(tmp.path)
    const printed = yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const id = yield* machines.add("gpu")
        const printed = yield* invite(machines, id)
        yield* TestClock.adjust("6 minutes")
        return printed
      }),
    ).pipe(Effect.provide(layers, { local: true }))
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        expect(
          yield* machines.join({ secret: printed.secret, key: new Uint8Array(32).fill(9) }).pipe(Effect.flip),
        ).toBeInstanceOf(Machines.InvalidJoin)
      }),
    ).pipe(Effect.provide(layers, { local: true }))
  }),
)

it.effect("spends a join secret once, expires it and refuses a stranger, all as one error", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const id = yield* machines.add("gpu")
        const key = new Uint8Array(32).fill(9)
        const printed = yield* invite(machines, id)
        const stranger = yield* machines.join({ secret: new Uint8Array(32).fill(8), key }).pipe(Effect.flip)
        yield* machines.join({ secret: printed.secret, key })
        const again = yield* machines.join({ secret: printed.secret, key }).pipe(Effect.flip)
        // The stranger's try did not spend the real secret above, which joined once.
        expect(stranger).toBeInstanceOf(Machines.InvalidJoin)
        expect(again).toBeInstanceOf(Machines.InvalidJoin)
        expect(again.message).toBe(stranger.message)

        const late = yield* invite(machines, id, true)
        yield* TestClock.adjust("6 minutes")
        const expired = yield* machines.join({ secret: late.secret, key }).pipe(Effect.flip)
        expect(expired).toBeInstanceOf(Machines.InvalidJoin)
        expect(expired.message).toBe(stranger.message)
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("refuses an oversized join string before writing KV or clobbering an existing invite", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const kv = yield* KV.Service
        const id = yield* machines.add("gpu")
        const oversized = [{ type: "url" as const, url: "https://home.example/" + "a".repeat(4_000) }]

        expect(yield* machines.invite(id, { reach: oversized }).pipe(Effect.flip)).toBeInstanceOf(Machines.JoinTooLong)
        expect((yield* kv.scan({ prefix: "machine.invite:" })).entries).toEqual([])
        expect(yield* machines.invite(machineID("ghost"), { reach: oversized }).pipe(Effect.flip)).toBeInstanceOf(
          Machines.NotFound,
        )

        // A subsequent oversized invite preserves the existing valid invitation; paired precedence beats JoinTooLong.
        const valid = yield* invite(machines, id)
        expect(yield* machines.invite(id, { reach: oversized }).pipe(Effect.flip)).toBeInstanceOf(Machines.JoinTooLong)
        expect(yield* machines.join({ secret: valid.secret, key: new Uint8Array(32).fill(9) })).toBe(id)
        expect(yield* machines.invite(id, { reach: oversized }).pipe(Effect.flip)).toBeInstanceOf(
          Machines.AlreadyPaired,
        )
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("invalidates the older join string when a machine is invited again", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const id = yield* machines.add("gpu")
        const key = new Uint8Array(32).fill(9)
        const first = yield* invite(machines, id)
        const second = yield* invite(machines, id)
        expect(yield* machines.join({ secret: first.secret, key }).pipe(Effect.flip)).toBeInstanceOf(
          Machines.InvalidJoin,
        )
        expect(yield* machines.join({ secret: second.secret, key })).toBe(id)
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("replaces a paired machine's key only when asked, and the old key stops identifying it", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const id = yield* machines.add("gpu")
        const old = new Uint8Array(32).fill(9)
        const next = new Uint8Array(32).fill(7)
        yield* machines.join({ secret: (yield* invite(machines, id)).secret, key: old })
        expect(yield* invite(machines, id).pipe(Effect.flip)).toBeInstanceOf(Machines.AlreadyPaired)
        yield* machines.join({ secret: (yield* invite(machines, id, true)).secret, key: next })
        expect(yield* machines.identify(old).pipe(Effect.flip)).toBeInstanceOf(Machines.UnknownKey)
        expect(yield* machines.identify(next)).toBe(id)
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("refuses a key another machine already wears and spends the refused secret", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const gpu = yield* machines.add("gpu")
        const box = yield* machines.add("box")
        const key = new Uint8Array(32).fill(9)
        yield* machines.join({ secret: (yield* invite(machines, gpu)).secret, key })
        const printed = yield* invite(machines, box)
        expect(yield* machines.join({ secret: printed.secret, key }).pipe(Effect.flip)).toBeInstanceOf(
          Machines.InvalidJoin,
        )
        expect(
          yield* machines.join({ secret: printed.secret, key: new Uint8Array(32).fill(7) }).pipe(Effect.flip),
        ).toBeInstanceOf(Machines.InvalidJoin)
        expect(yield* machines.identify(key)).toBe(gpu)
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("refuses a key that is not 32 bytes without spending the secret", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const gpu = yield* machines.add("gpu")
        const printed = yield* invite(machines, gpu)
        for (const key of [new Uint8Array(), new Uint8Array(31).fill(9), new Uint8Array(33).fill(9)])
          expect(yield* machines.join({ secret: printed.secret, key }).pipe(Effect.flip)).toBeInstanceOf(
            Machines.InvalidJoin,
          )
        expect(yield* machines.identify(new Uint8Array()).pipe(Effect.flip)).toBeInstanceOf(Machines.UnknownKey)
        expect(yield* machines.join({ secret: printed.secret, key: new Uint8Array(32).fill(9) })).toBe(gpu)
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("drops a pending join string when the machine is removed and refuses work for a stranger", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const id = yield* machines.add("gpu")
        const printed = yield* invite(machines, id)
        yield* machines.remove(id)
        // A fresh machine of the same name would accept the old secret if removal had left it pending.
        yield* machines.add("gpu")
        expect(
          yield* machines.join({ secret: printed.secret, key: new Uint8Array(32).fill(9) }).pipe(Effect.flip),
        ).toBeInstanceOf(Machines.InvalidJoin)
        expect(yield* invite(machines, machineID("ghost")).pipe(Effect.flip)).toBeInstanceOf(Machines.NotFound)
        expect(yield* machines.identify(new Uint8Array(32).fill(9)).pipe(Effect.flip)).toBeInstanceOf(
          Machines.UnknownKey,
        )
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("refuses an invite whose machine is paired while it loads the home key", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const gate = yield* Deferred.make<void>()
    const entered = yield* Deferred.make<void>()
    const layers = buildLayers(tmp.path, [
      Database.node.replace(Database.configured({ path: path.join(tmp.path, "opencode.db") })),
      Identity.node.replace(gatedIdentity(new Uint8Array(32).fill(5), gate, entered)),
    ])
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const id = yield* machines.add("gpu")
        const first = yield* invite(machines, id)
        const pending = yield* Effect.forkChild(
          machines.invite(id, { reach: [{ type: "url", url: "https://home.example" }] }),
          {
            startImmediately: true,
          },
        )
        yield* Deferred.await(entered)
        const key = new Uint8Array(32).fill(9)
        yield* machines.join({ secret: first.secret, key })
        yield* Deferred.succeed(gate, undefined)
        const late = yield* Fiber.join(pending).pipe(Effect.exit)
        expect(late._tag === "Failure" && Cause.squash(late.cause)).toBeInstanceOf(Machines.AlreadyPaired)
        expect(yield* machines.identify(key)).toBe(id)
      }),
    ).pipe(Effect.provide(layers, { local: true }))
  }),
)

it.effect("never pairs two joins when the name is invited again mid-join", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const gate = yield* Deferred.make<void>()
    const entered = yield* Deferred.make<void>()
    const layers = buildLayers(tmp.path, [Database.node.replace(gatedDatabase(tmp.path, gate, entered))])
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const id = yield* machines.add("gpu")
        const first = yield* invite(machines, id)
        const oldKey = new Uint8Array(32).fill(9)
        const joining = yield* Effect.forkChild(machines.join({ secret: first.secret, key: oldKey }), {
          startImmediately: true,
        })
        yield* Deferred.await(entered)
        const second = yield* invite(machines, id)
        const newKey = new Uint8Array(32).fill(7)
        const later = yield* Effect.forkChild(machines.join({ secret: second.secret, key: newKey }), {
          startImmediately: true,
        })
        yield* Deferred.succeed(gate, undefined)
        expect(yield* Fiber.join(joining)).toBe(id)
        const late = yield* Fiber.join(later).pipe(Effect.exit)
        expect(late._tag === "Failure" && Cause.squash(late.cause)).toBeInstanceOf(Machines.InvalidJoin)
        expect(yield* machines.identify(oldKey)).toBe(id)
        expect(yield* machines.identify(newKey).pipe(Effect.flip)).toBeInstanceOf(Machines.UnknownKey)
      }),
    ).pipe(Effect.provide(layers, { local: true }))
  }),
)

it.effect("fails a join that was in flight when its machine was removed and re-added", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const gate = yield* Deferred.make<void>()
    const entered = yield* Deferred.make<void>()
    const layers = buildLayers(tmp.path, [Database.node.replace(gatedDatabase(tmp.path, gate, entered))])
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const id = yield* machines.add("gpu")
        const printed = yield* invite(machines, id)
        const removing = yield* Effect.forkChild(machines.remove(id), { startImmediately: true })
        yield* Deferred.await(entered)
        const reading = yield* Effect.forkChild(machines.add("gpu"), { startImmediately: true })
        const joining = yield* Effect.forkChild(
          machines.join({ secret: printed.secret, key: new Uint8Array(32).fill(9) }),
          { startImmediately: true },
        )
        yield* Deferred.succeed(gate, undefined)
        yield* Fiber.join(removing)
        expect(yield* Fiber.join(reading)).toBe(id)
        const late = yield* Fiber.join(joining).pipe(Effect.exit)
        expect(late._tag === "Failure" && Cause.squash(late.cause)).toBeInstanceOf(Machines.InvalidJoin)
        expect((yield* machines.list()).map((machine) => machine.status.type)).toEqual(["unpaired"])
      }),
    ).pipe(Effect.provide(layers, { local: true }))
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
      .select({ key: MachineTable.key })
      .from(MachineTable)
      .where(eq(MachineTable.id, id))
      .get()
      .pipe(Effect.orDie)
  })

it.effect("an interrupted join leaves the machine paired on disk and in memory, or its invitation still good", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        let steps = 0
        for (; steps < 10_000; steps++) {
          const id = yield* machines.add(`gpu-${steps}`)
          const printed = yield* invite(machines, id)
          const key = new Uint8Array(randomBytes(32))
          if (!(yield* interruptAfter(machines.join({ secret: printed.secret, key }), steps))) break
          const paired = Option.isSome(yield* machines.identify(key).pipe(Effect.option))
          expect([steps, paired]).toEqual([steps, (yield* stored(id))?.key != null])
          if (!paired) expect(yield* machines.join({ secret: printed.secret, key })).toBe(id)
        }
        expect(steps).toBeGreaterThan(10)
        expect(steps).toBeLessThan(10_000)
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("an interrupted remove forgets the machine on disk and in memory, or in neither", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        let steps = 0
        for (; steps < 10_000; steps++) {
          const id = yield* machines.add(`gpu-${steps}`)
          const key = new Uint8Array(randomBytes(32))
          yield* machines.join({ secret: (yield* invite(machines, id)).secret, key })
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
    const id = yield* machines.add(name)
    const invite = yield* machines.invite(id, { reach: [{ type: "url", url: "https://home.example" }] })
    const key = randomBytes(32)
    yield* machines.join({ secret: Option.getOrThrow(Join.decode(invite)).secret, key })
    const worker = yield* makeWorker({ connect: (connection) => machines.connect(id, connection) }, peers)
    yield* worker.restore
    return { id, worker, key: key.toString("base64url"), files: Environment.makeFiles(worker.files) }
  })

/** A connected pair and the ports shared by the forward tests. */
const forwardPair = (
  machines: Machines.Interface,
): Effect.Effect<
  {
    peers: Peers
    gpu: Effect.Success<ReturnType<typeof pairedPeer>>
    pro: Effect.Success<ReturnType<typeof pairedPeer>>
    from: { machine: Environment.ID; port: number }
    to: { machine: Environment.ID; port: number }
  },
  unknown,
  Scope.Scope
> =>
  Effect.gen(function* () {
    const peers = makePeers()
    const gpu = yield* pairedPeer(machines, "gpu", peers)
    const pro = yield* pairedPeer(machines, "pro", peers)
    return {
      peers,
      gpu,
      pro,
      from: { machine: gpu.id, port: 3000 },
      to: { machine: pro.id, port: 8000 },
    }
  })

type ForwardPair = Effect.Success<ReturnType<typeof forwardPair>>

/** A forward the worker processed, but whose reply the home never received. */
const unansweredForward = (
  machines: Machines.Interface,
  pair: ForwardPair,
  type: "peer-allow" | "peer-forward" = "peer-forward",
) =>
  Effect.gen(function* () {
    const initial = yield* machines.forward(pair.from, pair.to)
    yield* machines.unforward(initial)
    const worker = type === "peer-allow" ? pair.pro.worker : pair.gpu.worker
    worker.drop("home", "peer")
    const pending = yield* Effect.forkChild(machines.forward(pair.from, pair.to).pipe(Effect.flip), {
      startImmediately: true,
    })
    yield* TestClock.adjust("60 seconds")
    return yield* Fiber.join(pending)
  })

it.effect("keeps a forward cleanup id across a home restart", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    const peers = makePeers()
    const gpu = machineID("gpu")
    const pro = machineID("pro")
    let home: Machines.Interface | undefined
    const worker = (id: Environment.ID) =>
      makeWorker(
        {
          connect: (connection) => {
            if (!home) return Effect.die("home is not running")
            return home.connect(id, connection)
          },
        },
        peers,
      )
    const sender = yield* worker(gpu)
    const receiver = yield* worker(pro)
    const layers = tempLayers(tmp.path)
    const id = yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        home = machines
        for (const name of [gpu, pro]) {
          yield* machines.add(name)
          const printed = yield* invite(machines, name)
          yield* machines.join({ secret: printed.secret, key: randomBytes(32) })
        }
        yield* sender.restore
        yield* receiver.restore
        const id = yield* machines.forward({ machine: gpu, port: 3000 }, { machine: pro, port: 8000 })
        expect(peers.forwards.size).toBe(1)
        expect(peers.allows.size).toBe(1)
        yield* sender.cut
        yield* receiver.cut
        return id
      }).pipe(Effect.provide(layers, { local: true })),
    )
    const logs: Array<unknown> = []
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        home = machines
        expect(JSON.stringify(logs)).toContain(id)
        expect(JSON.stringify(logs)).not.toContain([...peers.allows.keys()][0])
        expect(yield* machines.unforward(id).pipe(Effect.flip)).toBeInstanceOf(Machine.Unknown)
        yield* sender.restore
        yield* receiver.restore
        expect(yield* machines.unforward(id)).toBe(true)
        expect(peers.forwards.size).toBe(0)
        expect(peers.allows.size).toBe(0)
        expect(yield* machines.unforward(id)).toBe(false)
      }).pipe(Effect.provide(layers, { local: true })),
    ).pipe(Effect.provide(Logger.layer([Logger.make(({ message }) => void logs.push(message))])))
  }),
)

it.effect("does not give a forward grant to a replacement worker", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const pair = yield* forwardPair(machines)
        const id = yield* machines.forward(pair.from, pair.to)
        const printed = yield* invite(machines, pair.pro.id, true)
        yield* machines.join({ secret: printed.secret, key: randomBytes(32) })
        expect(yield* machines.unforward(id).pipe(Effect.flip)).toBeInstanceOf(Machine.Unknown)
        expect(pair.pro.worker.received.filter((message) => message.type === "peer-revoke")).toHaveLength(0)
        expect(pair.peers.forwards.size).toBe(0)
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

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
        const peers = makePeers()
        const gpu = yield* pairedPeer(machines, "gpu", peers)
        const pro = yield* pairedPeer(machines, "pro", peers)
        yield* gpu.files.write("/a", bytes("one"))
        yield* machines.copy({ machine: gpu.id, path: "/a" }, { machine: pro.id, path: "/b" })
        const link = requestSent(gpu.worker.received, "peer-connect")!.link
        const forward = yield* machines.forward({ machine: gpu.id, port: 3000 }, { machine: pro.id, port: 8000 })

        const replacement = randomBytes(32)
        yield* machines.join({ secret: (yield* invite(machines, gpu.id, true)).secret, key: replacement })

        // The worker the old key proved no longer serves the machine, and its processes and forward went with it.
        expect((yield* machines.list()).find((machine) => machine.id === gpu.id)?.status).toEqual({ type: "offline" })
        expect(yield* machines.identify(Buffer.from(gpu.key, "base64url")).pipe(Effect.flip)).toBeInstanceOf(
          Machines.UnknownKey,
        )
        expect(yield* machines.identify(replacement)).toBe(gpu.id)
        // The forward record is kept: the replaced key cannot be revoked through its replacement, so cleanup reports
        // an unknown outcome until the caller checks the original worker and forgets the record with force.
        expect(yield* machines.unforward(forward).pipe(Effect.flip)).toBeInstanceOf(Machines.ForwardUnknown)
        expect(yield* machines.unforward(forward, { force: true })).toBe(true)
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

it.effect("refuses a key another process already paired, as one join refusal", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const db = (yield* Database.Service).db
        const gpu = yield* machines.add("gpu")
        const key = new Uint8Array(32).fill(9)
        // Another process paired `box` with this key after this one loaded the table, so only the unique index knows.
        yield* db
          .insert(MachineTable)
          .values({ id: machineID("box"), key: Buffer.from(key).toString("base64url"), time_created: 0 })
          .run()
          .pipe(Effect.orDie)
        const printed = yield* invite(machines, gpu)
        expect(yield* machines.join({ secret: printed.secret, key }).pipe(Effect.flip)).toBeInstanceOf(
          Machines.InvalidJoin,
        )
        expect(yield* machines.identify(key).pipe(Effect.flip)).toBeInstanceOf(Machines.UnknownKey)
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
        const id = yield* machines.add("gpu")
        yield* machines.join({ secret: (yield* invite(machines, id)).secret, key })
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
    const id = yield* machines.add(name)
    const key = randomBytes(32)
    yield* machines.join({ secret: (yield* invite(machines, id)).secret, key })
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

it.effect("keeps the forward record when its receiver was removed while it was granted", () =>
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
        const error = yield* Fiber.join(forwarding).pipe(Effect.flip)
        expect(error).toBeInstanceOf(Machines.ForwardUnknown)
        const cleanupID = (error as Machines.ForwardUnknown).forwardID
        const revoked = listener.sent.flatMap((message) => (message.type === "peer-revoke" ? [message.token] : []))
        expect(revoked).toContain(allow.token)
        expect(listener.sent.map((message) => message.type)).toContain("peer-close")
        // The unconfirmed record is kept for a retry, and only force forgets it.
        expect(yield* machines.unforward(cleanupID).pipe(Effect.flip)).toBeInstanceOf(Machine.Unknown)
        expect(yield* machines.unforward(cleanupID, { force: true })).toBe(true)
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect(
  "attributes PeerFailed to fromID when fromID is removed, re-added, and re-paired with the same key while linking",
  () =>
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
          const readded = yield* machines.add("gpu")
          yield* machines.join({ secret: (yield* invite(machines, readded)).secret, key: gpu.key })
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

it.effect(
  "applies transferPolicy symmetrically for chunkBytes and read/write gates, and re-evaluates on failover",
  () =>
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
                  describe: () => ({ type: "iroh", route: { path: routes.get(id) ?? "direct", rtt: 120 } }),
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
            toRelayed.gateWrite(
              Deferred.succeed(firstEntered, undefined).pipe(Effect.andThen(Deferred.await(releaseFirst))),
            ),
            { startImmediately: true },
          )
          yield* Deferred.await(firstEntered)

          // A second relayed target blocks behind the home-global public permit.
          routes.set(pro.id, "relayed")
          const toPro = machines.transferPolicy({ target: pro.id })
          const second = yield* Effect.forkChild(toPro.gateWrite(Effect.sync(() => void (secondEntered = true))), {
            startImmediately: true,
          })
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
              toRelayed.gateWrite(
                Deferred.succeed(gate, undefined).pipe(Effect.andThen(Deferred.await(releaseCustom))),
              ),
              { startImmediately: true },
            ),
          )
          yield* Effect.forEach(entered, (gate) => Deferred.await(gate))

          const fifth = yield* Effect.forkChild(toRelayed.gateWrite(Effect.sync(() => void (fifthEntered = true))), {
            startImmediately: true,
          })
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

it.effect("leaves no grant or listener when a worker refuses a forward", () =>
  Effect.gen(function* () {
    for (const [type, message] of [
      ["peer-allow", "port is unavailable"],
      ["peer-forward", "port is busy"],
    ] as const) {
      const tmp = yield* tmpdirScoped()
      yield* Effect.scoped(
        Effect.gen(function* () {
          const machines = yield* Machines.Service
          const pair = yield* forwardPair(machines)
          const worker = type === "peer-allow" ? pair.pro.worker : pair.gpu.worker
          worker.refuse(type, message)
          const error = yield* machines.forward(pair.from, pair.to).pipe(Effect.flip)
          expect(error).toBeInstanceOf(Machine.PeerFailed)
          expect(error.message).toContain(message)
          expect(pair.peers.allows.size).toBe(0)
          expect(pair.peers.forwards.size).toBe(0)
          if (type === "peer-allow")
            expect(pair.gpu.worker.received.map((entry) => entry.type)).not.toContain("peer-forward")
        }),
      ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
    }
  }),
)

it.effect("revokes both ends when one refuses", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const pair = yield* forwardPair(machines)
        const id = yield* machines.forward(pair.from, pair.to)
        pair.pro.worker.refuse("peer-revoke", "not ready")
        expect(yield* machines.unforward(id).pipe(Effect.flip)).toBeInstanceOf(Machines.ForwardUnknown)
        expect(pair.gpu.worker.received.map((message) => message.type)).toContain("peer-revoke")
        expect(pair.pro.worker.received.map((message) => message.type)).toContain("peer-revoke")
        expect(pair.peers.forwards.size).toBe(0)
        expect(yield* machines.unforward(id)).toBe(true)
        expect(pair.peers.allows.size).toBe(0)
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("refuses the server itself as a forward end", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const gpu = yield* pairedPeer(machines, "gpu", makePeers())
        const error = yield* machines
          .forward({ machine: Environment.localID, port: 3000 }, { machine: gpu.id, port: 8000 })
          .pipe(Effect.flip)
        expect(error).toBeInstanceOf(Machine.PeerFailed)
        expect(error.message).toContain(Machines.LOCAL_PEER_REASON)
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("forgets a forward record it can no longer read", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const kv = yield* KV.Service
        const id = crypto.randomUUID()
        yield* kv.set(`machine.forward:${id}`, { unreadable: true })
        expect(yield* machines.unforward(id).pipe(Effect.flip)).toBeInstanceOf(Machines.ForwardRecordInvalid)
        expect(yield* machines.unforward(id, { force: true })).toBe(true)
        expect(yield* machines.unforward(id)).toBe(false)
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("clears a pending forward after its peer link is gone", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const pair = yield* forwardPair(machines)
        const id = forwardID(yield* unansweredForward(machines, pair))
        yield* pair.gpu.worker.restart
        yield* pair.pro.worker.restart
        expect(yield* machines.unforward(id)).toBe(true)
        expect(pair.peers.forwards.size).toBe(0)
        expect(pair.peers.allows.size).toBe(0)
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("drops forward records when their peer link is replaced", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const pair = yield* forwardPair(machines)
        yield* pair.gpu.files.write("/a", bytes("one"))
        const id = yield* machines.forward(pair.from, pair.to)
        yield* pair.pro.worker.restart
        yield* machines.copy({ machine: pair.gpu.id, path: "/a" }, { machine: pair.pro.id, path: "/b" })
        expect(yield* machines.unforward(id)).toBe(false)
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("keeps the cleanup id when a delayed forward runs after a revoke", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const peers = makePeers()
        const pro = yield* pairedPeer(machines, "pro", peers)
        const gpu = yield* machines.add("gpu")
        yield* machines.join({ secret: (yield* invite(machines, gpu)).secret, key: randomBytes(32) })
        let delayed: (() => void) | undefined
        const worker = yield* makeWorker(
          {
            connect: (connection) =>
              machines.connect(gpu, {
                ...connection,
                send: (message) => {
                  if (message.type === "peer-forward") {
                    delayed = () => connection.send(message)
                    return
                  }
                  connection.send(message)
                },
              }),
          },
          peers,
        )
        yield* worker.restore
        const pending = yield* Effect.forkChild(
          machines.forward({ machine: gpu, port: 3000 }, { machine: pro.id, port: 8000 }).pipe(Effect.flip),
          { startImmediately: true },
        )
        yield* TestClock.adjust("60 seconds")
        const id = forwardID(yield* Fiber.join(pending))
        if (!delayed) throw new Error("expected the delayed request")
        expect(yield* machines.unforward(id).pipe(Effect.flip)).toBeInstanceOf(Machine.Unknown)
        delayed()
        expect(peers.forwards.size).toBe(1)
        expect(yield* machines.unforward(id).pipe(Effect.flip)).toBeInstanceOf(Machine.Unknown)
        expect(peers.forwards.size).toBe(0)
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)

it.effect("keeps a cleanup id when a forward reply is lost", () =>
  Effect.gen(function* () {
    for (const type of ["peer-allow", "peer-forward"] as const) {
      const tmp = yield* tmpdirScoped()
      yield* Effect.scoped(
        Effect.gen(function* () {
          const machines = yield* Machines.Service
          const pair = yield* forwardPair(machines)
          const id = forwardID(yield* unansweredForward(machines, pair, type))
          expect(yield* machines.unforward(id).pipe(Effect.flip)).toBeInstanceOf(Machine.Unknown)
          expect(pair.peers.allows.size).toBe(0)
          expect(pair.peers.forwards.size).toBe(0)
        }),
      ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
    }
  }),
)

it.effect("cleans up a forward when its caller interrupts before the reply", () =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    yield* Effect.scoped(
      Effect.gen(function* () {
        const machines = yield* Machines.Service
        const pair = yield* forwardPair(machines)
        const initial = yield* machines.forward(pair.from, pair.to)
        yield* machines.unforward(initial)
        pair.gpu.worker.drop("home", "peer")
        const pending = yield* Effect.forkChild(machines.forward(pair.from, pair.to), { startImmediately: true })
        yield* Effect.yieldNow
        expect(pair.peers.forwards.size).toBe(1)
        yield* Fiber.interrupt(pending)
        expect(pair.peers.allows.size).toBe(0)
        expect(pair.peers.forwards.size).toBe(0)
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
        expect(text((yield* pro.files.read("/c")).bytes)).toBe("one")
        expect(pro.worker.received.map((message) => message.type)).not.toContain("peer-revoke")
      }),
    ).pipe(Effect.provide(tempLayers(tmp.path), { local: true }))
  }),
)
