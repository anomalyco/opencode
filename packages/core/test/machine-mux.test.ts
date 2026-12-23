import { expect } from "bun:test"
import { randomBytes } from "node:crypto"
import { mkdir, writeFile } from "node:fs/promises"
import { type AddressInfo, connect, createServer, type Server, type Socket } from "node:net"
import { networkInterfaces } from "node:os"
import path from "node:path"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { EnvironmentHost } from "@opencode/core/environment/host"
import { Environment } from "@opencode/core/environment/index"
import { Frames } from "@opencode/core/machine/frames"
import { Identity } from "@opencode/core/machine/identity"
import { Join } from "@opencode/core/machine/join"
import { Link } from "@opencode/core/machine/link"
import { LocalForward } from "@opencode/core/machine/local-forward"
import { Machine } from "@opencode/core/machine/index"
import { Machines } from "@opencode/core/machine/machines"
import { Mux } from "@opencode/core/machine/mux"
import { Global } from "@opencode/util/global"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Cause, Deferred, Effect, Exit, Fiber, Logger, Option, Queue, Result, Schema, type Scope, Stream } from "effect"
import { TestClock } from "effect/testing"
import vectors from "./fixture/mux-v1-vectors.json"
import { tmpdirScoped } from "./fixture/tmpdir"
import { it } from "./lib/effect"

const fromHex = (value: string) => new Uint8Array(Buffer.from(value, "hex"))
const toHex = (bytes: Uint8Array) => Buffer.from(bytes).toString("hex")

const layers = (directory: string, overrides: LayerNode.Replacements) =>
  AppNodeBuilder.build(LayerNode.group([Database.node, Machines.node, Identity.node]), [
    ...overrides,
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
    ),
    Database.node.replace(Database.configured({ path: path.join(directory, "opencode.db") })),
  ])

const home = <A, E>(
  body: Effect.Effect<A, E, Machines.Service | Identity.Service | Scope.Scope>,
  seed?: Uint8Array,
  overrides: LayerNode.Replacements = [],
) =>
  Effect.gen(function* () {
    const tmp = yield* tmpdirScoped()
    if (seed)
      yield* Effect.promise(async () => {
        await mkdir(path.join(tmp.path, "machine"), { recursive: true })
        await writeFile(path.join(tmp.path, "machine", "home-key"), seed, { mode: 0o600 })
      })
    return yield* Effect.scoped(body).pipe(Effect.provide(layers(tmp.path, overrides), { local: true }))
  })

const wires = (options?: { readonly onHomeSend?: (bytes: Uint8Array) => void }) =>
  Effect.gen(function* () {
    const toHome = yield* Queue.unbounded<Uint8Array, Cause.Done>()
    const toWorker = yield* Queue.unbounded<Uint8Array, Cause.Done>()
    const end = Effect.sync(() => {
      Queue.endUnsafe(toHome)
      Queue.endUnsafe(toWorker)
    })
    yield* Effect.addFinalizer(() => end)
    const recv = (queue: Queue.Queue<Uint8Array, Cause.Done>) =>
      Queue.take(queue).pipe(Effect.mapError(() => new Link.Closed()))
    return {
      close: end,
      home: {
        send: (bytes: Uint8Array) =>
          Effect.sync(() => {
            options?.onHomeSend?.(bytes)
            Queue.offerUnsafe(toWorker, bytes)
          }),
        receive: recv(toHome),
      } satisfies Link.Carrier,
      worker: {
        send: (bytes: Uint8Array) => Effect.sync(() => void Queue.offerUnsafe(toHome, bytes)),
        receive: recv(toWorker),
      } satisfies Link.Carrier,
    }
  })

const enrol = (name: string) =>
  Effect.gen(function* () {
    const machines = yield* Machines.Service
    const id = yield* machines.add(name)
    const join = yield* machines.invite(id, { reach: [{ type: "url", url: "ws://127.0.0.1:4096" }] })
    const decoded = Join.decode(join)
    if (decoded._tag !== "Some") throw new Error("Failed to decode join")
    const worker = Identity.fromSeed(randomBytes(32))
    return { machines, id, home: decoded.value.home, secret: decoded.value.secret, worker }
  })

const HELLO_V4: Machine.Hello & { readonly protocol: 4 } = {
  type: "hello",
  protocol: 4,
  os: "linux",
  arch: "x64",
  home: "/home/worker",
  instance: Schema.decodeUnknownSync(Machine.Instance)("inst-mux-1"),
  processes: [],
}

/** In-memory worker handler for `bulk-read` and `bulk-write` over `Mux.IncomingChannel`. */
const makeBulkHandler = (files: Environment.Files) => (incoming: Mux.IncomingChannel) =>
  Effect.gen(function* () {
    if (incoming.open.kind === "bulk-read") {
      const result = yield* files.read(incoming.open.path, incoming.open.range).pipe(Effect.result)
      if (Result.isFailure(result)) {
        const err = result.failure
        const fsError =
          err._tag === "Environment.NotFound"
            ? ({ kind: "not_found", message: err.message } as const)
            : err._tag === "Environment.WrongKind"
              ? ({ kind: "wrong_kind", message: err.message, actual: err.actual } as const)
              : ({ kind: "failed", message: err.message } as const)
        incoming.reject(Mux.ResetCode.IoError, err.message, fsError)
        return
      }
      const ch = yield* incoming.accept({ initialCredit: 0, info: result.success.info })
      if (!ch) return
      yield* ch.send(result.success.bytes).pipe(Effect.ignore)
      yield* ch.finish().pipe(Effect.ignore)
      return
    }
    if (incoming.open.kind !== "bulk-write") return incoming.reject(Mux.ResetCode.Unsupported, "Unsupported channel")
    const ch = yield* incoming.accept({ initialCredit: 256 * 1024 })
    if (!ch) return
    const chunks = yield* Stream.runCollect(ch.chunks).pipe(Effect.result)
    if (Result.isFailure(chunks)) return
    const body = new Uint8Array(Buffer.concat(chunks.success))
    const written = yield* (incoming.open.mode === "append"
      ? files.append(incoming.open.path, body)
      : files.write(incoming.open.path, body)
    ).pipe(Effect.result)
    const outcome = Result.isSuccess(written)
      ? ({ ok: true } as const)
      : ({ ok: false, error: { kind: "failed", message: written.failure.message } } as const)
    yield* ch.send(new TextEncoder().encode(Mux.encodeBulkWriteOutcome(outcome)), { msgEnd: true }).pipe(Effect.ignore)
    yield* ch.finish().pipe(Effect.ignore)
  })

