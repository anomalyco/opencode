import { describe, expect, test } from "bun:test"
import { randomBytes } from "node:crypto"
import { makeFiles } from "@opencode/core/environment/index"
import { Identity } from "@opencode/core/machine/identity"
import { Link } from "@opencode/core/machine/link"
import { FromWorker, Instance, ToWorker } from "@opencode/core/machine/wire"
import { WorkerClient } from "@opencode/core/machine/worker-client"
import { Environment } from "@opencode/schema/environment"
import { Workspace } from "@opencode/schema/workspace"
import { CrossSpawnSpawner } from "@opencode/util/cross-spawn-spawner"
import { Cause, Deferred, Effect, Exit, Fiber, Queue, Schema, Stream } from "effect"
import { ChildProcess, ChildProcessSpawner } from "effect/process"
import {
  type Driver,
  EnvironmentDriver,
  type ExecProcess,
  type WebSocketLike,
  WorkerTransport,
  WorkspaceProvider,
} from "../src/environment/index"
import { acquireDriver, toEffectWorkspaceProvider } from "../src/internal/environment/promise"

const utf8 = new TextDecoder("utf-8", { fatal: true })
const bytes = (value: string) => new TextEncoder().encode(value)
const encodeFromWorker = Schema.encodeEffect(Schema.fromJsonString(FromWorker))
const decodeToWorker = Schema.decodeUnknownEffect(Schema.fromJsonString(ToWorker))

const readableFrom = (chunks: ReadonlyArray<Uint8Array>) =>
  new ReadableStream<Uint8Array>({
    start(controller) {
      for (const chunk of chunks) controller.enqueue(chunk)
      controller.close()
    },
  })

interface MockSocketSide extends WebSocketLike {
  readyState: number
  peer: MockSocketSide | undefined
  lastCloseCode: number | undefined
  open(): void
  dispatch(type: string, event?: unknown): void
}

function makeMockWebSocketPair(initialState = 1) {
  const makeSide = (): MockSocketSide => {
    const listeners = new Map<string, Set<(...args: unknown[]) => void>>()
    const side: MockSocketSide = {
      readyState: initialState,
      binaryType: "arraybuffer",
      peer: undefined,
      lastCloseCode: undefined,
      open() {
        if (side.readyState !== 0) return
        side.readyState = 1
        side.dispatch("open")
      },
      send(data: Uint8Array<ArrayBuffer>) {
        if (side.readyState !== 1) throw new Error("socket not open")
        const copy = new Uint8Array(data)
        queueMicrotask(() => {
          if (side.peer && side.peer.readyState === 1) {
            side.peer.dispatch("message", { data: copy })
          }
        })
      },
      close(code = 1000) {
        if (side.readyState >= 2) return
        side.readyState = 3
        side.lastCloseCode = code
        side.dispatch("close")
        if (side.peer && side.peer.readyState < 2) {
          side.peer.readyState = 3
          side.peer.lastCloseCode = code
          side.peer.dispatch("close")
        }
      },
      addEventListener(type: string, listener: ((event: { readonly data: unknown }) => void) | (() => void)) {
        let set = listeners.get(type)
        if (!set) {
          set = new Set()
          listeners.set(type, set)
        }
        set.add(listener as (...args: unknown[]) => void)
      },
      removeEventListener(type: string, listener: ((event: { readonly data: unknown }) => void) | (() => void)) {
        listeners.get(type)?.delete(listener as (...args: unknown[]) => void)
      },
      dispatch(type: string, event?: unknown) {
        for (const listener of [...(listeners.get(type) ?? [])]) listener(event)
      },
    }
    return side
  }
  const a = makeSide()
  const b = makeSide()
  a.peer = b
  b.peer = a
  return { a, b }
}

const makeSigner = (key: Identity.Key): Identity.Signer => ({
  publicKey: () => Effect.succeed(key.publicKey),
  sign: (payload) => Effect.succeed(key.sign(payload)),
})

