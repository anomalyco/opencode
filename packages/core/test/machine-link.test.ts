import { expect } from "bun:test"
import { randomBytes } from "node:crypto"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Environment } from "@opencode/core/environment/index"
import { Identity } from "@opencode/core/machine/identity"
import { Machine } from "@opencode/core/machine/index"
import { Devices } from "@opencode/core/device"
import { Link } from "@opencode/core/machine/link"
import { Machines } from "@opencode/core/machine/machines"
import { FromWorker, PROTOCOL, ToWorker, WORKER_VERSION } from "@opencode/core/machine/wire"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { Global } from "@opencode/util/global"
import { Cause, Effect, Fiber, Option, Queue, Result, Schema, Stream } from "effect"
import { TestClock } from "effect/testing"
import { tmpdirScoped } from "./fixture/tmpdir"
import { it } from "./lib/effect"

const text = (value: string) => new TextEncoder().encode(value)
const utf8 = new TextDecoder("utf-8", { fatal: true })
const encodeFromWorker = Schema.encodeSync(Schema.fromJsonString(FromWorker))
const decodeToWorker = Schema.decodeUnknownSync(Schema.fromJsonString(ToWorker))
const decodeBulkOpen = Schema.decodeUnknownSync(Schema.fromJsonString(Link.BulkOpen))
const encodeBulkOpenAck = Schema.encodeSync(Schema.fromJsonString(Link.BulkOpenAck))
const encodeBulkWriteOutcome = Schema.encodeSync(Schema.fromJsonString(Link.BulkWriteOutcome))

const layers = (directory: string) =>
  AppNodeBuilder.build(LayerNode.group([Database.node, Devices.node, Machines.node, Identity.node]), [
    Global.node.replace(
      Global.layerWith({
        data: directory,
        cache: directory,
        config: directory,
        state: directory,
        tmp: directory,
        log: directory,
        bin: directory,
        repos: directory,
      }),
    ),
    Database.node.replace(Database.configured({ path: ":memory:" })),
  ])

const makeHello = (overrides: Partial<Machine.Hello> = {}): Machine.Hello => ({
  type: "hello",
  protocol: PROTOCOL,
  os: "linux",
  arch: "x64",
  home: "/home/worker",
  instance: Machine.Instance.make("inst-1"),
  processes: [],
  version: WORKER_VERSION,
  ...overrides,
})

const makeCarrierPair = Effect.gen(function* () {
  const toHome = yield* Queue.unbounded<Uint8Array, Cause.Done>()
  const toWorker = yield* Queue.unbounded<Uint8Array, Cause.Done>()
  const close = () => {
    Queue.endUnsafe(toHome)
    Queue.endUnsafe(toWorker)
  }
  return {
    home: {
      send: (bytes: Uint8Array) => Queue.offer(toWorker, new Uint8Array(bytes)).pipe(Effect.asVoid),
      receive: Queue.take(toHome).pipe(Effect.mapError(() => new Link.Closed())),
    } satisfies Link.Carrier,
    worker: {
      send: (bytes: Uint8Array) => Queue.offer(toHome, new Uint8Array(bytes)).pipe(Effect.asVoid),
      receive: Queue.take(toWorker).pipe(Effect.mapError(() => new Link.Closed())),
    } satisfies Link.Carrier,
    close,
  }
})