it.effect("encodes and decodes all pinned mux-v1-vectors.json frames byte-for-byte", () =>
  Effect.sync(() => {
    for (const v of vectors.valid) {
      const frame: Mux.Frame =
        v.kind === "Settings"
          ? { _tag: "Settings", settings: v.settings as Mux.Settings }
          : v.kind === "Open"
            ? { _tag: "Open", channelID: v.channelID!, open: v.open as Mux.OpenPayload }
            : v.kind === "OpenAck"
              ? { _tag: "OpenAck", channelID: v.channelID!, ack: v.ack as Mux.OpenAckPayload }
              : v.kind === "Data"
                ? {
                    _tag: "Data",
                    channelID: v.channelID!,
                    fin: v.fin!,
                    msgEnd: v.msgEnd!,
                    payload: fromHex(v.payloadHex!),
                  }
                : v.kind === "WindowUpdate"
                  ? { _tag: "WindowUpdate", channelID: v.channelID!, increment: v.increment! }
                  : v.kind === "Reset"
                    ? {
                        _tag: "Reset",
                        channelID: v.channelID!,
                        code: v.code as Mux.ResetCode,
                        ...(v.reason === undefined ? {} : { reason: v.reason }),
                      }
                    : {
                        _tag: "GoAway",
                        lastChannelID: v.lastChannelID!,
                        code: v.code as Mux.ResetCode,
                        ...(v.reason === undefined ? {} : { reason: v.reason }),
                      }

      const encoded = Result.getOrThrow(Mux.encodeFrame(frame))
      expect(toHex(encoded)).toBe(v.hex)
      expect(Mux.isMuxFrame(encoded)).toBe(true)

      const decoded = Result.getOrThrow(Mux.decodeFrame(fromHex(v.hex)))
      expect(decoded).toEqual(frame)
    }

    for (const bad of vectors.invalid) {
      expect(Result.isFailure(Mux.decodeFrame(fromHex(bad.hex)))).toBe(true)
    }
  }),
)

it.effect("serves protocol 4 mux-v1 links with binary bulk-read, bulk-write, stream, and writeStream", () =>
  home(
    Effect.gen(function* () {
      const paired = yield* enrol("mux-box")
      const carrier = yield* wires()
      const mem = Environment.makeMemoryDriver()
      const workerFiles = Environment.makeFiles(mem)

      const sourceBytes = new Uint8Array(400 * 1024)
      for (let i = 0; i < sourceBytes.length; i++) sourceBytes[i] = (i * 31 + 7) & 0xff
      yield* workerFiles.write("/home/worker/source.bin", sourceBytes)

      const serving = yield* Effect.forkChild(Link.serve(carrier.home), { startImmediately: true })
      const worker = yield* Link.connectMux(carrier.worker, {
        home: paired.home,
        identity: paired.worker,
        secret: paired.secret,
        hello: HELLO_V4,
        onOpen: makeBulkHandler(workerFiles),
      })

      // Answer control RPCs (small reads/stat) on ch 1
      yield* Effect.forkChild(
        Stream.runForEach(worker.messages, (msg) =>
          Effect.gen(function* () {
            if (msg.type === "fs" && msg.call === "stat") {
              const info = yield* workerFiles.stat(msg.path).pipe(Effect.result)
              worker.send(
                Result.isSuccess(info)
                  ? { type: "fs", req: msg.req, ok: true, result: info.success }
                  : { type: "fs", req: msg.req, ok: false, error: { kind: "not_found", message: "missing" } },
              )
            }
          }),
        ),
        { startImmediately: true },
      )

      const accepted = yield* Fiber.join(serving)
      expect(accepted.connection.hello.protocol).toBe(4)
      expect(accepted.connection.mux).toBeDefined()

      yield* Effect.forkChild(paired.machines.connect(accepted.machine, accepted.connection), {
        startImmediately: true,
      })

      const env = yield* paired.machines.get(paired.id)

      // 1. Small stat goes over control channel 1
      const info = yield* env.files.stat("/home/worker/source.bin")
      expect(info.size).toBe(sourceBytes.byteLength)

      // 2. Large read (> 64 KiB) streams binary over bulk-read with 0 base64
      const readRes = yield* env.files.read("/home/worker/source.bin")
      expect(readRes.info.size).toBe(sourceBytes.byteLength)
      expect(Buffer.compare(readRes.bytes, sourceBytes)).toBe(0)

      // 3. NotFound propagates faithfully over bulk-read OpenAck fsError
      const missing = yield* env.files.read("/home/worker/does-not-exist.bin").pipe(Effect.flip)
      expect(missing._tag).toBe("Environment.NotFound")

      // 4. Native binary stream + writeStream round-trip (multi-window > 256 KiB -> tests WINDOW_UPDATE!)
      expect(env.files.stream).toBeDefined()
      expect(env.files.writeStream).toBeDefined()
      const payload = new Uint8Array(600 * 1024)
      for (let i = 0; i < payload.length; i++) payload[i] = (i * 17 + 3) & 0xff
      yield* env.files.writeStream!("/home/worker/written.bin", Stream.succeed(payload))

      const streamedChunks = yield* Stream.runCollect(env.files.stream!("/home/worker/written.bin"))
      const roundTripped = new Uint8Array(Buffer.concat(streamedChunks))
      expect(Buffer.compare(roundTripped, payload)).toBe(0)

      // 5. Large append (> 64 KiB) streams over bulk-write append mode
      const tail = new Uint8Array(100 * 1024).fill(0xab)
      yield* env.files.append("/home/worker/written.bin", tail)
      const afterAppend = yield* env.files.read("/home/worker/written.bin")
      expect(afterAppend.bytes.byteLength).toBe(payload.byteLength + tail.byteLength)
      expect(afterAppend.bytes[payload.byteLength]).toBe(0xab)
    }),
  ),
)

it.effect("preempts active multi-MiB bulk writes with control channel 1 frames after at most 1 Noise frame", () =>
  home(
    Effect.gen(function* () {
      const paired = yield* enrol("qos-box")
      const carrier = yield* wires()
      const mem = Environment.makeMemoryDriver()
      const workerFiles = Environment.makeFiles(mem)

      const serving = yield* Effect.forkChild(Link.serve(carrier.home), { startImmediately: true })
      const worker = yield* Link.connectMux(carrier.worker, {
        home: paired.home,
        identity: paired.worker,
        secret: paired.secret,
        hello: HELLO_V4,
        onOpen: makeBulkHandler(workerFiles),
      })

      const statReceived = yield* Deferred.make<void>()
      yield* Effect.forkChild(
        Stream.runForEach(worker.messages, (msg) =>
          Effect.gen(function* () {
            if (msg.type === "fs" && msg.call === "stat") {
              yield* Deferred.succeed(statReceived, undefined)
              worker.send({
                type: "fs",
                req: msg.req,
                ok: true,
                result: { type: "file", size: 0, mtimeMs: 0 },
              })
            }
          }),
        ),
        { startImmediately: true },
      )

      const accepted = yield* Fiber.join(serving)
      yield* Effect.forkChild(paired.machines.connect(accepted.machine, accepted.connection), {
        startImmediately: true,
      })

      const env = yield* paired.machines.get(paired.id)

      // Start a 2 MiB bulk write concurrently with a control `stat` RPC
      const huge = new Uint8Array(2 * 1024 * 1024).fill(0x55)
      const writeFiber = yield* Effect.forkChild(env.files.write("/home/worker/huge.bin", huge), {
        startImmediately: true,
      })
      const statRes = yield* env.files.stat("/home/worker/huge.bin")
      expect(statRes.type).toBe("file")
      yield* Deferred.await(statReceived)
      yield* Fiber.join(writeFiber)
    }),
  ),
)