const startMockWorker = (
  side: MockSocketSide,
  toWorkerQueue: Queue.Queue<Uint8Array, Cause.Done>,
  homeKey: Identity.Key,
  workerKey: Identity.Key,
) => {
  side.addEventListener("message", (event) => {
    Queue.offerUnsafe(toWorkerQueue, event.data as Uint8Array)
  })
  side.addEventListener("close", () => Queue.endUnsafe(toWorkerQueue))
  const workerCarrier: Link.Carrier = {
    send: (frame) => Effect.sync(() => side.send(new Uint8Array(frame))),
    receive: Queue.take(toWorkerQueue).pipe(Effect.mapError(() => new Link.Closed())),
  }
  const done = Deferred.makeUnsafe<void>()
  Effect.runFork(
    Effect.scoped(
      Effect.gen(function* () {
        const linked = yield* Link.connect(workerCarrier, { home: homeKey.publicKey, identity: workerKey })
        linked.send({
          type: "hello",
          protocol: 3,
          os: "linux",
          arch: "x64",
          home: "/home/sandbox",
          shell: "/bin/sh",
          instance: Instance.make(crypto.randomUUID()),
          processes: [],
        })
        yield* Stream.runForEach(linked.messages, (msg) =>
          Effect.sync(() => {
            if (msg.type === "fs" && msg.call === "stat") {
              linked.send({
                type: "fs",
                req: msg.req,
                ok: true,
                result: { type: "file", size: 9, mtimeMs: 1 },
              })
            }
          }),
        )
      }),
    ).pipe(Effect.ensuring(Effect.sync(() => Deferred.doneUnsafe(done, Exit.void))), Effect.ignore),
  )
  return done
}