/** In-memory bidirectional `Link.ByteStream` pair supporting half-close and abrupt reset. */
function makeByteStreamPair() {
  type Waiter = { resolve: (value: Uint8Array | null) => void; reject: (err: Error) => void }
  const makePipe = () => {
    const queue: Uint8Array[] = []
    const waiters: Waiter[] = []
    let ended = false
    let error: Error | undefined
    return {
      push(chunk: Uint8Array) {
        if (ended || error) return
        const waiter = waiters.shift()
        if (waiter) waiter.resolve(new Uint8Array(chunk))
        else queue.push(new Uint8Array(chunk))
      },
      end() {
        if (ended || error) return
        ended = true
        for (const waiter of waiters.splice(0)) waiter.resolve(null)
      },
      fail(err: Error) {
        if (error) return
        error = err
        queue.length = 0
        for (const waiter of waiters.splice(0)) waiter.reject(err)
      },
      read(): Promise<Uint8Array | null> {
        if (error) return Promise.reject(error)
        const next = queue.shift()
        if (next) return Promise.resolve(next)
        if (ended) return Promise.resolve(null)
        return new Promise((resolve, reject) => waiters.push({ resolve, reject }))
      },
    }
  }
  const aToB = makePipe()
  const bToA = makePipe()
  const resets: number[] = []
  const makeEnd = (tx: ReturnType<typeof makePipe>, rx: ReturnType<typeof makePipe>): Link.ByteStream => ({
    write: async (bytes) => {
      tx.push(bytes)
    },
    read: () => rx.read(),
    close: () => tx.end(),
    reset: (code = 0) => {
      resets.push(code)
      const err = new Error(`stream reset (${code})`)
      tx.fail(err)
      rx.fail(err)
    },
  })
  return { home: makeEnd(aToB, bToA), worker: makeEnd(bToA, aToB), resets }
}

async function readOneFrame(stream: Link.ByteStream) {
  const decoder = Link.createFrameDecoder(Link.MAX_BULK_HEADER)
  const buf: Uint8Array[] = []
  while (true) {
    const chunk = await stream.read()
    if (chunk === null) throw new Error("unexpected EOF")
    buf.push(chunk)
    const frames = Result.getOrThrow(decoder.push(chunk))
    if (frames.length > 0) return frames[0]!
  }
}

const pairWorker = (name: string) =>
  Effect.gen(function* () {
    const machines = yield* Machines.Service
    const devices = yield* Devices.Service
    const id = yield* machines.add(name)
    const key = Identity.fromSeed(new Uint8Array(randomBytes(32)))
    yield* devices.enrollP2pDevice({ role: "worker", key: key.publicKey, fixedWorkerName: id })
    return { id, key }
  })

const withHome = <A, E, R>(effect: Effect.Effect<A, E, R>) =>
  Effect.gen(function* () {
    const dir = yield* tmpdirScoped("opencode-link-test-")
    return yield* effect.pipe(Effect.provide(layers(dir.path)))
  })

it.effect("frames 4-byte BE length-prefixed messages across arbitrary chunk boundaries and rejects 0 / oversized", () =>
  Effect.sync(() => {
    const a = Result.getOrThrow(Link.encodeFrame(text("hello")))
    const b = Result.getOrThrow(Link.encodeFrame(text("world!")))
    const combined = new Uint8Array(Buffer.concat([a, b]))

    const decoder = Link.createFrameDecoder()
    const out: string[] = []
    for (let i = 0; i < combined.byteLength; i++) {
      for (const frame of Result.getOrThrow(decoder.push(combined.subarray(i, i + 1)))) {
        out.push(utf8.decode(frame))
      }
    }
    expect(out).toEqual(["hello", "world!"])
    expect(decoder.hasPartial()).toBe(false)

    expect(Result.isFailure(Link.encodeFrame(new Uint8Array(0)))).toBe(true)
    const zero = new Uint8Array(4)
    expect(Result.isFailure(Link.createFrameDecoder().push(zero))).toBe(true)
    const tooBig = new Uint8Array(4)
    new DataView(tooBig.buffer).setUint32(0, Link.MAX_MESSAGE + 1, false)
    expect(Result.isFailure(Link.createFrameDecoder().push(tooBig))).toBe(true)
  }),
)

