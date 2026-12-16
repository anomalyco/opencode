export * as WorkerClient from "./worker-client.js"

import { Cause, Deferred, Effect, Queue, Result, Sink, Stream } from "effect"
import type { Scope } from "effect"
import { Environment } from "../environment/index.js"
import type { Workspace } from "../workspace.js"
import { Frames } from "./frames.js"
import { Identity } from "./identity.js"
import { Machine } from "./index.js"
import { Link } from "./link.js"
import type { ToWorker } from "./wire.js"

const HELLO_DEADLINE = "10 seconds"
const HEADER_BYTES = 4
/** Cap unread inbound WebSocket bytes well below Cloudflare workerd's 128 MB isolate limit. */
const MAX_WEBSOCKET_WAITING = 8 * 1024 * 1024
const OPEN = 1
const CLOSING = 2
const NORMAL_CLOSE = 1000
/** Custom WHATWG-valid close code (3000–4999) so standard WebSocket implementations (Node, Bun, workerd) accept it. */
const POLICY_CLOSE = 4008

/** Encodes a single UTF-8 JSON payload with a 4-byte big-endian uint32 length prefix for `opencode-worker stdio`. */
export const encodeStdioFrame = (payload: Uint8Array): Result.Result<Uint8Array, Link.Refused> => {
  if (payload.byteLength === 0 || payload.byteLength > Frames.MAX_MESSAGE) return Result.fail(new Link.Refused())
  const frame = new Uint8Array(HEADER_BYTES + payload.byteLength)
  new DataView(frame.buffer, frame.byteOffset, HEADER_BYTES).setUint32(0, payload.byteLength, false)
  frame.set(payload, HEADER_BYTES)
  return Result.succeed(frame)
}

/**
 * O(N) incremental parser for 4-byte big-endian uint32 length-prefixed `opencode-worker stdio` frames.
 * Reads each 4-byte header into a fixed buffer, allocates each payload once, and slices chunks via `subarray`.
 */
export const createStdioFrameDecoder = () => {
  const header = new Uint8Array(HEADER_BYTES)
  const view = new DataView(header.buffer)
  let payload: Uint8Array | undefined
  let written = 0

  return {
    push: (chunk: Uint8Array): Result.Result<ReadonlyArray<Uint8Array>, Link.Refused> => {
      const frames: Uint8Array[] = []
      let offset = 0
      while (offset < chunk.byteLength) {
        const target = payload ?? header
        const take = Math.min(target.byteLength - written, chunk.byteLength - offset)
        target.set(chunk.subarray(offset, offset + take), written)
        written += take
        offset += take
        if (written < target.byteLength) break
        written = 0
        if (!payload) {
          const length = view.getUint32(0, false)
          if (length === 0 || length > Frames.MAX_MESSAGE) return Result.fail(new Link.Refused())
          payload = new Uint8Array(length)
          continue
        }
        frames.push(payload)
        payload = undefined
      }
      return Result.succeed(frames)
    },
    hasPartial: () => written > 0 || payload !== undefined,
  }
}

const decodeStdioFrames = (stdout: Stream.Stream<Uint8Array, unknown>): Stream.Stream<Uint8Array, Link.Refused> =>
  Stream.suspend(() => {
    const decoder = createStdioFrameDecoder()
    return stdout.pipe(
      Stream.mapError(() => new Link.Refused()),
      Stream.flatMap((chunk) => Stream.fromArrayEffect(Effect.fromResult(decoder.push(chunk)))),
      Stream.concat(Stream.suspend(() => (decoder.hasPartial() ? Stream.fail(new Link.Refused()) : Stream.empty))),
    )
  })

/**
 * Adapts a live `Machine.Connection` into a scoped `Environment.Driver`, reusing the worker wire protocol's
 * 8 symlink-safe file operations and streaming process spawner for any pull-mode or pipe-mode target.
 *
 * Pass an existing `machine` to keep running processes tracked across reconnects (closing the scope ends only
 * this connection); omit it for a single-connection driver whose scope owns and closes the machine.
 */
