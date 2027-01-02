import { describe, expect } from "bun:test"
import { randomBytes } from "node:crypto"
import { posix, win32 } from "node:path"
import { Cause, Deferred, Effect, Fiber, Layer, Queue, Result, Schema, Sink, Stream } from "effect"
import { ChildProcess, ChildProcessSpawner } from "effect/process"
import { TestClock } from "effect/testing"
import { Environment, EnvironmentDriver, makeMemoryDriver } from "@opencode/core/environment/index"
import { KV } from "@opencode/core/kv"
import { Identity } from "@opencode/core/machine/identity"
import { Link } from "@opencode/core/machine/link"
import { FromWorker, type Hello, Instance, ToWorker } from "@opencode/core/machine/wire"
import { WorkerClient } from "@opencode/core/machine/worker-client"
import { Workspace } from "@opencode/core/workspace"
import { WorkspaceProvider } from "@opencode/core/workspace/provider"
import { makeWorker } from "./fixture/machine-worker"
import { it } from "./lib/effect"

const encodeFromWorker = Schema.encodeEffect(Schema.fromJsonString(FromWorker))
const decodeToWorker = Schema.decodeUnknownEffect(Schema.fromJsonString(ToWorker))
const text = (value: string) => new TextEncoder().encode(value)
const utf8 = new TextDecoder("utf-8", { fatal: true })


const kvStoreLayer = (store: Map<string, KV.Value>) =>
  Identity.kvLayer.pipe(
    Layer.provide(
      Layer.succeed(
        KV.Service,
        KV.Service.of({
          get: (key) => Effect.sync(() => store.get(key)),
          set: (key, value) => Effect.sync(() => void store.set(key, value)),
          remove: (key) => Effect.sync(() => void store.delete(key)),
          scan: () => Effect.succeed({ entries: [] }),
        }),
      ),
    ),
  )


describe("WorkerClient.fromConnection", () => {
  it.effect("gives a Windows worker Windows path rules and its shell, and any other worker a POSIX sh", () =>
    Effect.gen(function* () {
      const serve = (system: Pick<Hello, "os" | "home" | "shell">) =>
        WorkerClient.fromConnection(Environment.ID.make("box"), {
          hello: {
            type: "hello",
            protocol: 5,
            arch: "x64",
            instance: Instance.make(crypto.randomUUID()),
            processes: [],
            ...system,
          },
          send: () => {},
          messages: Stream.never,
        })

      const windows = yield* serve({ os: "win32", home: "C:\\Users\\worker", shell: "pwsh" })
      expect(windows.options.path).toBe(win32)
      expect(windows.options.shell).toBe("pwsh")
      expect(yield* windows.options.home!).toBe("C:\\Users\\worker")

      const linux = yield* serve({ os: "linux", home: "/home/worker" })
      expect(linux.options.path).toBe(posix)
      expect(linux.options.shell).toBe("sh")
    }),
  )
})