describe("@opencode/sdk/environment — EnvironmentDriver", () => {
  test("adapts exec, stdin, file overrides, memoized options, and stream reuse guards", async () => {
    const seen: Array<{ command: string; args: ReadonlyArray<string>; cwd: string; stdinText: string }> = []
    let homeCalls = 0
    let rgCalls = 0

    const handle = EnvironmentDriver.make({
      options: {
        shell: "/bin/sh",
        home: async () => {
          homeCalls += 1
          return "/home/sandbox"
        },
        rg: async () => {
          rgCalls += 1
          return "/usr/bin/rg"
        },
        caseInsensitive: false,
      },
      files: {
        stat: async (target) => {
          if (target === "/missing") throw new Environment.NotFound({ path: target })
          if (target === "/boom") throw new Error("disk error")
          return { type: "file", size: 5, mtimeMs: 123 }
        },
        list: async (target) => {
          throw new Environment.WrongKind({ path: target, actual: "file" })
        },
      },
      async exec(input) {
        if (input.command === "fail-spawn") throw new Error("spawn rejected")
        const stdinText =
          input.stdin === "ignore"
            ? ""
            : utf8.decode(await new Response(input.stdin).arrayBuffer().then((buf) => new Uint8Array(buf)))
        seen.push({ command: input.command, args: input.args, cwd: input.cwd, stdinText })
        return {
          pid: 42,
          stdout: readableFrom([bytes("hello ")]),
          stderr: readableFrom([bytes("world")]),
          exitCode: Promise.resolve({ code: 0 }),
          kill() {},
        }
      },
    })

    await Effect.runPromise(
      Effect.scoped(
        Effect.gen(function* () {
          const core = yield* acquireDriver(handle)
          const files = makeFiles(core)
          expect(yield* files.stat("/exists")).toEqual({ type: "file", size: 5, mtimeMs: 123 })
          expect(yield* files.stat("/missing").pipe(Effect.flip)).toBeInstanceOf(Environment.NotFound)
          expect(yield* files.stat("/boom").pipe(Effect.flip)).toBeInstanceOf(Environment.Failed)
          expect(yield* files.list("/not-a-dir").pipe(Effect.flip)).toEqual(
            new Environment.WrongKind({ path: "/not-a-dir", actual: "file" }),
          )

          const options = core.options
          expect(options?.home).toBeDefined()
          expect(options?.rg).toBeDefined()
          if (options?.home) {
            expect(yield* options.home).toBe("/home/sandbox")
            expect(yield* options.home).toBe("/home/sandbox")
          }
          if (options?.rg) {
            expect(yield* options.rg).toBe("/usr/bin/rg")
            expect(yield* options.rg).toBe("/usr/bin/rg")
          }
          expect(homeCalls).toBe(1)
          expect(rgCalls).toBe(1)

          const spawnErr = yield* core.spawner
            .spawn(ChildProcess.make("fail-spawn", [], { cwd: "/work" }))
            .pipe(Effect.flip)
          expect(spawnErr._tag).toBe("PlatformError")

          const proc = yield* core.spawner.spawn(
            ChildProcess.make("echo", ["hi"], {
              cwd: "/work",
              env: { FOO: "bar" },
              stdin: Stream.make(bytes("from-stdin")),
            }),
          )
          expect(yield* Stream.mkString(Stream.decodeText(proc.stdout))).toBe("hello ")
          expect((yield* Stream.runDrain(proc.stdout).pipe(Effect.flip))._tag).toBe("PlatformError")
          expect((yield* Stream.runDrain(proc.all).pipe(Effect.flip))._tag).toBe("PlatformError")
          expect(yield* proc.exitCode).toBe(ChildProcessSpawner.ExitCode(0))
        }),
      ),
    )

    expect(seen).toEqual([{ command: "echo", args: ["hi"], cwd: "/work", stdinText: "from-stdin" }])
  })

  test("escalates kill with forceKillAfter to SIGKILL without aborting ExecInput.signal and cancels unread stderr", async () => {
    const signals: Array<string | undefined> = []
    let signalAbortedOnKill = false
    let stderrCancelled = false

    const handle = EnvironmentDriver.make({
      async exec(input) {
        let finish!: (res: { code: number | null; signal?: string }) => void
        const exitCode = new Promise<{ code: number | null; signal?: string }>((resolve) => {
          finish = resolve
        })
        return {
          pid: 99,
          stdout: readableFrom([bytes("alive")]),
          stderr: new ReadableStream<Uint8Array>({
            cancel() {
              stderrCancelled = true
            },
          }),
          exitCode,
          kill(sig) {
            signals.push(sig)
            if (sig === "SIGINT") signalAbortedOnKill = input.signal.aborted
            if (sig === "SIGKILL") finish({ code: null, signal: "SIGKILL" })
          },
        }
      },
    })

    await Effect.runPromise(
      Effect.scoped(
        Effect.gen(function* () {
          const core = yield* acquireDriver(handle)
          const hung = yield* core.spawner.spawn(ChildProcess.make("hang-kill", [], { cwd: "/work" }))
          yield* hung.kill({ killSignal: "SIGINT", forceKillAfter: "20 millis" })
          const exitErr = yield* hung.exitCode.pipe(Effect.flip)
          expect(exitErr._tag).toBe("PlatformError")
          expect(exitErr.reason.cause).toBeInstanceOf(CrossSpawnSpawner.KilledBySignal)
        }),
      ),
    )

    expect(signalAbortedOnKill).toBe(false)
    expect(signals).toEqual(["SIGINT", "SIGKILL"])
    expect(stderrCancelled).toBe(true)
  })

  test("waits for an in-flight close() on concurrent calls instead of resolving early", async () => {
    let closeStarted = 0
    let releaseClose!: () => void
    const closeGate = new Promise<void>((resolve) => {
      releaseClose = resolve
    })

    const handle = EnvironmentDriver.make({
      exec: async () => {
        throw new Error("unused")
      },
      async close() {
        closeStarted += 1
        await closeGate
      },
    })

    const c1 = handle.close()
    const c2 = handle.close()
    let c2Done = false
    void c2.then(() => {
      c2Done = true
    })
    await Promise.resolve()
    await Promise.resolve()
    expect(c2Done).toBe(false)
    releaseClose()
    await Promise.all([c1, c2])
    expect(c2Done).toBe(true)
    expect(closeStarted).toBe(1)
  })

  test("kills a late exec process, cancels streams, and suppresses unhandled exitCode rejection on abort", async () => {
    let resolveExec!: (proc: ExecProcess) => void
    const killed = Deferred.makeUnsafe<string | undefined>()
    let stdoutCancelled = false
    let stderrCancelled = false
    const handle = EnvironmentDriver.make({
      exec() {
        return new Promise<ExecProcess>((resolve) => {
          resolveExec = resolve
        })
      },
    })

    await Effect.runPromise(
      Effect.scoped(
        Effect.gen(function* () {
          const core = yield* acquireDriver(handle)
          const fiber = yield* Effect.forkChild(core.spawner.spawn(ChildProcess.make("slow", [], { cwd: "/work" })), {
            startImmediately: true,
          })
          yield* Fiber.interrupt(fiber)
          resolveExec({
            pid: 77,
            stdout: new ReadableStream<Uint8Array>({
              cancel() {
                stdoutCancelled = true
              },
            }),
            stderr: new ReadableStream<Uint8Array>({
              cancel() {
                stderrCancelled = true
              },
            }),
            exitCode: Promise.reject(new Error("killed after abort")),
            kill(sig) {
              Deferred.doneUnsafe(killed, Exit.succeed(sig))
            },
          })
          expect(yield* Deferred.await(killed)).toBe("SIGKILL")
        }),
      ),
    )

    expect(stdoutCancelled).toBe(true)
    expect(stderrCancelled).toBe(true)
  })

  test("marks file override errors caused by Link.Closed (direct or wrapped in ProviderError) as transient", async () => {
    const handle = EnvironmentDriver.make({
      files: {
        stat: async (target) => {
          if (target === "/wrapped") {
            throw new Workspace.ProviderError({ message: "transport closed", cause: new Link.Closed() })
          }
          throw new Link.Closed()
        },
      },
      exec: async () => {
        throw new Error("unused")
      },
    })

    await Effect.runPromise(
      Effect.scoped(
        Effect.gen(function* () {
          const core = yield* acquireDriver(handle)
          const files = makeFiles(core)
          const direct = yield* files.stat("/x").pipe(Effect.flip)
          expect(direct._tag).toBe("Environment.Failed")
          expect(direct._tag === "Environment.Failed" && direct.transient).toBe(true)

          const wrapped = yield* files.stat("/wrapped").pipe(Effect.flip)
          expect(wrapped._tag).toBe("Environment.Failed")
          expect(wrapped._tag === "Environment.Failed" && wrapped.transient).toBe(true)
        }),
      ),
    )
  })
})