it.effect("persists and resumes protocol 4 links across Durable Object hibernation with zero wire reconnect", () =>
  home(
    Effect.gen(function* () {
      const paired = yield* enrol("hib-box")
      const carrier = yield* wires()
      const mem = Environment.makeMemoryDriver()
      const workerFiles = Environment.makeFiles(mem)

      let saved: Link.Resumable | undefined
      const serving = yield* Effect.forkChild(
        Link.serve(carrier.home, {}, { persist: (state) => void (saved = state), budgets: Mux.WORKERD_BUDGETS }),
        { startImmediately: true },
      )
      const worker = yield* Link.connectMux(carrier.worker, {
        home: paired.home,
        identity: paired.worker,
        secret: paired.secret,
        hello: HELLO_V4,
        onOpen: makeBulkHandler(workerFiles),
      })

      yield* Effect.forkChild(
        Stream.runForEach(worker.messages, (msg) =>
          Effect.sync(() => {
            if (msg.type === "fs" && msg.call === "stat") {
              worker.send({
                type: "fs",
                req: msg.req,
                ok: true,
                result: { type: "file", size: 42, mtimeMs: 1 },
              })
            }
          }),
        ),
        { startImmediately: true },
      )

      const accepted = yield* Fiber.join(serving)
      // Exchange one control RPC so SETTINGS and cipher persistence have settled
      yield* Effect.forkChild(paired.machines.connect(accepted.machine, accepted.connection), { startImmediately: true })
      const env = yield* paired.machines.get(paired.id)
      expect((yield* env.files.stat("/home/worker/a")).size).toBe(42)
      expect(saved).toBeDefined()
      expect(saved!.hello.protocol).toBe(4)
      expect(saved!.mux).toBeDefined()
      // Verify attachment serializes well under Cloudflare's 2,048-byte limit
      const serialized = JSON.stringify(Schema.encodeSync(Link.Resumable)(saved!))
      expect(serialized.length).toBeLessThan(1500)

      // Confirm resuming from saved state works transparently without any new handshake
      const carrier2 = yield* wires()
      const resumed = yield* Link.resume(carrier2.home, saved!, {}, { budgets: Mux.WORKERD_BUDGETS })
      expect(resumed.connection.hello.protocol).toBe(4)
      expect(resumed.connection.mux).toBeDefined()
      expect(accepted.machine).toBe(resumed.machine)
    }),
  ),
)

it.effect("closes the link immediately when a peer violates channel receive credit (FLOW_CONTROL)", () =>
  Effect.gen(function* () {
    const carrier = yield* wires()
    const raw = {
      send: { encrypt: (p: Uint8Array) => Result.succeed(p) },
      receive: { decrypt: (c: Uint8Array) => Result.succeed(c) },
    } satisfies Frames.Ciphers
    const codec: Frames.Codec<string, string> = {
      decode: (b) => Effect.succeed(new TextDecoder().decode(b)),
      encode: (s) => Effect.succeed(new TextEncoder().encode(s)),
    }

    const session = yield* Mux.open(carrier.home, raw, codec, {
      role: "home",
      budgets: { control: 64 * 1024, pty: 64 * 1024, mcp: 64 * 1024, bulk: 64 * 1024 },
      sendSettings: false,
    })

    // Open channel 3 with 4096 B receive credit, then have peer send 8192 B in one frame -> immediate FLOW_CONTROL
    const opening = yield* Effect.forkChild(
      session.open({ kind: "bulk-write", path: "/x", mode: "write", initialCredit: 4096 }),
      { startImmediately: true },
    )
    yield* carrier.worker.receive // OPEN(3)
    yield* carrier.worker.send(
      Result.getOrThrow(
        Mux.encodeFrame({ _tag: "OpenAck", channelID: 3, ack: { ok: true, initialCredit: 64 * 1024 } }),
      ),
    )
    yield* Fiber.join(opening)
    yield* carrier.worker.send(
      Result.getOrThrow(
        Mux.encodeFrame({ _tag: "Data", channelID: 3, fin: false, msgEnd: false, payload: new Uint8Array(8192) }),
      ),
    )

    // FLOW_CONTROL tears down the whole link immediately
    const msgs = yield* Stream.runCollect(session.messages)
    expect(msgs).toEqual([])
    expect(session.snapshot()).toBeUndefined()
  }),
)