describe("EnvironmentDriver.lazy", () => {
  it.effect("acquires and releases per operation and blocks remote drivers from claiming local", () =>
    Effect.gen(function* () {
      const events: string[] = []
      const memory = makeMemoryDriver()
      const driver = EnvironmentDriver.lazy(
        Effect.acquireRelease(
          Effect.sync(() => {
            events.push("acquire")
            return memory
          }),
          () => Effect.sync(() => void events.push("release")),
        ),
        {
          module: "TestDriver",
          spawnDescription: "failed to connect",
          options: {
            home: Effect.succeed("/home/sandbox"),
            shell: "sh",
            local: true,
          } as unknown as Environment.Driver["options"],
        },
      )
      const env = Environment.workspace(Workspace.ID.make("wrk_lazy"), driver)
      expect(env.local).toBe(false)
      expect(env.shell).toBe("sh")
      expect(yield* env.home!).toBe("/home/sandbox")
      expect(events).toEqual([])

      yield* env.files.write("/hello.txt", text("world"))
      expect(utf8.decode((yield* env.files.read("/hello.txt")).bytes)).toBe("world")
      expect(events).toEqual(["acquire", "release", "acquire", "release"])
    }),
  )

  it.effect("maps acquire failures to Environment.Failed and PlatformError", () =>
    Effect.gen(function* () {
      const failing = EnvironmentDriver.lazy(Effect.fail(new Error("offline")), {
        module: "TestDriver",
        spawnDescription: "failed to connect",
      })
      const fileErr = yield* Environment.makeFiles(failing).stat("/x").pipe(Effect.flip)
      expect(fileErr._tag).toBe("Environment.Failed")
      expect(fileErr._tag === "Environment.Failed" && fileErr.transient).toBeUndefined()
      const closedDriver = EnvironmentDriver.lazy(Effect.fail(new Link.Closed()), {
        module: "TestDriver",
        spawnDescription: "closed",
      })
      const closedErr = yield* Environment.makeFiles(closedDriver).stat("/x").pipe(Effect.flip)
      expect(closedErr._tag === "Environment.Failed" && closedErr.transient).toBe(true)

      const wrappedClosedDriver = EnvironmentDriver.lazy(
        Effect.fail(new WorkspaceProvider.Error({ message: "closed", cause: new Link.Closed() })),
        {
          module: "TestDriver",
          spawnDescription: "wrapped closed",
        },
      )
      const wrappedClosedErr = yield* Environment.makeFiles(wrappedClosedDriver).stat("/x").pipe(Effect.flip)
      expect(wrappedClosedErr._tag === "Environment.Failed" && wrappedClosedErr.transient).toBe(true)

      const transientFailedDriver = EnvironmentDriver.lazy(
        Effect.fail(new Environment.Failed({ path: "/x", cause: new Error("drop"), transient: true })),
        {
          module: "TestDriver",
          spawnDescription: "transient failed",
        },
      )
      const transientFailedErr = yield* Environment.makeFiles(transientFailedDriver).stat("/x").pipe(Effect.flip)
      expect(transientFailedErr._tag === "Environment.Failed" && transientFailedErr.transient).toBe(true)

      const nonTransientProviderDriver = EnvironmentDriver.lazy(
        Effect.fail(new WorkspaceProvider.Error({ message: "permanent", cause: new Error("bad") })),
        {
          module: "TestDriver",
          spawnDescription: "permanent",
        },
      )
      const nonTransientErr = yield* Environment.makeFiles(nonTransientProviderDriver).stat("/x").pipe(Effect.flip)
      expect(nonTransientErr._tag).toBe("Environment.Failed")
      expect(nonTransientErr._tag === "Environment.Failed" && nonTransientErr.transient).toBeUndefined()

      const spawnErr = yield* failing.spawner.spawn(ChildProcess.make("echo", ["hi"])).pipe(Effect.flip)
      expect(spawnErr._tag).toBe("PlatformError")
      expect(spawnErr.message).toContain("failed to connect")
    }),
  )
})

describe("Identity.kvLayer", () => {
  it.effect("generates one key under concurrent reads, persists across rebuilds, and signs", () =>
    Effect.gen(function* () {
      const store = new Map<string, KV.Value>()
      const first = yield* Effect.gen(function* () {
        const identity = yield* Identity.Service
        return yield* Effect.all([identity.publicKey(), identity.publicKey(), identity.seed()], {
          concurrency: "unbounded",
        })
      }).pipe(Effect.provide(kvStoreLayer(store)))
      expect(first[0]).toEqual(first[1])
      expect(first[2]).toHaveLength(32)
      expect(store.size).toBe(1)

      const restored = yield* Effect.gen(function* () {
        const identity = yield* Identity.Service
        return { pub: yield* identity.publicKey(), sig: yield* identity.sign(text("hello")) }
      }).pipe(Effect.provide(kvStoreLayer(store)))
      expect(restored.pub).toEqual(first[0])
      expect(Identity.verify(restored.pub, text("hello"), restored.sig)).toBe(true)
    }),
  )

  it.effect("rejects malformed KV values with Identity.InvalidKey", () =>
    Effect.gen(function* () {
      const store = new Map<string, KV.Value>()
      const valid = Buffer.from(randomBytes(32)).toString("base64url")
      for (const corrupted of [123, "not-32-bytes", `${valid}!!`, `${valid}=`]) {
        store.set("machine.home-key", corrupted)
        const err = yield* Effect.flatMap(Identity.Service, (id) => id.publicKey()).pipe(
          Effect.provide(kvStoreLayer(store)),
          Effect.flip,
        )
        expect(err._tag).toBe("Identity.InvalidKey")
      }
    }),
  )
})