it.effect("serves an authenticated worker starting directly with hello, preserves coalesced frames, and exchanges RPCs", () =>
  withHome(
    Effect.gen(function* () {
      const { id, key } = yield* pairWorker("gpu")
      const pair = yield* makeCarrierPair

      // Coalesce hello + a follow-up message into a single chunk split at an arbitrary boundary.
      const helloFrame = Result.getOrThrow(Link.encodeFrame(text(encodeFromWorker(makeHello()))))
      const startedFrame = Result.getOrThrow(
        Link.encodeFrame(
          text(encodeFromWorker({ type: "started", id: Machine.ProcessID.make("p1"), pid: 42 })),
        ),
      )
      const joined = new Uint8Array(Buffer.concat([helloFrame, startedFrame]))
      yield* pair.worker.send(joined.subarray(0, 7))
      yield* pair.worker.send(joined.subarray(7))

      const served = yield* Link.serve(pair.home, { peerKey: key.publicKey })
      expect(served.machine).toBe(id)
      expect(served.connection.key).toBe(Buffer.from(key.publicKey).toString("base64url"))
      expect(served.connection.hello.protocol).toBe(PROTOCOL)

      served.connection.send({ type: "fs", req: 1, call: "stat", path: "/etc/hosts" })
      const raw = yield* pair.worker.receive
      const decoded = Result.getOrThrow(Link.createFrameDecoder().push(raw))
      expect(decodeToWorker(utf8.decode(decoded[0]!))).toEqual({
        type: "fs",
        req: 1,
        call: "stat",
        path: "/etc/hosts",
      })

      const first = yield* Stream.runHead(served.connection.messages)
      expect(first).toEqual(Option.some({ type: "started", id: Machine.ProcessID.make("p1"), pid: 42 }))
      pair.close()
    }),
  ),
)

it.effect("refuses unknown peerKey, stale protocol with hello-refused hint, unreadable hello, second hello, and timeout", () =>
  withHome(
    Effect.gen(function* () {
      const machines = yield* Machines.Service
      const { id, key } = yield* pairWorker("gpu")

      // Unknown key
      const unknownPair = yield* makeCarrierPair
      const unknownErr = yield* Link.serve(unknownPair.home, {
        peerKey: new Uint8Array(randomBytes(32)),
      }).pipe(Effect.flip)
      expect(unknownErr).toEqual(new Link.Refused())

      // Protocol mismatch (v3) sends hello-refused and records refusal
      const oldPair = yield* makeCarrierPair
      let hinted = false
      const oldHello = Result.getOrThrow(
        Link.encodeFrame(text(JSON.stringify({ ...makeHello(), protocol: 3 }))),
      )
      yield* oldPair.worker.send(oldHello)
      const oldErr = yield* Link.serve(oldPair.home, {
        peerKey: key.publicKey,
        helloRefused: () => {
          hinted = true
        },
      }).pipe(Effect.flip)
      expect(oldErr).toEqual(new Link.Refused())
      expect(hinted).toBe(true)
      const hintRaw = yield* oldPair.worker.receive
      const hintFrames = Result.getOrThrow(Link.createFrameDecoder().push(hintRaw))
      expect(decodeToWorker(utf8.decode(hintFrames[0]!))).toEqual({
        type: "hello-refused",
        reason: "protocol-mismatch",
        minProtocol: PROTOCOL,
        maxProtocol: PROTOCOL,
        recommendedVersion: WORKER_VERSION,
      })
      expect(yield* machines.list()).toEqual([
        { id, status: { type: "incompatible", reason: { type: "protocol-mismatch", worker: 3, server: PROTOCOL } } },
      ])

      // Unreadable hello
      const badPair = yield* makeCarrierPair
      yield* badPair.worker.send(Result.getOrThrow(Link.encodeFrame(text("{not json"))))
      expect(yield* Link.serve(badPair.home, { peerKey: key.publicKey }).pipe(Effect.flip)).toEqual(new Link.Refused())

      // Second hello ends messages cleanly
      const dupPair = yield* makeCarrierPair
      const worker = yield* Link.connect(dupPair.worker)
      worker.send(makeHello())
      const served = yield* Link.serve(dupPair.home, { peerKey: key.publicKey })
      worker.send(makeHello())
      const collected = yield* Stream.runCollect(served.connection.messages)
      expect(collected).toEqual([])

      // Timeout waiting for hello
      const slowPair = yield* makeCarrierPair
      const fiber = yield* Effect.forkChild(Link.serve(slowPair.home, { peerKey: key.publicKey }).pipe(Effect.flip), {
        startImmediately: true,
      })
      yield* TestClock.adjust("10 seconds")
      expect(yield* Fiber.join(fiber)).toEqual(new Link.Refused())
    }),
  ),
)