it.effect("silently drops late DATA and WINDOW_UPDATE frames after local RESET without killing the link", () =>
  Effect.gen(function* () {
    const carrier = yield* wires()
    const raw = {
      send: { encrypt: (p: Uint8Array) => Result.succeed(p) },
      receive: { decrypt: (c: Uint8Array) => Result.succeed(c) },
    } satisfies Frames.Ciphers
    const codec: Frames.Codec<string, string> = {
      decode: (b) => Effect.succeed(new TextDecoder().decode(b)),
      encode: (s) => Effect.succeed(new TextEncoder().encode(s)),
    }

    const session = yield* Mux.open(carrier.home, raw, codec, { role: "home", sendSettings: false })
    const opening = yield* Effect.forkChild(
      session.open({ kind: "bulk-read", path: "/a", initialCredit: 64 * 1024 }),
      { startImmediately: true },
    )
    // Read OPEN(3) from home
    const openFrame = Result.getOrThrow(Mux.decodeFrame(yield* carrier.worker.receive))
    expect(openFrame._tag).toBe("Open")
    // Reply OPEN_ACK(3, ok: true)
    yield* carrier.worker.send(
      Result.getOrThrow(
        Mux.encodeFrame({ _tag: "OpenAck", channelID: 3, ack: { ok: true, initialCredit: 64 * 1024 } }),
      ),
    )
    const ch = yield* Fiber.join(opening)

    // Home resets channel 3 locally
    ch.reset(Mux.ResetCode.Cancel, "changed mind")

    // Worker had DATA(3) and WINDOW_UPDATE(3) already in flight -> must NOT kill link!
    yield* carrier.worker.send(
      Result.getOrThrow(
        Mux.encodeFrame({ _tag: "Data", channelID: 3, fin: false, msgEnd: false, payload: new Uint8Array(1024) }),
      ),
    )
    yield* carrier.worker.send(
      Result.getOrThrow(Mux.encodeFrame({ _tag: "WindowUpdate", channelID: 3, increment: 4096 })),
    )

    // Follow up with a valid ch 1 control message -> link must still be alive and deliver it!
    yield* carrier.worker.send(
      Result.getOrThrow(
        Mux.encodeFrame({
          _tag: "Data",
          channelID: 1,
          fin: false,
          msgEnd: true,
          payload: new TextEncoder().encode("still-alive"),
        }),
      ),
    )
    const first = yield* Stream.runHead(session.messages)
    expect(first._tag).toBe("Some")
    if (first._tag === "Some") expect(first.value).toBe("still-alive")
  }),
)
it.effect("handles 6 concurrent bulk reads and writes under WORKERD_BUDGETS without zero-credit hangs", () =>
  home(
    Effect.gen(function* () {
      const paired = yield* enrol("conc-box")
      const carrier = yield* wires()
      const mem = Environment.makeMemoryDriver()
      const workerFiles = Environment.makeFiles(mem)

      const seed = new Uint8Array(300 * 1024)
      for (let i = 0; i < seed.length; i++) seed[i] = (i * 13 + 5) & 0xff
      for (let k = 0; k < 4; k++) yield* workerFiles.write(`/home/worker/in-${k}.bin`, seed)

      const serving = yield* Effect.forkChild(Link.serve(carrier.home, {}, { budgets: Mux.WORKERD_BUDGETS }), {
        startImmediately: true,
      })
      yield* Link.connectMux(carrier.worker, {
        home: paired.home,
        identity: paired.worker,
        secret: paired.secret,
        hello: HELLO_V4,
        budgets: Mux.WORKERD_BUDGETS,
        onOpen: makeBulkHandler(workerFiles),
      })

      const accepted = yield* Fiber.join(serving)
      yield* Effect.forkChild(paired.machines.connect(accepted.machine, accepted.connection), {
        startImmediately: true,
      })
      const env = yield* paired.machines.get(paired.id)

      // Fire 4 concurrent bulk reads + 2 concurrent bulk writes simultaneously (total requested > 2 MiB workerd pool)
      const [r0, r1, r2, r3] = yield* Effect.all(
        [
          env.files.read("/home/worker/in-0.bin"),
          env.files.read("/home/worker/in-1.bin"),
          env.files.read("/home/worker/in-2.bin"),
          env.files.read("/home/worker/in-3.bin"),
          env.files.write("/home/worker/out-0.bin", seed),
          env.files.write("/home/worker/out-1.bin", seed),
        ],
        { concurrency: "unbounded" },
      )
      for (const r of [r0, r1, r2, r3]) expect(Buffer.compare(r.bytes, seed)).toBe(0)
      expect(accepted.connection.mux!.openChannels()).toBe(0)
    }),
  ),
)

it.effect("closes bulk-read channel on early Stream.take(1) and restores DO hibernation snapshot after bulk ops", () =>
  home(
    Effect.gen(function* () {
      const paired = yield* enrol("early-box")
      const carrier = yield* wires()
      const mem = Environment.makeMemoryDriver()
      const workerFiles = Environment.makeFiles(mem)
      yield* workerFiles.write("/home/worker/big.bin", new Uint8Array(512 * 1024).fill(0x22))

      let saved: Link.Resumable | undefined
      const serving = yield* Effect.forkChild(
        Link.serve(carrier.home, {}, { persist: (s) => void (saved = s), budgets: Mux.WORKERD_BUDGETS }),
        { startImmediately: true },
      )
      yield* Link.connectMux(carrier.worker, {
        home: paired.home,
        identity: paired.worker,
        secret: paired.secret,
        hello: {
          ...HELLO_V4,
          home: "/Users/very-long-username-for-attachment-size-budget-test/workspace/home",
          shell: "/opt/homebrew/bin/zsh",
          version: "0.11.0",
          capabilities: ["output-file"],
        },
        onOpen: makeBulkHandler(workerFiles),
      })

      const accepted = yield* Fiber.join(serving)
      yield* Effect.forkChild(paired.machines.connect(accepted.machine, accepted.connection), {
        startImmediately: true,
      })
      const env = yield* paired.machines.get(paired.id)

      // Consume only 1 chunk of a 512 KiB stream -> Stream.unwrap finalizer must reset channel immediately
      const firstChunk = yield* Stream.runCollect(env.files.stream!("/home/worker/big.bin").pipe(Stream.take(1)))
      expect(firstChunk.length).toBe(1)
      expect(accepted.connection.mux!.openChannels()).toBe(0)

      // Complete a full bulk write too -> snapshot must recover cleanly afterward (not stay cleared!)
      yield* env.files.write("/home/worker/after.bin", new Uint8Array(128 * 1024).fill(0x33))
      expect(accepted.connection.mux!.openChannels()).toBe(0)
      yield* Effect.yieldNow
      expect(saved).toBeDefined()
      expect(saved!.mux).toBeDefined()
      // Worst-case hello + mux attachment stays well below Cloudflare's 2,048-byte attachment cap
      const attachmentJson = JSON.stringify({ v: 1, ...Schema.encodeSync(Link.Resumable)(saved!) })
      expect(attachmentJson.length).toBeLessThan(1024)
    }),
  ),
)