describe("@opencode/sdk/environment — WorkspaceProvider", () => {
  test("adapts create, connect, saveBinding, suspendForIdle, destroy, and hostIdentity", async () => {
    const key = Identity.fromSeed(new Uint8Array(randomBytes(32)))
    const signer = makeSigner(key)
    const workspaceID = Workspace.ID.create()
    const events: string[] = []
    let verifiedSig = false

    const effectProvider = toEffectWorkspaceProvider(
      WorkspaceProvider.define({
        options: { shell: "sh", home: "/workspace" },
        async create({ workspaceID: id, hostIdentity }) {
          events.push("create")
          const pub = await hostIdentity.publicKey()
          const payload = bytes("hello-provider")
          const sig = await hostIdentity.sign(payload)
          verifiedSig = Identity.verify(pub, payload, sig)
          return { binding: { workspaceID: id, tag: "v1" } }
        },
        async connect({ binding, saveBinding }) {
          events.push(`connect:${binding.tag}`)
          await saveBinding({ ...binding, tag: "v2" })
          const mem = EnvironmentDriver.memory()
          await mem.symlink("/target", "/link")
          return mem
        },
        async suspendForIdle({ binding }) {
          events.push(`suspend:${binding.tag}`)
        },
        async destroy({ binding }) {
          events.push(`destroy:${binding?.tag ?? "none"}`)
        },
      }),
    )

    const saved: Workspace.Binding[] = []
    await Effect.runPromise(
      Effect.scoped(
        Effect.gen(function* () {
          const { binding } = yield* effectProvider.create({ workspaceID, hostIdentity: signer })
          const driver = yield* effectProvider.connect({
            workspaceID,
            binding,
            saveBinding: (next) => Effect.sync(() => void saved.push(next)),
            hostIdentity: signer,
          })
          const files = makeFiles(driver)
          yield* files.write("/a.txt", bytes("ok"))
          expect(utf8.decode((yield* files.read("/a.txt")).bytes)).toBe("ok")
          yield* effectProvider.suspendForIdle({ workspaceID, binding: saved[0]!, saveBinding: () => Effect.void })
          yield* effectProvider.destroy({ workspaceID, binding: saved[0]! })
        }),
      ),
    )

    expect(verifiedSig).toBe(true)
    expect(events).toEqual(["create", "connect:v1", "suspend:v2", "destroy:v2"])
  })

  test("enforces single-use Driver ownership and maps provider/saveBinding/unregistered errors to ProviderError", async () => {
    const key = Identity.fromSeed(new Uint8Array(randomBytes(32)))
    const signer = makeSigner(key)
    const workspaceID = Workspace.ID.create()

    const reusable = EnvironmentDriver.memory()
    await Effect.runPromise(Effect.scoped(acquireDriver(reusable)))
    expect(await Effect.runPromise(Effect.scoped(acquireDriver(reusable)).pipe(Effect.flip))).toBeInstanceOf(
      Workspace.ProviderError,
    )

    const closedMem = EnvironmentDriver.memory()
    await closedMem.close()
    expect(await Effect.runPromise(Effect.scoped(acquireDriver(closedMem)).pipe(Effect.flip))).toBeInstanceOf(
      Workspace.ProviderError,
    )

    let bogusClosed = 0
    const bogusProvider = toEffectWorkspaceProvider(
      WorkspaceProvider.define({
        async create() {
          throw new Error("boom-create")
        },
        async connect() {
          return {
            async close() {
              bogusClosed += 1
            },
          }
        },
        async suspendForIdle() {},
        async destroy() {},
      }),
    )
    expect(
      await Effect.runPromise(bogusProvider.create({ workspaceID, hostIdentity: signer }).pipe(Effect.flip)),
    ).toBeInstanceOf(Workspace.ProviderError)
    expect(
      await Effect.runPromise(
        Effect.scoped(
          bogusProvider.connect({ workspaceID, binding: {}, saveBinding: () => Effect.void, hostIdentity: signer }),
        ).pipe(Effect.flip),
      ),
    ).toBeInstanceOf(Workspace.ProviderError)
    expect(bogusClosed).toBe(1)

    const saveFailProvider = toEffectWorkspaceProvider(
      WorkspaceProvider.define({
        async create() {
          return { binding: {} }
        },
        async connect({ saveBinding }) {
          await saveBinding({ next: true })
          return EnvironmentDriver.memory()
        },
        async suspendForIdle() {},
        async destroy() {},
      }),
    )
    expect(
      await Effect.runPromise(
        Effect.scoped(
          saveFailProvider.connect({
            workspaceID,
            binding: {},
            saveBinding: () => Effect.die(new Error("db write failed")),
            hostIdentity: signer,
          }),
        ).pipe(Effect.flip),
      ),
    ).toBeInstanceOf(Workspace.ProviderError)
  })

  test("closes a late Driver if connect is interrupted before resolve", async () => {
    const key = Identity.fromSeed(new Uint8Array(randomBytes(32)))
    const signer = makeSigner(key)
    const workspaceID = Workspace.ID.create()
    let resolveConnect!: (driver: Driver) => void
    const lateClosed = Deferred.makeUnsafe<void>()

    const slowProvider = toEffectWorkspaceProvider(
      WorkspaceProvider.define({
        async create() {
          return { binding: {} }
        },
        connect() {
          return new Promise<Driver>((resolve) => {
            resolveConnect = resolve
          })
        },
        async suspendForIdle() {},
        async destroy() {},
      }),
    )

    await Effect.runPromise(
      Effect.scoped(
        Effect.gen(function* () {
          const fiber = yield* Effect.forkChild(
            slowProvider.connect({ workspaceID, binding: {}, saveBinding: () => Effect.void, hostIdentity: signer }),
            { startImmediately: true },
          )
          yield* Fiber.interrupt(fiber)
          resolveConnect(
            EnvironmentDriver.make({
              exec: async () => {
                throw new Error("unused")
              },
              close() {
                Deferred.doneUnsafe(lateClosed, Exit.void)
              },
            }),
          )
          yield* Deferred.await(lateClosed)
        }),
      ),
    )
  })
})