export const fromConnection = Effect.fn("WorkerClient.fromConnection")(function* (
  id: Environment.ID,
  connection: Machine.Connection,
  existing?: Machine.Interface,
) {
  const machine = existing ?? Machine.make(id)
  if (!existing) {
    yield* Effect.addFinalizer(() =>
      Effect.sync(() => machine.close(new Machine.NotSent({ machine: id, offline: { _tag: "Disconnected" } }))),
    )
  }
  yield* Effect.forkScoped(machine.connect(connection), { startImmediately: true })
  return {
    spawner: machine.environment.spawner,
    spawnToFile: machine.environment.spawnToFile,
    overrides: machine.environment.files,
    // The machine this connection's hello describes. Home follows the machine's newest connection, failing offline.
    options: { ...Machine.rules(connection.hello), home: machine.environment.home },
  } satisfies Environment.Driver
})

/** Minimal send/close surface shared by standard WebSockets and Cloudflare Durable Object sockets. */
export interface WebSocketSender {
  readonly readyState: number
  send(data: Uint8Array<ArrayBuffer>): void
  close(code: number): void
}

export interface WebSocketInboxOptions {
  /** Close code used for normal/drop termination, and as the default policy-violation code when set. */
  readonly closeCode?: number
  readonly tooBigCode?: number
  readonly onEnd?: () => void
}

export interface WebSocketInbox {
  readonly message: (data: unknown) => void
  readonly end: (code?: number) => void
  readonly carrier: Link.Carrier
}

/**
 * Structural subset of standard WebSocket (DOM, Bun, Node, and Cloudflare Workers `workerd`, including
 * already-open `fetch`-upgraded sockets after `accept()`).
 */
export interface WebSocketLike {
  readonly readyState: number
  binaryType?: string
  send(data: Uint8Array<ArrayBuffer>): void
  close(code?: number, reason?: string): void
  addEventListener(type: "open" | "close" | "error", listener: () => void): void
  addEventListener(type: "message", listener: (event: { readonly data: unknown }) => void): void
  removeEventListener?(type: "open" | "close" | "error", listener: () => void): void
  removeEventListener?(type: "message", listener: (event: { readonly data: unknown }) => void): void
}

const toBytes = (data: unknown): Uint8Array | undefined => {
  if (data instanceof ArrayBuffer) return new Uint8Array(data)
  if (ArrayBuffer.isView(data)) return new Uint8Array(data.buffer, data.byteOffset, data.byteLength)
  return undefined
}

const toSendable = (bytes: Uint8Array): Uint8Array<ArrayBuffer> =>
  bytes.buffer instanceof ArrayBuffer
    ? new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength)
    : new Uint8Array(bytes)

/**
 * Bounded WebSocket frame inbox and `Link.Carrier` shared by `WorkerClient.fromWebSocket` and `WorkerdMachineLink`.
 * Rejects non-binary, undersized, or oversized frames, caps unread buffered bytes, and guards `send`/`close` throws.
 */