it.live("runs bulk-write, append, bulk-read, ranged stream, not-found error, and mid-read reset over native streams", () =>
  withHome(
    Effect.gen(function* () {
      const machines = yield* Machines.Service
      const { id, key } = yield* pairWorker("gpu")
      const pair = yield* makeCarrierPair
      const files = new Map<string, Uint8Array>()
      const resets: number[][] = []

      const handleBulk = async (stream: Link.ByteStream) => {
        const header = decodeBulkOpen(utf8.decode(await readOneFrame(stream)))
        if (header.kind === "bulk-read") {
          if (header.path === "/boom") {
            const ack = Result.getOrThrow(
              Link.encodeFrame(
                text(encodeBulkOpenAck({ ok: true, info: { type: "file", size: 100_000, mtimeMs: 1 } })),
                Link.MAX_BULK_HEADER,
              ),
            )
            await stream.write(ack)
            await stream.write(new Uint8Array(1024).fill(1))
            stream.reset?.(Link.ResetCode.IoError)
            return
          }
          if (header.path === "/truncated") {
            const ack = Result.getOrThrow(
              Link.encodeFrame(
                text(encodeBulkOpenAck({ ok: true, info: { type: "file", size: 10_000, mtimeMs: 1 } })),
                Link.MAX_BULK_HEADER,
              ),
            )
            await stream.write(ack)
            await stream.write(new Uint8Array(1024).fill(2))
            stream.close()
            return
          }
          const data = files.get(header.path)
          if (!data) {
            const ack = Result.getOrThrow(
              Link.encodeFrame(
                text(
                  encodeBulkOpenAck({
                    ok: false,
                    code: Link.ResetCode.IoError,
                    message: "missing",
                    fsError: { kind: "not_found", message: "missing" },
                  }),
                ),
                Link.MAX_BULK_HEADER,
              ),
            )
            await stream.write(ack)
            stream.close()
            return
          }
          const slice = header.range
            ? data.subarray(header.range.offset, header.range.offset + header.range.length)
            : data
          const ack = Result.getOrThrow(
            Link.encodeFrame(
              text(encodeBulkOpenAck({ ok: true, info: { type: "file", size: data.byteLength, mtimeMs: 123 } })),
              Link.MAX_BULK_HEADER,
            ),
          )
          // Coalesce first 16 raw bytes into the ack chunk to test trailing-byte handling.
          const first = slice.subarray(0, 16)
          await stream.write(new Uint8Array(Buffer.concat([ack, first])))
          for (let off = 16; off < slice.byteLength; off += 32_768) {
            await stream.write(slice.subarray(off, off + 32_768))
          }
          stream.close()
          return
        }

        const ack = Result.getOrThrow(
          Link.encodeFrame(text(encodeBulkOpenAck({ ok: true })), Link.MAX_BULK_HEADER),
        )
        await stream.write(ack)
        const parts: Uint8Array[] = []
        while (true) {
          const chunk = await stream.read()
          if (chunk === null) break
          parts.push(chunk)
        }
        const incoming = new Uint8Array(Buffer.concat(parts))
        if (header.mode === "append") {
          const prev = files.get(header.path) ?? new Uint8Array(0)
          files.set(header.path, new Uint8Array(Buffer.concat([prev, incoming])))
        } else {
          files.set(header.path, incoming)
        }
        const outcome = Result.getOrThrow(
          Link.encodeFrame(text(encodeBulkWriteOutcome({ ok: true })), Link.MAX_BULK_HEADER),
        )
        await stream.write(outcome)
        stream.close()
      }

      const worker = yield* Link.connect(pair.worker)
      worker.send(makeHello())

      const served = yield* Link.serve(pair.home, {
        peerKey: key.publicKey,
        openStream: () => {
          const sp = makeByteStreamPair()
          resets.push(sp.resets)
          void handleBulk(sp.worker).catch(() => {})
          return sp.home
        },
        maxFrameBytes: () => 16_384,
      })
      yield* Effect.forkScoped(machines.connect(id, served.connection), { startImmediately: true })
      const env = yield* machines.get(id)

      // 200 KiB bulk-write (> 64 KiB threshold) + 80 KiB bulk-append
      const payload = new Uint8Array(200 * 1024)
      for (let i = 0; i < payload.byteLength; i++) payload[i] = i & 0xff
      yield* env.files.write("/big.bin", payload)
      const tail = new Uint8Array(80 * 1024).fill(0x5a)
      yield* env.files.append("/big.bin", tail)

      // Full bulk-read
      const readBack = yield* env.files.read("/big.bin")
      expect(readBack.info.size).toBe(280 * 1024)
      expect(readBack.bytes).toEqual(new Uint8Array(Buffer.concat([payload, tail])))

      // Ranged stream read
      const streamed = yield* Stream.runCollect(env.files.stream!("/big.bin", { offset: 200 * 1024 - 4, bytesToRead: 8 }))
      expect(new Uint8Array(Buffer.concat(streamed))).toEqual(
        new Uint8Array([0xfc, 0xfd, 0xfe, 0xff, 0x5a, 0x5a, 0x5a, 0x5a]),
      )

      // Clean reads/writes must not send spurious stream resets.
      expect(resets.slice(0, 4)).toEqual([[], [], [], []])
      expect(served.connection.bulk?.openCount()).toBe(0)

      // Missing file maps to NotFound
      const missing = yield* env.files.read("/missing.bin").pipe(Effect.flip)
      expect(missing).toBeInstanceOf(Environment.NotFound)

      // Mid-read reset fails instead of returning truncated data
      const boom = yield* env.files.read("/boom").pipe(Effect.flip)
      expect(boom).toBeInstanceOf(Environment.Failed)
      expect(served.connection.bulk?.openCount()).toBe(0)

      // Premature clean EOF (fewer bytes than info.size / range.length) fails on both read and stream
      const shortRead = yield* env.files.read("/truncated").pipe(Effect.flip)
      expect(shortRead).toBeInstanceOf(Environment.Failed)
      const shortStream = yield* Stream.runCollect(env.files.stream!("/truncated")).pipe(Effect.flip)
      expect(shortStream).toBeInstanceOf(Environment.Failed)
      const shortRange = yield* Stream.runCollect(
        env.files.stream!("/truncated", { offset: 0, bytesToRead: 5000 }),
      ).pipe(Effect.flip)
      expect(shortRange).toBeInstanceOf(Environment.Failed)
      expect(served.connection.bulk?.openCount()).toBe(0)

      pair.close()
    }),
  ),
)