describe("@opencode/sdk/environment — WorkerTransport", () => {
  test("fromWebSocket attaches listeners synchronously on an already-OPEN socket and closes with scope", async () => {
    const homeKey = Identity.fromSeed(new Uint8Array(randomBytes(32)))
    const workerKey = Identity.fromSeed(new Uint8Array(randomBytes(32)))

    // Queue the worker's Noise message 1 FIRST, then call fromWebSocket in the SAME synchronous turn:
    // message 1's delivery microtask is ahead of anything deferred, so any `await` before
    // `addEventListener("message")` would drop message 1 and stall the handshake.
    const openPair = makeMockWebSocketPair(1)
    const openQueue = await Effect.runPromise(Queue.unbounded<Uint8Array, Cause.Done>())
    const openDone = startMockWorker(openPair.b, openQueue, homeKey, workerKey)
    const openPromise = WorkerTransport.fromWebSocket({
      id: Workspace.ID.create(),
      socket: openPair.a,
      peerKey: workerKey.publicKey,
      hostIdentity: {
        publicKey: async () => homeKey.publicKey,
        sign: async (payload) => homeKey.sign(payload),
      },
    })
    const handle = await openPromise
    await Effect.runPromise(
      Effect.scoped(
        Effect.gen(function* () {
          const core = yield* acquireDriver(handle)
          expect(yield* makeFiles(core).stat("/probe")).toEqual({ type: "file", size: 9, mtimeMs: 1 })
        }),
      ),
    )
    expect(openPair.a.lastCloseCode).toBe(1000)
    await Effect.runPromise(Deferred.await(openDone))
  })

  test("fromWebSocket handles CONNECTING sockets, rejects wrong peerKey, and dialWebSocket rejects bad URLs", async () => {
    const homeKey = Identity.fromSeed(new Uint8Array(randomBytes(32)))
    const workerKey = Identity.fromSeed(new Uint8Array(randomBytes(32)))
    const otherKey = Identity.fromSeed(new Uint8Array(randomBytes(32)))

    const connectingPair = makeMockWebSocketPair(0)
    const connectingPromise = WorkerTransport.fromWebSocket({
      id: Workspace.ID.create(),
      socket: connectingPair.a,
      peerKey: workerKey.publicKey,
      hostIdentity: {
        publicKey: async () => homeKey.publicKey,
        sign: async (payload) => homeKey.sign(payload),
      },
    })
    connectingPair.a.open()
    connectingPair.b.open()
    const connectingQueue = await Effect.runPromise(Queue.unbounded<Uint8Array, Cause.Done>())
    const connectingDone = startMockWorker(connectingPair.b, connectingQueue, homeKey, workerKey)
    const connectingHandle = await connectingPromise
    await connectingHandle.close()
    expect(connectingPair.a.lastCloseCode).toBe(1000)
    await Effect.runPromise(Deferred.await(connectingDone))

    const badKeyPair = makeMockWebSocketPair(1)
    const badKeyQueue = await Effect.runPromise(Queue.unbounded<Uint8Array, Cause.Done>())
    const badKeyDone = startMockWorker(badKeyPair.b, badKeyQueue, homeKey, workerKey)
    const badKeyPromise = WorkerTransport.fromWebSocket({
      id: Workspace.ID.create(),
      socket: badKeyPair.a,
      peerKey: otherKey.publicKey,
      hostIdentity: {
        publicKey: async () => homeKey.publicKey,
        sign: async (payload) => homeKey.sign(payload),
      },
    })
    await expect(badKeyPromise).rejects.toThrow()
    expect(badKeyPair.a.lastCloseCode).toBe(1000)
    await Effect.runPromise(Deferred.await(badKeyDone))

    await expect(
      WorkerTransport.dialWebSocket({
        id: Workspace.ID.create(),
        url: "not-a-valid-websocket-url",
        peerKey: workerKey.publicKey,
        hostIdentity: {
          publicKey: async () => homeKey.publicKey,
          sign: async (payload) => homeKey.sign(payload),
        },
      }),
    ).rejects.toThrow()
  })

  test("fromStdio speaks length-prefixed JSON, handles standalone close, and rejects refused hello", async () => {
    const makePipe = async (hello: FromWorker | Uint8Array) => {
      let stdoutController!: ReadableStreamDefaultController<Uint8Array>
      const stdout = new ReadableStream<Uint8Array>({
        start(controller) {
          stdoutController = controller
        },
      })
      const sendFrame = async (msg: FromWorker) => {
        const json = await Effect.runPromise(encodeFromWorker(msg))
        const frame = WorkerClient.encodeStdioFrame(bytes(json))
        if (frame._tag === "Failure") throw new Error("encode failed")
        stdoutController.enqueue(frame.success)
      }
      const decoder = WorkerClient.createStdioFrameDecoder()
      let closed = 0
      const stdin = new WritableStream<Uint8Array>({
        async write(chunk) {
          const parsed = decoder.push(chunk)
          if (parsed._tag === "Failure") throw new Error("decode failed")
          for (const payload of parsed.success) {
            const msg = await Effect.runPromise(decodeToWorker(utf8.decode(payload)))
            if (msg.type === "fs" && msg.call === "stat") {
              await sendFrame({
                type: "fs",
                req: msg.req,
                ok: true,
                result: { type: "directory", size: 0, mtimeMs: 7 },
              })
            }
          }
        },
      })
      if (hello instanceof Uint8Array) {
        const frame = WorkerClient.encodeStdioFrame(hello)
        if (frame._tag === "Failure") throw new Error("encode failed")
        stdoutController.enqueue(frame.success)
      } else {
        await sendFrame(hello)
      }
      return {
        stdin,
        stdout,
        getClosed: () => closed,
        close: () => {
          closed += 1
        },
      }
    }

    const validHello: FromWorker = {
      type: "hello",
      protocol: 3,
      os: "linux",
      arch: "x64",
      home: "/root",
      shell: "/bin/sh",
      instance: Instance.make(crypto.randomUUID()),
      processes: [],
    }

    const p1 = await makePipe(validHello)
    const h1 = await WorkerTransport.fromStdio({
      id: Environment.ID.make("pipe-box"),
      stdin: p1.stdin,
      stdout: p1.stdout,
      close: p1.close,
    })
    await Effect.runPromise(
      Effect.scoped(
        Effect.gen(function* () {
          const core = yield* acquireDriver(h1)
          expect(yield* makeFiles(core).stat("/workspace")).toEqual({ type: "directory", size: 0, mtimeMs: 7 })
        }),
      ),
    )
    expect(p1.getClosed()).toBe(1)

    const p2 = await makePipe(validHello)
    const h2 = await WorkerTransport.fromStdio({
      id: Environment.ID.make("pipe-box-2"),
      stdin: p2.stdin,
      stdout: p2.stdout,
      close: p2.close,
    })
    await h2.close()
    expect(p2.getClosed()).toBe(1)

    const p3 = await makePipe(bytes("not-a-valid-hello"))
    await expect(
      WorkerTransport.fromStdio({
        id: Environment.ID.make("pipe-box-3"),
        stdin: p3.stdin,
        stdout: p3.stdout,
        close: p3.close,
      }),
    ).rejects.toThrow()
    expect(p3.getClosed()).toBe(1)
  })
})