export const createWebSocketInbox = (
  socket: WebSocketSender,
  options?: WebSocketInboxOptions,
): Effect.Effect<WebSocketInbox> =>
  Effect.gen(function* () {
    const closeCode = options?.closeCode ?? NORMAL_CLOSE
    const policyCode = options?.closeCode ?? POLICY_CLOSE
    const tooBigCode = options?.tooBigCode ?? policyCode
    const inbound = yield* Queue.unbounded<Uint8Array, Cause.Done>()
    const state = { queuedBytes: 0, ended: false }

    const end = (code = closeCode) => {
      if (state.ended) return
      state.ended = true
      options?.onEnd?.()
      // Close the socket before ending the queue: ending the queue resumes any blocked reader at once.
      if (socket.readyState < CLOSING) {
        try {
          socket.close(code)
        } catch {}
      }
      Queue.endUnsafe(inbound)
    }

    const message = (data: unknown) => {
      if (state.ended) return
      const bytes = toBytes(data)
      if (!bytes) return end(policyCode)
      if (bytes.byteLength > Frames.MAX_FRAME) return end(tooBigCode)
      if (bytes.byteLength < Frames.MIN_FRAME || state.queuedBytes + bytes.byteLength > MAX_WEBSOCKET_WAITING)
        return end(policyCode)
      if (Queue.offerUnsafe(inbound, bytes)) state.queuedBytes += bytes.byteLength
    }

    const carrier: Link.Carrier = {
      describe: () => ({ type: "websocket" }),
      send: (bytes) =>
        // `send` can throw if the peer dropped before the runtime delivered the queued close event.
        Effect.try(() => {
          if (socket.readyState === OPEN) socket.send(toSendable(bytes))
        }).pipe(Effect.catch(() => Effect.sync(() => end()))),
      receive: Queue.take(inbound).pipe(
        Effect.map((bytes) => {
          state.queuedBytes -= bytes.byteLength
          return bytes
        }),
        Effect.mapError(() => new Link.Closed()),
      ),
    }

    return { message, end, carrier }
  })

/**
 * Adapts a standard or Cloudflare Workers WebSocket into a scoped binary `Link.Carrier` for `WorkerClient.dial`.
 *
 * Accepts sockets that are still `CONNECTING` (waits interruptibly for `open`) or already `OPEN` (such as a
 * Cloudflare `fetch` WebSocket after `accept()` — call `fromWebSocket` immediately after `accept()` with no `await`
 * in between so the worker's first handshake message is not missed). Rejects text or oversized frames and closes the
 * socket when the owning scope exits.
 */
export const fromWebSocket = Effect.fn("WorkerClient.fromWebSocket")(function* (socket: WebSocketLike) {
  if (socket.readyState >= CLOSING) return yield* new Link.Closed()
  const opened = yield* Deferred.make<void, Link.Closed>()

  const onOpen = () => {
    Deferred.doneUnsafe(opened, Effect.void)
  }

  const onMessage = (event: { readonly data: unknown }) => {
    held.message(event.data)
  }

  const onClose = () => {
    held.end()
  }

  const held = yield* createWebSocketInbox(socket, {
    onEnd: () => {
      socket.removeEventListener?.("open", onOpen)
      socket.removeEventListener?.("message", onMessage)
      socket.removeEventListener?.("error", onClose)
      socket.removeEventListener?.("close", onClose)
      Deferred.doneUnsafe(opened, Effect.fail(new Link.Closed()))
    },
  })

  yield* Effect.acquireRelease(
    Effect.sync(() => {
      if (socket.readyState >= CLOSING) return held.end()
      if ("binaryType" in socket) socket.binaryType = "arraybuffer"
      socket.addEventListener("message", onMessage)
      socket.addEventListener("error", onClose)
      socket.addEventListener("close", onClose)
      if (socket.readyState === OPEN) return onOpen()
      socket.addEventListener("open", onOpen)
    }),
    () => Effect.sync(() => held.end()),
  )

  yield* Deferred.await(opened).pipe(Effect.onError(() => Effect.sync(() => held.end())))

  return held.carrier
})

export interface DialOptions {
  readonly peerKey: Uint8Array
  /** Explicit host-identity signer; when omitted, reads `Identity.Service` from context. */
  readonly hostIdentity?: Identity.Signer
  readonly fixed?: Link.Fixed
  readonly machine?: Machine.Interface
}

const dialWithIdentity = Effect.fn("WorkerClient.dial")(function* (
  id: Environment.ID | Workspace.ID,
  carrier: Link.Carrier,
  options: DialOptions & { readonly hostIdentity: Identity.Signer },
) {
  const environmentID = Environment.ID.make(id)
  const served = yield* Link.serveDirect(
    carrier,
    { machine: environmentID, peerKey: options.peerKey, hostIdentity: options.hostIdentity },
    options.fixed,
  )
  return yield* fromConnection(environmentID, served.connection, options.machine)
})