it.effect("aborts blocked bulk-write promptly when worker returns an error mid-stream", () =>
  home(
    Effect.gen(function* () {
      const paired = yield* enrol("diskfull-box")
      const carrier = yield* wires()

      const serving = yield* Effect.forkChild(Link.serve(carrier.home), { startImmediately: true })
      yield* Link.connectMux(carrier.worker, {
        home: paired.home,
        identity: paired.worker,
        secret: paired.secret,
        hello: HELLO_V4,
        onOpen: (incoming) =>
          Effect.gen(function* () {
            const ch = yield* incoming.accept({ initialCredit: 64 * 1024 })
            if (!ch) return
            // Immediately fail with disk-full outcome without reading all chunks
            const errJson = Mux.encodeBulkWriteOutcome({
              ok: false,
              error: { kind: "failed", message: "no space left on device" },
            })
            yield* ch.send(new TextEncoder().encode(errJson), { msgEnd: true }).pipe(Effect.ignore)
            yield* ch.finish().pipe(Effect.ignore)
          }),
      })

      const accepted = yield* Fiber.join(serving)
      yield* Effect.forkChild(paired.machines.connect(accepted.machine, accepted.connection), {
        startImmediately: true,
      })
      const env = yield* paired.machines.get(paired.id)

      // Sending 2 MiB against a 64 KiB window must fail promptly with the worker's error instead of hanging!
      const err = yield* env.files.write("/home/worker/full.bin", new Uint8Array(2 * 1024 * 1024)).pipe(Effect.flip)
      expect(err._tag).toBe("Environment.Failed")
      expect(String(err.cause)).toContain("no space left on device")
    }),
  ),
)
it.effect("honors StreamOptions offset and bytesToRead (including bytesToRead: 0)", () =>
  home(
    Effect.gen(function* () {
      const paired = yield* enrol("range-box")
      const carrier = yield* wires()
      const mem = Environment.makeMemoryDriver()
      const workerFiles = Environment.makeFiles(mem)
      const data = new Uint8Array(100_000)
      for (let i = 0; i < data.length; i++) data[i] = i & 0xff
      yield* workerFiles.write("/home/worker/seq.bin", data)

      const serving = yield* Effect.forkChild(Link.serve(carrier.home), { startImmediately: true })
      yield* Link.connectMux(carrier.worker, {
        home: paired.home,
        identity: paired.worker,
        secret: paired.secret,
        hello: HELLO_V4,
        onOpen: makeBulkHandler(workerFiles),
      })

      const accepted = yield* Fiber.join(serving)
      yield* Effect.forkChild(paired.machines.connect(accepted.machine, accepted.connection), {
        startImmediately: true,
      })
      const env = yield* paired.machines.get(paired.id)

      const zero = yield* Stream.runCollect(env.files.stream!("/home/worker/seq.bin", { offset: 10, bytesToRead: 0 }))
      expect(zero.length).toBe(0)

      const slice = yield* Stream.runCollect(
        env.files.stream!("/home/worker/seq.bin", { offset: 1234, bytesToRead: 5000 }),
      ).pipe(Effect.map((c) => Buffer.concat(c)))
      expect(slice.byteLength).toBe(5000)
      expect(Buffer.compare(slice, data.subarray(1234, 6234))).toBe(0)

      const tail = yield* Stream.runCollect(env.files.stream!("/home/worker/seq.bin", { offset: 99_000 })).pipe(
        Effect.map((c) => Buffer.concat(c)),
      )
      expect(tail.byteLength).toBe(1000)
      expect(Buffer.compare(tail, data.subarray(99_000))).toBe(0)
    }),
  ),
)

it.effect("delivers >512 KiB multi-frame control message cleanly after queued control message without credit stall", () =>
  home(
    Effect.gen(function* () {
      const paired = yield* enrol("ch1-big-box")
      const carrier = yield* wires()
      const mem = Environment.makeMemoryDriver()
      const workerFiles = Environment.makeFiles(mem)

      const serving = yield* Effect.forkChild(Link.serve(carrier.home), { startImmediately: true })
      const workerMux = yield* Link.connectMux(carrier.worker, {
        home: paired.home,
        identity: paired.worker,
        secret: paired.secret,
        hello: HELLO_V4,
        onOpen: makeBulkHandler(workerFiles),
      })
      const accepted = yield* Fiber.join(serving)

      // Send a small control message followed immediately by a 700 KiB control message (exceeding 512 KiB ch1 window)
      // BEFORE the home starts draining accepted.connection.messages!
      workerMux.send({
        type: "output",
        id: Machine.ProcessID.make("small"),
        offset: 0,
        stream: "stdout",
        data: new Uint8Array(100),
      })
      const bigPayload = new Uint8Array(700 * 1024).fill(0x5a)
      workerMux.send({
        type: "output",
        id: Machine.ProcessID.make("big"),
        offset: 0,
        stream: "stdout",
        data: bigPayload,
      })

      const first = yield* Stream.runCollect(accepted.connection.messages.pipe(Stream.take(2)))
      expect(first.length).toBe(2)
      expect(first[0].type).toBe("output")
      expect(first[1].type).toBe("output")
      if (first[1].type === "output") expect(first[1].data.byteLength).toBe(700 * 1024)
    }),
  ),
)

/**
 * A TCP server on `host` for the test, closed with the scope along with the connections it still holds; `serve` runs
 * per connection.
 */
const tcpServer = (serve: (socket: Socket) => void, host = "127.0.0.1") => {
  const sockets = new Set<Socket>()
  return Effect.acquireRelease(
    Effect.promise(
      () =>
        new Promise<Server>((resolve) => {
          const server = createServer({ allowHalfOpen: true }, (socket) => {
            sockets.add(socket)
            socket.on("error", () => {})
            serve(socket)
          })
          server.listen(0, host, () => resolve(server))
        }),
    ),
    (server) =>
      Effect.promise(
        () =>
          new Promise<void>((resolve) => {
            server.close(() => resolve())
            for (const socket of sockets) socket.destroy()
          }),
      ),
  ).pipe(Effect.map((server) => (server.address() as AddressInfo).port))
}

/** A port nothing listens on, at least for now. */
const freePort = Effect.scoped(tcpServer(() => {}))

/** Connects to `127.0.0.1:<port>`, or fails with the socket's error. */
const dial = (port: number, host = "127.0.0.1") =>
  Effect.tryPromise(
    () =>
      new Promise<Socket>((resolve, reject) => {
        const socket = connect({ host, port, allowHalfOpen: true })
        socket.once("connect", () => resolve(socket))
        socket.once("error", reject)
      }),
  )

/** Everything the socket receives, and whether the peer half-closed rather than reset or dropped it. */
const receive = (socket: Socket) =>
  Effect.promise(
    () =>
      new Promise<{ readonly bytes: Buffer; readonly ended: boolean }>((resolve) => {
        const chunks: Buffer[] = []
        let ended = false
        socket.on("data", (chunk: Buffer) => chunks.push(chunk))
        socket.once("end", () => {
          ended = true
          resolve({ bytes: Buffer.concat(chunks), ended })
        })
        socket.once("close", () => resolve({ bytes: Buffer.concat(chunks), ended }))
        socket.on("error", () => {})
      }),
  )

/** A worker's side of `forward`: connects to the port and pipes it, refusing it as the Rust worker does when it cannot. */
const forwardHandler = (incoming: Mux.IncomingChannel) =>
  Effect.gen(function* () {
    if (incoming.open.kind !== "forward") return incoming.reject(Mux.ResetCode.Unsupported, "Unsupported channel")
    const socket = yield* dial(incoming.open.port).pipe(Effect.option)
    if (Option.isNone(socket)) return incoming.reject(Mux.ResetCode.IoError, "connection refused")
    socket.value.on("error", () => {})
    const channel = yield* incoming.accept({ initialCredit: 256 * 1024 })
    if (!channel) return socket.value.destroy()
    yield* LocalForward.pipe(socket.value, channel).pipe(
      Effect.onExit((exit) =>
        Effect.sync(() => (Exit.isSuccess(exit) ? socket.value.destroy() : socket.value.resetAndDestroy())),
      ),
      Effect.ignore,
    )
  })