describe("WorkerClient.stdio", () => {
  const id = Environment.ID.make("ssh-box")

  it.effect("frames and incrementally decodes split headers and multi-frame chunks within bounds", () =>
    Effect.sync(() => {
      // Type-level guard: ChildProcessHandle must satisfy StdioPipe directly.
      const _check = (handle: ChildProcessSpawner.ChildProcessHandle): WorkerClient.StdioPipe => handle
      void _check

      const f1 = Result.getOrThrow(WorkerClient.encodeStdioFrame(text("alpha")))
      const f2 = Result.getOrThrow(WorkerClient.encodeStdioFrame(text("beta")))
      const combined = new Uint8Array(f1.byteLength + f2.byteLength)
      combined.set(f1, 0)
      combined.set(f2, f1.byteLength)

      const batch = WorkerClient.createStdioFrameDecoder()
      expect(Result.getOrThrow(batch.push(combined)).map((bytes) => utf8.decode(bytes))).toEqual(["alpha", "beta"])
      expect(batch.hasPartial()).toBe(false)

      const bytewise = WorkerClient.createStdioFrameDecoder()
      const collected = Array.from({ length: combined.byteLength }, (_, i) =>
        Result.getOrThrow(bytewise.push(combined.subarray(i, i + 1))).map((bytes) => utf8.decode(bytes)),
      ).flat()
      expect(collected).toEqual(["alpha", "beta"])
      expect(bytewise.hasPartial()).toBe(false)

      expect(Result.isFailure(WorkerClient.encodeStdioFrame(new Uint8Array(0)))).toBe(true)
      const tooBig = new Uint8Array(4)
      new DataView(tooBig.buffer).setUint32(0, Link.MAX_MESSAGE + 1, false)
      expect(Result.isFailure(WorkerClient.createStdioFrameDecoder().push(tooBig))).toBe(true)
    }),
  )

  it.effect("runs files and commands over split length-prefixed stdio chunks", () =>
    Effect.gen(function* () {
      const toClient = yield* Queue.unbounded<Uint8Array, Cause.Done>()
      const fromClient = yield* Queue.unbounded<Uint8Array, Cause.Done>()
      const ready = yield* Deferred.make<void>()

      const worker = yield* makeWorker({
        connect: (connection) =>
          Effect.gen(function* () {
            const sendFramed = (message: FromWorker) =>
              Effect.flatMap(encodeFromWorker(message), (json) =>
                Effect.sync(() => {
                  const frame = Result.getOrThrow(WorkerClient.encodeStdioFrame(text(json)))
                  Queue.offerUnsafe(toClient, frame.subarray(0, 2))
                  Queue.offerUnsafe(toClient, frame.subarray(2))
                }),
              )

            yield* sendFramed(connection.hello)
            yield* Deferred.succeed(ready, undefined)

            const peerDecoder = WorkerClient.createStdioFrameDecoder()
            yield* Effect.raceFirst(
              Stream.runForEach(connection.messages, sendFramed),
              Stream.runForEach(Stream.fromQueue(fromClient), (chunk) =>
                Effect.gen(function* () {
                  for (const payload of yield* Effect.fromResult(peerDecoder.push(chunk))) {
                    connection.send(yield* decodeToWorker(utf8.decode(payload)))
                  }
                }),
              ),
            )
          }),
      })
      yield* worker.restore
      yield* Deferred.await(ready)

      const driver = yield* WorkerClient.stdio(id, {
        stdin: Sink.forEach((chunk) => Effect.sync(() => void Queue.offerUnsafe(fromClient, chunk))),
        stdout: Stream.fromQueue(toClient),
      })
      const env = Environment.make(id, driver)
      expect(yield* env.home!).toBe("/home/worker")

      yield* env.files.write("/pipe.txt", text("over stdio"))
      expect(utf8.decode((yield* env.files.read("/pipe.txt")).bytes)).toBe("over stdio")

      const proc = yield* env.spawner.spawn(ChildProcess.make("/bin/echo", ["pipe"], { cwd: "/" }))
      const run = worker.runs[0]
      yield* run.print("pipe\n")
      yield* run.exit(0)
      expect(yield* Stream.mkString(Stream.decodeText(proc.all))).toBe("pipe\n")
      expect(yield* proc.exitCode).toBe(ChildProcessSpawner.ExitCode(0))
    }),
  )

  it.effect("refuses zero-length, truncated-at-EOF, or timed-out hello frames", () =>
    Effect.gen(function* () {
      for (const bad of [new Uint8Array([0, 0, 0, 0]), new Uint8Array([0, 0])]) {
        const err = yield* WorkerClient.stdio(id, { stdin: Sink.drain, stdout: Stream.succeed(bad) }).pipe(Effect.flip)
        expect(err).toEqual(new Link.Refused())
      }

      const stalling = yield* Effect.forkChild(
        WorkerClient.stdio(id, { stdin: Sink.drain, stdout: Stream.never }).pipe(Effect.flip),
        { startImmediately: true },
      )
      yield* TestClock.adjust("10 seconds")
      expect(yield* Fiber.join(stalling)).toEqual(new Link.Refused())
    }),
  )
})