/**
 * Pull mode: attaches to a listening `opencode-worker serve` (or a relay-bridged worker) over any binary
 * `Link.Carrier`, authenticates via Noise XX against `peerKey`, and returns a scoped `Environment.Driver`.
 */
export function dial(
  id: Environment.ID | Workspace.ID,
  carrier: Link.Carrier,
  options: DialOptions & { readonly hostIdentity: Identity.Signer },
): Effect.Effect<Environment.Driver, Link.Refused, Scope.Scope>
export function dial(
  id: Environment.ID | Workspace.ID,
  carrier: Link.Carrier,
  options: DialOptions,
): Effect.Effect<Environment.Driver, Link.Refused, Scope.Scope | Identity.Service>
export function dial(
  id: Environment.ID | Workspace.ID,
  carrier: Link.Carrier,
  options: DialOptions,
): Effect.Effect<Environment.Driver, Link.Refused, Scope.Scope | Identity.Service> {
  if (options.hostIdentity) return dialWithIdentity(id, carrier, { ...options, hostIdentity: options.hostIdentity })
  return Effect.flatMap(Identity.Service, (hostIdentity) => dialWithIdentity(id, carrier, { ...options, hostIdentity }))
}

export interface StdioPipe {
  readonly stdin: Sink.Sink<void, Uint8Array, unknown, unknown>
  readonly stdout: Stream.Stream<Uint8Array, unknown>
}

/**
 * Pipe mode: speaks 4-byte big-endian length-prefixed `wire.ts` JSON frames over an already-authenticated
 * duplex byte stream (such as `ssh host opencode-worker stdio` or container `exec`) and returns a scoped `Environment.Driver`.
 */
export const stdio = Effect.fn("WorkerClient.stdio")(function* (
  id: Environment.ID | Workspace.ID,
  io: StdioPipe,
  existing?: Machine.Interface,
) {
  const environmentID = Environment.ID.make(id)
  const pull = yield* Stream.toPull(decodeStdioFrames(io.stdout))
  const first = yield* pull.pipe(
    Effect.flatMap((batch) => {
      const parsed = Link.parseHello(batch[0])
      if (parsed._tag === "Accepted") return Effect.succeed({ hello: parsed.hello, rest: batch.slice(1) })
      return Link.logRefusal(environmentID, parsed.reason).pipe(Effect.andThen(Effect.fail(new Link.Refused())))
    }),
    Effect.timeout(HELLO_DEADLINE),
    Effect.catchCause(() => Effect.fail(new Link.Refused())),
  )

  const outbox = yield* Queue.unbounded<ToWorker, Cause.Done>()
  const ended = yield* Deferred.make<void>()
  const end = Effect.andThen(Deferred.succeed(ended, undefined), Queue.end(outbox))
  yield* Effect.addFinalizer(() => end)

  const outbound = Stream.fromQueue(outbox).pipe(
    Stream.mapEffect((message) =>
      Effect.flatMap(Link.workerCodec.encode(message), (bytes) => Effect.fromResult(encodeStdioFrame(bytes))),
    ),
  )
  yield* Effect.forkScoped(Stream.run(outbound, io.stdin).pipe(Effect.ignore, Effect.ensuring(end)), {
    startImmediately: true,
  })

  const messages = Stream.suspend(() =>
    Deferred.isDoneUnsafe(ended)
      ? Stream.empty
      : Stream.fromPull(Effect.succeed(pull)).pipe(
          Stream.prepend(first.rest),
          Stream.mapEffect((bytes) =>
            Deferred.isDoneUnsafe(ended) ? Effect.fail(new Link.Refused()) : Link.workerCodec.decode(bytes),
          ),
          Stream.interruptWhen(Deferred.await(ended)),
          Stream.ignore,
          Stream.ensuring(end),
        ),
  )

  return yield* fromConnection(
    environmentID,
    {
      hello: first.hello,
      send: (message) => {
        Queue.offerUnsafe(outbox, message)
      },
      messages,
    },
    existing,
  )
})