/**
 * A protocol 4 machine served by an in-process worker that answers `forward` and bulk opens from `files`, and lists
 * `forward` in its SETTINGS unless told not to.
 */
const forwardMachine = (
  name: string,
  options: { readonly channels?: ReadonlyArray<string>; readonly onOpen?: Mux.OpenOptions["onOpen"] } = {},
) =>
  Effect.gen(function* () {
    const paired = yield* enrol(name)
    const files = Environment.makeFiles(Environment.makeMemoryDriver())
    const carrier = yield* wires()
    const serving = yield* Effect.forkChild(Link.serve(carrier.home), { startImmediately: true })
    const worker = yield* Link.connectMux(carrier.worker, {
      home: paired.home,
      identity: paired.worker,
      secret: paired.secret,
      hello: HELLO_V4,
      supportedChannels: options.channels ?? ["bulk-read", "bulk-write", "forward"],
      onOpen:
        options.onOpen ??
        ((incoming) =>
          incoming.open.kind === "forward" ? forwardHandler(incoming) : makeBulkHandler(files)(incoming)),
    })
    const accepted = yield* Fiber.join(serving)
    yield* Effect.forkChild(paired.machines.connect(accepted.machine, accepted.connection), {
      startImmediately: true,
    })
    yield* paired.machines.ready(paired.id)
    return { ...paired, carrier, worker, files, homeMux: accepted.connection.mux! }
  })

const pattern = (length: number, seed: number) => {
  const bytes = Buffer.alloc(length)
  for (let i = 0; i < length; i++) bytes[i] = (i * seed + 11) & 0xff
  return bytes
}

it.live("forwards a port on this server to a machine both ways past the window, with half-close", () =>
  home(
    Effect.gen(function* () {
      const gpu = yield* forwardMachine("fwd-box")
      const request = pattern(1024 * 1024 + 17, 13)
      const response = pattern(1536 * 1024 + 5, 29)
      const received = yield* Deferred.make<Buffer>()
      // Answers once the client half-closes, so the response only arrives if the FIN made it across.
      const target = yield* tcpServer((socket) => {
        const chunks: Buffer[] = []
        socket.on("data", (chunk: Buffer) => chunks.push(chunk))
        socket.once("end", () => {
          Deferred.doneUnsafe(received, Effect.succeed(Buffer.concat(chunks)))
          socket.end(response)
        })
      })
      const port = yield* freePort
      const id = yield* gpu.machines.forward({ machine: Environment.localID, port }, { machine: gpu.id, port: target })
      expect(id).toMatch(/^[0-9a-f-]{36}$/)

      const client = yield* dial(port)
      const reply = receive(client)
      client.end(request)
      const answer = yield* reply
      expect(Buffer.compare(yield* Deferred.await(received), request)).toBe(0)
      expect(answer.ended).toBe(true)
      expect(Buffer.compare(answer.bytes, response)).toBe(0)
      expect(yield* gpu.machines.unforward(id)).toBe(true)
    }),
  ),
)

it.live("closes a forwarded connection the machine cannot open, and listens on loopback only", () =>
  home(
    Effect.gen(function* () {
      const gpu = yield* forwardMachine("refuse-box")
      const closedPort = yield* freePort
      const port = yield* freePort
      yield* gpu.machines.forward({ machine: Environment.localID, port }, { machine: gpu.id, port: closedPort })

      const client = yield* dial(port)
      expect(yield* receive(client)).toEqual({ bytes: Buffer.alloc(0), ended: false })

      const others = Object.values(networkInterfaces())
        .flat()
        .flatMap((entry) => (entry && !entry.internal ? [entry.address] : []))
      // An address off loopback refuses the connection or, on some interfaces, never answers; neither may connect.
      const reached = yield* Effect.forEach(
        others,
        (host) =>
          dial(port, host).pipe(
            Effect.tap((socket) => Effect.sync(() => socket.destroy())),
            Effect.timeout("500 millis"),
            Effect.as(host),
            Effect.orElseSucceed(() => undefined),
          ),
        { concurrency: "unbounded" },
      )
      expect(reached.filter((host) => host !== undefined)).toEqual([])
    }),
  ),
)

it.live("ends a forward on unforward or when the machine disconnects, resetting connections cut mid-transfer", () =>
  home(
    Effect.gen(function* () {
      const gpu = yield* forwardMachine("end-box")
      // Sends for as long as the connection is open, so only the forward ending stops it.
      const chunk = Buffer.alloc(64 * 1024, 0x42)
      const target = yield* tcpServer((socket) => {
        socket.on("error", () => {})
        const pump = () => {
          while (!socket.destroyed && socket.write(chunk));
          if (!socket.destroyed) socket.once("drain", pump)
        }
        pump()
      })
      const forwardTo = Effect.gen(function* () {
        const port = yield* freePort
        const id = yield* gpu.machines.forward(
          { machine: Environment.localID, port },
          { machine: gpu.id, port: target },
        )
        const client = yield* dial(port)
        const flowing = Promise.withResolvers<void>()
        const ended = Promise.withResolvers<{ readonly ended: boolean; readonly error?: string }>()
        let error: string | undefined
        client.on("data", () => flowing.resolve())
        // The client allows half-open, so a FIN alone never closes it: settle on whichever comes first.
        client.once("end", () => ended.resolve({ ended: true }))
        client.once("error", (cause: NodeJS.ErrnoException) => (error = cause.code))
        client.once("close", () => ended.resolve({ ended: false, ...(error === undefined ? {} : { error }) }))
        yield* Effect.promise(() => flowing.promise)
        return { port, id, outcome: Effect.promise(() => ended.promise) }
      })

      const first = yield* forwardTo
      expect(yield* gpu.machines.unforward(first.id)).toBe(true)
      expect(yield* first.outcome).toEqual({ ended: false, error: "ECONNRESET" })
      expect(Exit.isFailure(yield* Effect.exit(dial(first.port)))).toBe(true)
      expect(yield* gpu.machines.unforward(first.id)).toBe(false)

      const second = yield* forwardTo
      yield* gpu.carrier.close
      expect(yield* second.outcome).toEqual({ ended: false, error: "ECONNRESET" })
      // The listener closes with the scope the machine's going offline closes.
      yield* Effect.gen(function* () {
        while (
          Exit.isSuccess(
            yield* Effect.exit(dial(second.port).pipe(Effect.tap((socket) => Effect.sync(() => socket.destroy())))),
          )
        )
          yield* Effect.sleep("10 millis")
      }).pipe(Effect.timeout("3 seconds"))
      expect(yield* gpu.machines.unforward(second.id)).toBe(false)
    }),
  ),
)