it.effect("bulk.open times out even inside acquireUseRelease and safeReset never falls back to close()", () =>
  Effect.gen(function* () {
    let closedCount = 0
    const noResetBulk = Link.makeBulk(() => ({
      write: async () => {},
      read: () => new Promise<Uint8Array | null>(() => {}),
      close: () => {
        closedCount += 1
      },
    }))
    const fiber = yield* Effect.forkChild(
      Effect.acquireUseRelease(
        noResetBulk.open({ kind: "bulk-write", path: "/x", mode: "write" }),
        () => Effect.void,
        (ch) => Effect.sync(() => ch.reset(Link.ResetCode.Cancel)),
      ).pipe(Effect.flip),
      { startImmediately: true },
    )
    yield* TestClock.adjust(Link.BULK_OPEN_TIMEOUT)
    const err = yield* Fiber.join(fiber)
    expect(err).toBeInstanceOf(Link.BulkError)
    expect(err.code).toBe(Link.ResetCode.Cancel)
    // Must NEVER send a clean FIN when stream.reset is unavailable.
    expect(closedCount).toBe(0)
    expect(noResetBulk.openCount()).toBe(0)

    const resets: number[] = []
    const resetBulk = Link.makeBulk(() => ({
      write: async () => {},
      read: () => new Promise<Uint8Array | null>(() => {}),
      close: () => {
        closedCount += 1
      },
      reset: (code = 0) => {
        resets.push(code)
      },
    }))
    const fiber2 = yield* Effect.forkChild(
      Effect.acquireUseRelease(
        resetBulk.open({ kind: "bulk-write", path: "/y", mode: "write" }),
        () => Effect.void,
        (ch) => Effect.sync(() => ch.reset(Link.ResetCode.Cancel)),
      ).pipe(Effect.flip),
      { startImmediately: true },
    )
    yield* TestClock.adjust(Link.BULK_OPEN_TIMEOUT)
    const err2 = yield* Fiber.join(fiber2)
    expect(err2).toBeInstanceOf(Link.BulkError)
    expect(resets).toEqual([Link.ResetCode.Cancel])
    expect(closedCount).toBe(0)
    expect(resetBulk.openCount()).toBe(0)
  }),
)