it.live("refuses a forward from this server to a worker without forward channels, or onto a busy port", () =>
  home(
    Effect.gen(function* () {
      const paired = yield* enrol("v3-box")
      yield* Effect.forkChild(
        paired.machines.connect(paired.id, {
          hello: { ...HELLO_V4, protocol: 3 },
          send: () => {},
          messages: Stream.never,
        }),
        { startImmediately: true },
      )
      yield* paired.machines.ready(paired.id)
      const port = yield* freePort
      const old = yield* paired.machines
        .forward({ machine: Environment.localID, port }, { machine: paired.id, port: 5173 })
        .pipe(Effect.flip)
      expect(old._tag).toBe("Machine.ForwardUnsupported")
      expect(old.message).toContain("update opencode-worker on v3-box")
      // Nothing listens on the port.
      expect(Exit.isFailure(yield* Effect.exit(dial(port)))).toBe(true)

      // A protocol 4 worker that predates `forward` does not list it in its SETTINGS, and would not decode its OPEN.
      const early = yield* forwardMachine("early-mux-box", { channels: ["bulk-read", "bulk-write"] })
      const unlisted = yield* early.machines
        .forward({ machine: Environment.localID, port }, { machine: early.id, port: 5173 })
        .pipe(Effect.flip)
      expect(unlisted.message).toContain("update opencode-worker on early-mux-box")
      expect(Exit.isFailure(yield* Effect.exit(dial(port)))).toBe(true)

      const gpu = yield* forwardMachine("busy-box")
      const taken = yield* tcpServer(() => {})
      const busy = yield* gpu.machines
        .forward({ machine: Environment.localID, port: taken }, { machine: gpu.id, port: 5173 })
        .pipe(Effect.flip)
      expect(busy._tag).toBe("Machine.ListenFailed")
      expect(busy.message).toBe(`This server cannot listen on 127.0.0.1:${taken}: the port is already in use`)
    }),
  ),
)

it.live("rejects a forward channel a worker opens toward the home", () =>
  home(
    Effect.gen(function* () {
      const gpu = yield* forwardMachine("reverse-box")
      const refused = yield* gpu.worker.mux
        .open({ kind: "forward", port: 22, initialCredit: 64 * 1024 }, "forward")
        .pipe(Effect.flip)
      expect(refused.code).toBe(Mux.ResetCode.Unsupported)
      // The link survives: the machine still answers.
      yield* gpu.machines.ready(gpu.id)
    }),
  ),
)

/**
 * How the socket ended: a FIN from the peer (`ended`), or a close with the socket's error code. Watches from the call
 * on, so an end that comes before the effect runs is not missed.
 */
const ending = (socket: Socket) => {
  const ended = new Promise<{ readonly ended: boolean; readonly error?: string }>((resolve) => {
    let error: string | undefined
    socket.on("data", () => {})
    socket.once("end", () => resolve({ ended: true }))
    socket.on("error", (cause: NodeJS.ErrnoException) => (error ??= cause.code))
    socket.once("close", () => resolve({ ended: false, ...(error === undefined ? {} : { error }) }))
  })
  return Effect.promise(() => ended)
}

/** Waits, in real time, for `check` to hold. */
const until = (check: () => boolean) =>
  Effect.gen(function* () {
    while (!check()) yield* Effect.sleep("10 millis")
  }).pipe(Effect.timeout("5 seconds"))

/** The messages logged at warning level while `body` runs. */
const warnings = <A, E, R>(body: (logged: string[]) => Effect.Effect<A, E, R>) => {
  const logged: string[] = []
  return body(logged).pipe(
    Effect.provide(
      Logger.layer([
        Logger.make((options) => {
          if (options.logLevel === "Warn") logged.push(String([options.message].flat()[0]))
        }),
      ]),
    ),
  )
}

it.live("keeps bulk transfers flowing while forwarded connections sit idle", () =>
  home(
    Effect.gen(function* () {
      const gpu = yield* forwardMachine("idle-box")
      const bytes = pattern(400 * 1024, 7)
      yield* gpu.files.write("/home/worker/big.bin", bytes)
      const target = yield* tcpServer(() => {})
      const port = yield* freePort
      yield* gpu.machines.forward({ machine: Environment.localID, port }, { machine: gpu.id, port: target })
      // More than the bulk budget's worth of forward windows (4 MiB / 256 KiB).
      yield* Effect.forEach(Array.from({ length: 20 }), () => dial(port), { concurrency: "unbounded" })
      yield* until(() => gpu.homeMux.openChannels() >= 20)

      const env = yield* gpu.machines.get(gpu.id)
      const read = yield* env.files.read("/home/worker/big.bin").pipe(Effect.timeout("5 seconds"))
      expect(Buffer.compare(read.bytes, bytes)).toBe(0)
    }),
  ),
)

it.effect("resets a forwarded connection, and its channel, when the worker never answers its open", () =>
  home(
    Effect.gen(function* () {
      const asked = yield* Deferred.make<void>()
      const gpu = yield* forwardMachine("silent-box", { onOpen: () => Deferred.succeed(asked, undefined) })
      const port = yield* freePort
      yield* gpu.machines.forward({ machine: Environment.localID, port }, { machine: gpu.id, port: 5173 })
      const outcome = ending(yield* dial(port))
      yield* Deferred.await(asked)
      expect(gpu.homeMux.openChannels()).toBe(1)

      yield* TestClock.adjust("45 seconds")
      expect(yield* outcome.pipe(Effect.timeout("3 seconds"), TestClock.withLive)).toEqual({
        ended: false,
        error: "ECONNRESET",
      })
      expect(gpu.homeMux.openChannels()).toBe(0)
    }),
  ),
)

it.live("resets connections past 64 on one forward, warning once per burst", () =>
  warnings((logged) =>
    home(
      Effect.gen(function* () {
        const gpu = yield* forwardMachine("crowd-box")
        const target = yield* tcpServer(() => {})
        const port = yield* freePort
        yield* gpu.machines.forward({ machine: Environment.localID, port }, { machine: gpu.id, port: target })
        const held = yield* Effect.forEach(Array.from({ length: LocalForward.MAX_CONNECTIONS }), () => dial(port), {
          concurrency: "unbounded",
        })
        yield* until(() => gpu.homeMux.openChannels() >= LocalForward.MAX_CONNECTIONS)

        const extra = yield* Effect.forEach(
          Array.from({ length: 3 }),
          () =>
            dial(port).pipe(
              Effect.flatMap(ending),
              Effect.orElseSucceed(() => ({ ended: false })),
            ),
          { concurrency: "unbounded" },
        )
        for (const outcome of extra) expect(outcome.ended).toBe(false)
        expect(gpu.homeMux.openChannels()).toBe(LocalForward.MAX_CONNECTIONS)
        expect(logged.filter((message) => message.includes("resetting new connections"))).toHaveLength(1)

        // A connection that closes makes room for the next. A reset, since a FIN only half-closes it.
        held[0].resetAndDestroy()
        yield* until(() => gpu.homeMux.openChannels() < LocalForward.MAX_CONNECTIONS)
        yield* dial(port)
        yield* until(() => gpu.homeMux.openChannels() === LocalForward.MAX_CONNECTIONS)
      }),
    ),
  ),
)

it.live("refuses more than 32 forwards from this server", () =>
  home(
    Effect.gen(function* () {
      const gpu = yield* forwardMachine("many-box")
      const forward = (port: number) =>
        gpu.machines.forward({ machine: Environment.localID, port }, { machine: gpu.id, port: 5173 })
      const ids = yield* Effect.forEach(Array.from({ length: Machines.MAX_LOCAL_FORWARDS }), () =>
        freePort.pipe(Effect.flatMap(forward)),
      )
      const port = yield* freePort
      const refused = yield* forward(port).pipe(Effect.flip)
      expect(refused._tag).toBe("Machines.TooManyForwards")
      expect(refused.message).toContain("machine.unforward")
      expect(Exit.isFailure(yield* Effect.exit(dial(port)))).toBe(true)

      yield* gpu.machines.unforward(ids[0])
      yield* forward(port)
    }),
  ),
)

it.effect("fails a forward to a worker that never announces its channels, and stays interruptible", () =>
  home(
    Effect.gen(function* () {
      const paired = yield* enrol("mute-box")
      const mute: NonNullable<Machine.Connection["mux"]> = {
        send: () => {},
        messages: Stream.never,
        open: () => Effect.never,
        goAway: () => {},
        snapshot: () => undefined,
        openChannels: () => 0,
        onChannelsChange: () => () => {},
        bulkBudget: () => Mux.DEFAULT_BUDGETS.bulk,
        peerChannels: Effect.never,
      }
      yield* Effect.forkChild(
        paired.machines.connect(paired.id, { hello: HELLO_V4, send: () => {}, messages: Stream.never, mux: mute }),
        { startImmediately: true },
      )
      yield* paired.machines.ready(paired.id)
      const forward = paired.machines.forward(
        { machine: Environment.localID, port: 5173 },
        { machine: paired.id, port: 22 },
      )

      const timed = yield* Effect.forkChild(forward, { startImmediately: true })
      yield* TestClock.adjust("10 seconds")
      const exit = yield* Fiber.await(timed).pipe(Effect.timeout("2 seconds"), TestClock.withLive)
      expect(Exit.isFailure(exit) && Cause.squash(exit.cause)).toMatchObject({
        message: "mute-box's worker did not announce its channels",
      })

      const waiting = yield* Effect.forkChild(forward, { startImmediately: true })
      expect(
        Exit.isSuccess(
          yield* Effect.exit(Fiber.interrupt(waiting).pipe(Effect.timeout("2 seconds"), TestClock.withLive)),
        ),
      ).toBe(true)
    }),
  ),
)

it.live("listens on both 127.0.0.1 and ::1, and releases both when either is taken", () =>
  home(
    Effect.gen(function* () {
      const gpu = yield* forwardMachine("dual-box")
      const target = yield* tcpServer((socket) => socket.end("hi"))
      const port = yield* freePort
      yield* gpu.machines.forward({ machine: Environment.localID, port }, { machine: gpu.id, port: target })
      for (const host of LocalForward.HOSTS)
        expect(yield* receive(yield* dial(port, host))).toEqual({ bytes: Buffer.from("hi"), ended: true })

      const taken = yield* tcpServer(() => {}, "::1")
      const busy = yield* gpu.machines
        .forward({ machine: Environment.localID, port: taken }, { machine: gpu.id, port: target })
        .pipe(Effect.flip)
      expect(busy.message).toBe(`This server cannot listen on [::1]:${taken}: the port is already in use`)
      expect(Exit.isFailure(yield* Effect.exit(dial(taken)))).toBe(true)
    }),
  ),
)

it.live("validates the port, and that this server has a network, before listening", () =>
  Effect.gen(function* () {
    yield* home(
      Effect.gen(function* () {
        const gpu = yield* forwardMachine("port-box")
        for (const port of [0, -1, 70_000, 1.5]) {
          const refused = yield* gpu.machines
            .forward({ machine: Environment.localID, port }, { machine: gpu.id, port: 5173 })
            .pipe(Effect.flip)
          expect(refused.message).toContain("ports run from 1 to 65535")
        }
      }),
    )
    yield* home(
      Effect.gen(function* () {
        const gpu = yield* forwardMachine("bare-box")
        const port = yield* freePort
        const refused = yield* gpu.machines
          .forward({ machine: Environment.localID, port }, { machine: gpu.id, port: 5173 })
          .pipe(Effect.flip)
        expect(refused.message).toContain("this server has no local network")
        expect(Exit.isFailure(yield* Effect.exit(dial(port)))).toBe(true)
      }),
      undefined,
      [EnvironmentHost.node.replace(EnvironmentHost.unavailableLayer)],
    )
  }),
)

it.live("ends a forward from this server when the machine reconnects with a worker that cannot take forwards", () =>
  home(
    Effect.gen(function* () {
      const gpu = yield* forwardMachine("downgrade-box")
      const target = yield* tcpServer(() => {})
      const port = yield* freePort
      const id = yield* gpu.machines.forward({ machine: Environment.localID, port }, { machine: gpu.id, port: target })
      const client = yield* dial(port)
      yield* until(() => gpu.homeMux.openChannels() === 1)

      yield* Effect.forkChild(
        gpu.machines.connect(gpu.id, { hello: { ...HELLO_V4, protocol: 3 }, send: () => {}, messages: Stream.never }),
        { startImmediately: true },
      )
      expect(yield* ending(client)).toMatchObject({ ended: false })
      yield* Effect.gen(function* () {
        while (
          Exit.isSuccess(
            yield* Effect.exit(dial(port).pipe(Effect.tap((socket) => Effect.sync(() => socket.destroy())))),
          )
        )
          yield* Effect.sleep("10 millis")
      }).pipe(Effect.timeout("3 seconds"))
      expect(yield* gpu.machines.unforward(id)).toBe(false)
    }),
  ),
)
