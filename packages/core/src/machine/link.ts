export * as Link from "./link.js"

import { Cause, Deferred, Effect, Option, Queue, Result, Schema, Stream } from "effect"
import type { Environment } from "../environment/index.js"
import { Machine } from "./index.js"
import { Machines } from "./machines.js"
import { FileInfo, FromWorker, FsError, Hello, NonNegativeInt, PROTOCOL, ToWorker, WORKER_VERSION } from "./wire.js"

// `opencode-link/1` stream framing over an already-authenticated, encrypted, multiplexed transport (`blood-p2p`).
//
// - Control stream (first stream, opened by the worker): 4-byte big-endian uint32 length-prefixed UTF-8 JSON messages
//   (`1..=MAX_MESSAGE` bytes), starting directly with `Hello { type: "hello", protocol: 5, ... }`.
//   Authentication is provided by the underlying transport (`conn.remotePeerKey`); there is no inner handshake.
// - Bulk streams (one native bidirectional stream per bulk file operation, opened by the home):
//   1. Home -> Worker: `[len: u32 BE][JSON BulkOpen]` (`1..=MAX_BULK_HEADER` bytes).
//      For `bulk-read`, home half-closes its send side right after the header.
//   2. Worker -> Home: `[len: u32 BE][JSON BulkOpenAck]`.
//      On `ok: false`, worker half-closes and the stream ends.
//   3. `bulk-read` (`ok: true`): Worker -> Home raw file bytes until half-close (EOF); mid-read I/O error resets the
//      stream with `ResetCode.IoError`.
//   4. `bulk-write` (`ok: true`): Home -> Worker raw file bytes until half-close (EOF); Worker -> Home
//      `[len: u32 BE][JSON BulkWriteOutcome]` (sent on commit, or immediately on a mid-write error) then half-close.

export const HEADER_BYTES = 4
/** Largest single JSON message carried on the control stream (16 MiB; larger files use bulk streams). */
export const MAX_MESSAGE = 16 * 1024 * 1024
/** Largest length-prefixed JSON header, ack, or outcome on a bulk stream (64 KiB). */
export const MAX_BULK_HEADER = 64 * 1024
/** Default per-frame payload cap for `blood-p2p` streams (`65,497` bytes). */
const DEFAULT_MAX_FRAME_BYTES = 65_497
const DEADLINE = "10 seconds"
export const BULK_OPEN_TIMEOUT = "30 seconds"

export const ResetCode = {
  Cancel: 0,
  ProtocolError: 1,
  FlowControl: 2,
  Unsupported: 3,
  IoError: 4,
  Denied: 5,
  Superseded: 6,
} as const
export type ResetCode = (typeof ResetCode)[keyof typeof ResetCode]

/** The carrier ended: the stream or connection under it closed. */
export class Closed extends Schema.TaggedError<Closed>()("Link.Closed", {}) {}

/** One failure for every refused link, saying nothing to the peer about which step refused it. */
export class Refused extends Schema.TaggedError<Refused>()("Link.Refused", {}) {
  override get message() {
    return "The link was refused."
  }
}

/** Failure opening or streaming a bulk file stream. */
export class BulkError extends Schema.TaggedError<BulkError>()("Link.BulkError", {
  code: Schema.Int.check(Schema.isBetween({ minimum: ResetCode.Cancel, maximum: ResetCode.Superseded })),
  message: Schema.String,
  fsError: Schema.optionalKey(FsError),
}) {}

const BulkReadOpen = Schema.Struct({
  kind: Schema.Literal("bulk-read"),
  path: Schema.String,
  range: Schema.optionalKey(Schema.Struct({ offset: NonNegativeInt, length: NonNegativeInt })),
})

const BulkWriteOpen = Schema.Struct({
  kind: Schema.Literal("bulk-write"),
  path: Schema.String,
  mode: Schema.Literals(["write", "append"]),
})

export const BulkOpen = Schema.Union([BulkReadOpen, BulkWriteOpen])
export type BulkOpen = typeof BulkOpen.Type

export const BulkOpenAck = Schema.Union([
  Schema.Struct({
    ok: Schema.Literal(true),
    info: Schema.optionalKey(FileInfo),
  }),
  Schema.Struct({
    ok: Schema.Literal(false),
    code: Schema.Int.check(Schema.isBetween({ minimum: ResetCode.Cancel, maximum: ResetCode.Superseded })),
    message: Schema.String,
    fsError: Schema.optionalKey(FsError),
  }),
])
export type BulkOpenAck = typeof BulkOpenAck.Type

export const BulkWriteOutcome = Schema.Union([
  Schema.Struct({ ok: Schema.Literal(true) }),
  Schema.Struct({ ok: Schema.Literal(false), error: FsError }),
])
export type BulkWriteOutcome = typeof BulkWriteOutcome.Type

/**
 * Ordered, reliable, authenticated byte-chunk carrier for the control stream.
 * Both `send` and `receive` must be interruptible so `serve`'s deadline can cut short a stalled peer.
 */
export interface Carrier {
  /** Read on demand, so a path change is reflected by the next machine list. */
  readonly describe?: Machine.Connection["describe"]
  readonly send: (bytes: Uint8Array) => Effect.Effect<void>
  /** The next chunk, failing with `Closed` once the carrier has ended. */
  readonly receive: Effect.Effect<Uint8Array, Closed>
}

/** Structural subset of a `blood-p2p` `PeerStream` used for native bulk streams. */
export interface ByteStream {
  write(bytes: Uint8Array): Promise<void>
  read(): Promise<Uint8Array | null>
  close(): void
  reset?(code?: number): void
  writeMany?(chunks: readonly Uint8Array[]): Promise<void>
}

export interface BulkChannel {
  readonly ack: Extract<BulkOpenAck, { readonly ok: true }>
  /** Raw bytes from the worker after the open ack (for `bulk-read`). */
  readonly chunks: Stream.Stream<Uint8Array, BulkError>
  /** Length-prefixed commit/error outcome from the worker (for `bulk-write`). */
  readonly readOutcome: Effect.Effect<BulkWriteOutcome, BulkError>
  readonly send: (bytes: Uint8Array) => Effect.Effect<void, BulkError>
  readonly finish: () => Effect.Effect<void, BulkError>
  readonly reset: (code: ResetCode) => void
}

export interface Bulk {
  readonly open: (payload: BulkOpen) => Effect.Effect<BulkChannel, BulkError>
  readonly openCount: () => number
  readonly onCountChange: (listener: () => void) => () => void
  readonly close: (code?: ResetCode) => void
}

export interface Codec<In, Out> {
  readonly decode: (bytes: Uint8Array) => Effect.Effect<In, unknown>
  readonly encode: (message: Out) => Effect.Effect<Uint8Array, unknown>
}

export interface ServeOptions {
  /** Verified 32-byte Ed25519 peer key proved by the underlying transport (e.g. `conn.remotePeerKey`). */
  readonly peerKey: Uint8Array
  /** Opens a fresh native bidirectional stream for bulk file transfers. */
  readonly openStream?: () => ByteStream
  /** Current max single-frame payload for `openStream` (defaults to `65,497`). */
  readonly maxFrameBytes?: () => number
  /**
   * Called once `hello-refused` has been handed to the carrier, so an endpoint that drops refused connections at once
   * can close gracefully and let the hint reach the worker.
   */
  readonly helloRefused?: () => void
}

/** Encodes a single payload with a 4-byte big-endian uint32 length prefix. */
export const encodeFrame = (payload: Uint8Array, maxBytes = MAX_MESSAGE): Result.Result<Uint8Array, Refused> => {
  if (payload.byteLength === 0 || payload.byteLength > maxBytes) return Result.fail(new Refused())
  const frame = new Uint8Array(HEADER_BYTES + payload.byteLength)
  new DataView(frame.buffer, frame.byteOffset, HEADER_BYTES).setUint32(0, payload.byteLength, false)
  frame.set(payload, HEADER_BYTES)
  return Result.succeed(frame)
}

/**
 * O(N) incremental parser for 4-byte big-endian uint32 length-prefixed frames.
 * Reads each 4-byte header into a fixed buffer and allocates each payload once.
 */
export const createFrameDecoder = (maxBytes = MAX_MESSAGE) => {
  const header = new Uint8Array(HEADER_BYTES)
  const view = new DataView(header.buffer)
  let payload: Uint8Array | undefined
  let written = 0

  return {
    push: (chunk: Uint8Array): Result.Result<ReadonlyArray<Uint8Array>, Refused> => {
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
          if (length === 0 || length > maxBytes) return Result.fail(new Refused())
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

const sliceChunks = (bytes: Uint8Array, maxBytes: number): Uint8Array[] => {
  if (bytes.byteLength <= maxBytes) return [bytes]
  const out: Uint8Array[] = []
  for (let offset = 0; offset < bytes.byteLength; offset += maxBytes) {
    out.push(bytes.subarray(offset, Math.min(offset + maxBytes, bytes.byteLength)))
  }
  return out
}

const writeChunked = async (stream: ByteStream, bytes: Uint8Array, maxBytes: number): Promise<void> => {
  if (bytes.byteLength === 0) return
  const chunks = sliceChunks(bytes, Math.max(1, maxBytes))
  if (chunks.length > 1 && typeof stream.writeMany === "function") {
    await stream.writeMany(chunks)
    return
  }
  for (const chunk of chunks) {
    await stream.write(chunk)
  }
}

const errorMessage = (error: unknown) => (error instanceof Error ? error.message : String(error))

/** Reads exactly one 4-byte-BE length-prefixed frame from `stream`, returning any trailing bytes in `rest`. */
const readSingleFrame = async (
  stream: ByteStream,
  initial: Uint8Array,
  maxBytes: number,
): Promise<{ readonly payload: Uint8Array; readonly rest: Uint8Array }> => {
  const header = new Uint8Array(HEADER_BYTES)
  const view = new DataView(header.buffer)
  let payload: Uint8Array | undefined
  let written = 0
  let pending: Uint8Array | undefined = initial.byteLength > 0 ? initial : undefined

  while (true) {
    const chunk = pending ?? (await stream.read())
    pending = undefined
    if (chunk === null) throw new BulkError({ code: ResetCode.ProtocolError, message: "stream closed before frame" })
    if (chunk.byteLength === 0) continue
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
        if (length === 0 || length > maxBytes)
          throw new BulkError({ code: ResetCode.ProtocolError, message: `invalid bulk frame length: ${length}` })
        payload = new Uint8Array(length)
        continue
      }
      const rest = offset < chunk.byteLength ? chunk.subarray(offset) : new Uint8Array(0)
      return { payload, rest }
    }
  }
}

const toBulkError = (error: unknown, fallbackCode: ResetCode = ResetCode.IoError): BulkError =>
  error instanceof BulkError ? error : new BulkError({ code: fallbackCode, message: errorMessage(error) })

const safeClose = (stream: ByteStream) => {
  try {
    stream.close()
  } catch {
    // Stream may already be closed or reset.
  }
}

const safeReset = (stream: ByteStream, code: ResetCode) => {
  try {
    // Never fall back to stream.close(): a clean FIN would commit a truncated bulk-write.
    stream.reset?.(code)
  } catch {
    // Stream may already be closed or reset.
  }
}

/** Creates a `Bulk` opener backed by native bidirectional streams (one stream per `bulk-read` / `bulk-write`). */
export const makeBulk = (
  openStream: () => ByteStream,
  options?: { readonly maxFrameBytes?: () => number },
): Bulk => {
  const active = new Set<ByteStream>()
  const listeners = new Set<() => void>()
  let closed = false

  const maxFrame = () => {
    const value = options?.maxFrameBytes?.() ?? DEFAULT_MAX_FRAME_BYTES
    return Math.min(Math.max(1, value), DEFAULT_MAX_FRAME_BYTES)
  }

  const notify = () => {
    for (const listener of listeners) listener()
  }

  const open = (payload: BulkOpen): Effect.Effect<BulkChannel, BulkError> =>
    Effect.gen(function* () {
      if (closed) return yield* new BulkError({ code: ResetCode.Superseded, message: "link closed" })
      const encoded = yield* encodeBulkOpen(payload).pipe(
        Effect.flatMap((bytes) => Effect.fromResult(encodeFrame(bytes, MAX_BULK_HEADER))),
        Effect.mapError((error) => new BulkError({ code: ResetCode.ProtocolError, message: errorMessage(error) })),
      )
      const stream = yield* Effect.try({
        try: openStream,
        catch: (error) => toBulkError(error, ResetCode.IoError),
      })
      active.add(stream)
      notify()

      let localClosed = false
      let remoteDone = false
      let released = false

      const release = () => {
        if (released) return
        released = true
        if (active.delete(stream)) notify()
      }

      const reset = (code: ResetCode) => {
        if (released) return
        localClosed = true
        remoteDone = true
        safeReset(stream, code)
        release()
      }

      const opened = yield* Effect.tryPromise({
        try: async () => {
          await writeChunked(stream, encoded, maxFrame())
          if (payload.kind === "bulk-read") {
            localClosed = true
            safeClose(stream)
          }
          return await readSingleFrame(stream, new Uint8Array(0), MAX_BULK_HEADER)
        },
        catch: (error) => toBulkError(error, closed ? ResetCode.Superseded : ResetCode.IoError),
      }).pipe(
        // Callers acquire bulk channels inside acquireUseRelease/acquireRelease (uninterruptible by default);
        // keep the open handshake interruptible so both timeouts and caller cancellation abort cleanly.
        Effect.interruptible,
        Effect.timeoutOrElse({
          duration: BULK_OPEN_TIMEOUT,
          orElse: () => Effect.fail(new BulkError({ code: ResetCode.Cancel, message: "timed out opening bulk stream" })),
        }),
        Effect.onError(() => Effect.sync(() => reset(ResetCode.Cancel))),
      )

      const ack = yield* decodeBulkOpenAck(opened.payload).pipe(
        Effect.mapError(() => new BulkError({ code: ResetCode.ProtocolError, message: "invalid bulk open ack" })),
        Effect.onError(() => Effect.sync(() => reset(ResetCode.ProtocolError))),
      )

      if (!ack.ok) {
        if (!localClosed) {
          localClosed = true
          safeClose(stream)
        }
        remoteDone = true
        release()
        return yield* new BulkError({
          code: ack.code,
          message: ack.message,
          ...(ack.fsError === undefined ? {} : { fsError: ack.fsError }),
        })
      }

      const chunks: Stream.Stream<Uint8Array, BulkError> = Stream.suspend(() => {
        let initial: Uint8Array | undefined = opened.rest.byteLength > 0 ? opened.rest : undefined
        const pull = Effect.tryPromise({
          try: async (): Promise<Uint8Array | null> => {
            if (initial !== undefined) {
              const first = initial
              initial = undefined
              return first
            }
            while (true) {
              const next = await stream.read()
              if (next === null) return null
              if (next.byteLength > 0) return next
            }
          },
          catch: (error) => toBulkError(error, closed ? ResetCode.Superseded : ResetCode.IoError),
        }).pipe(
          Effect.flatMap((chunk) => {
            if (chunk === null) {
              remoteDone = true
              if (localClosed) release()
              return Effect.fail(Cause.Done())
            }
            return Effect.succeed([chunk] as const)
          }),
          Effect.tapError((error) =>
            Cause.isDone(error) ? Effect.void : Effect.sync(() => reset(ResetCode.IoError)),
          ),
        )
        return Stream.fromPull(Effect.succeed(pull))
      })

      const readOutcome: Effect.Effect<BulkWriteOutcome, BulkError> = Effect.tryPromise({
        try: () => readSingleFrame(stream, opened.rest, MAX_BULK_HEADER),
        catch: (error) => toBulkError(error, closed ? ResetCode.Superseded : ResetCode.IoError),
      }).pipe(
        Effect.flatMap((frame) =>
          decodeBulkWriteOutcome(frame.payload).pipe(
            Effect.mapError(
              () => new BulkError({ code: ResetCode.ProtocolError, message: "invalid bulk-write outcome" }),
            ),
          ),
        ),
        Effect.tap(() =>
          Effect.sync(() => {
            remoteDone = true
            if (localClosed) release()
          }),
        ),
      )

      const send = (bytes: Uint8Array): Effect.Effect<void, BulkError> =>
        Effect.tryPromise({
          try: () => writeChunked(stream, bytes, maxFrame()),
          catch: (error) => toBulkError(error, closed ? ResetCode.Superseded : ResetCode.IoError),
        })

      const finish = (): Effect.Effect<void, BulkError> =>
        Effect.sync(() => {
          if (!localClosed) {
            localClosed = true
            safeClose(stream)
          }
          if (remoteDone) release()
        })

      return { ack, chunks, readOutcome, send, finish, reset }
    })

  return {
    open,
    openCount: () => active.size,
    onCountChange: (listener) => {
      listeners.add(listener)
      return () => {
        listeners.delete(listener)
      }
    },
    close: (code = ResetCode.Cancel) => {
      if (closed) return
      closed = true
      const streams = [...active]
      active.clear()
      for (const stream of streams) safeReset(stream, code)
      if (streams.length > 0) notify()
    },
  }
}

export type ParsedHello =
  | { readonly _tag: "Accepted"; readonly hello: Hello }
  | { readonly _tag: "Rejected"; readonly reason: Machine.Refusal }

/** A worker's first message: its hello, or why the home cannot serve it. */
export const parseHello = (bytes: Uint8Array): ParsedHello => {
  const unreadable: ParsedHello = { _tag: "Rejected", reason: { type: "protocol-error" } }
  const message = Option.flatMap(decodeUtf8(bytes), decodeJson)
  const version = Option.flatMap(message, decodeHelloProtocol)
  if (Option.isNone(message) || Option.isNone(version)) return unreadable
  if (version.value.protocol !== PROTOCOL)
    return { _tag: "Rejected", reason: { type: "protocol-mismatch", worker: version.value.protocol, server: PROTOCOL } }
  const hello = decodeHello(message.value)
  if (Option.isNone(hello)) return unreadable
  return { _tag: "Accepted", hello: hello.value }
}

/** Logs why an authenticated worker was refused its hello. */
export const logRefusal = (machine: Environment.ID, reason: Machine.Refusal) =>
  Effect.logWarning(`Refused machine ${machine}: ${Machine.describeRefusal(reason)}`)

const refuse = (step: string) => (cause: Cause.Cause<unknown>) =>
  (Cause.hasInterruptsOnly(cause)
    ? Effect.void
    : Cause.hasDies(cause)
      ? Effect.logWarning(`${step} refused the link`, cause)
      : Effect.logDebug(`${step} refused the link`, cause)
  ).pipe(Effect.andThen(Effect.fail(new Refused())))

const openControl = Effect.fnUntraced(function* <In, Out>(
  carrier: Carrier,
  codec: Codec<In, Out>,
  decoder: ReturnType<typeof createFrameDecoder>,
  initial: ReadonlyArray<Uint8Array>,
) {
  const outbox = yield* Queue.unbounded<Out, Cause.Done>()
  const ended = yield* Deferred.make<void>()
  const end = Effect.andThen(Deferred.succeed(ended, undefined), Queue.end(outbox))
  yield* Effect.addFinalizer(() => end)

  yield* Effect.forkScoped(
    Stream.fromQueue(outbox).pipe(
      Stream.mapEffect((message) =>
        Effect.flatMap(codec.encode(message), (bytes) => Effect.fromResult(encodeFrame(bytes, MAX_MESSAGE))),
      ),
      Stream.runForEach((frame) => carrier.send(frame)),
      Effect.ignore,
      Effect.ensuring(end),
    ),
    { startImmediately: true },
  )

  const readFrames = Stream.fromPull(
    Effect.succeed(carrier.receive.pipe(Effect.map((chunk) => [chunk] as const))),
  ).pipe(
    Stream.flatMap((chunk) => Stream.fromArrayEffect(Effect.fromResult(decoder.push(chunk)))),
    Stream.prepend(initial),
  )

  const messages: Stream.Stream<In> = Stream.suspend(() =>
    Deferred.isDoneUnsafe(ended)
      ? Stream.empty
      : readFrames.pipe(
          Stream.mapEffect((bytes) => (Deferred.isDoneUnsafe(ended) ? Effect.fail(new Refused()) : codec.decode(bytes))),
          Stream.interruptWhen(Deferred.await(ended)),
          Stream.ignore,
          Stream.ensuring(end),
        ),
  )

  return {
    send: (message: Out) => {
      Queue.offerUnsafe(outbox, message)
    },
    messages,
  }
})

/**
 * Serves the home side of an authenticated `opencode-link/1` control stream.
 *
 * Identifies the machine from `options.peerKey` (already verified by `blood-p2p`), reads the worker's first
 * 4-byte-BE length-prefixed JSON `hello` within ten seconds, and returns `{ machine, connection }` for
 * `Machines.connect`. On a protocol mismatch, sends a best-effort `hello-refused` hint before failing with `Refused`.
 */
export const serve = Effect.fn("Link.serve")(function* (carrier: Carrier, options: ServeOptions) {
  const machines = yield* Machines.Service
  const decoder = createFrameDecoder(MAX_MESSAGE)
  const accepted = yield* Effect.gen(function* () {
    const machine = yield* machines.identify(options.peerKey).pipe(Effect.mapError(() => new Refused()))
    while (true) {
      const chunk = yield* carrier.receive
      const frames = yield* Effect.fromResult(decoder.push(chunk))
      if (frames.length > 0) return { machine, first: frames[0]!, rest: frames.slice(1) }
    }
  }).pipe(Effect.timeout(DEADLINE), Effect.catchCause(refuse("Link.serve")))

  const parsed = parseHello(accepted.first)
  if (parsed._tag === "Rejected") {
    yield* logRefusal(accepted.machine, parsed.reason)
    yield* machines.refuse(accepted.machine, parsed.reason)
    if (parsed.reason.type === "protocol-mismatch") {
      const sent = yield* toWorker
        .encode({
          type: "hello-refused",
          reason: "protocol-mismatch",
          minProtocol: PROTOCOL,
          maxProtocol: PROTOCOL,
          ...(parsed.reason.worker < PROTOCOL ? { recommendedVersion: WORKER_VERSION } : {}),
        })
        .pipe(
          Effect.flatMap((bytes) => Effect.fromResult(encodeFrame(bytes, MAX_MESSAGE))),
          Effect.flatMap((frame) => carrier.send(frame)),
          Effect.as(true),
          Effect.timeout(DEADLINE),
          Effect.orElseSucceed(() => false),
        )
      if (sent) options.helloRefused?.()
    }
    return yield* new Refused()
  }

  const control = yield* openControl(carrier, workerCodec, decoder, accepted.rest)
  const bulk = options.openStream
    ? makeBulk(options.openStream, { maxFrameBytes: options.maxFrameBytes })
    : undefined
  if (bulk) {
    yield* Effect.addFinalizer(() => Effect.sync(() => bulk.close(ResetCode.Cancel)))
  }

  const connection: Machine.Connection = {
    hello: parsed.hello,
    key: Buffer.from(options.peerKey).toString("base64url"),
    send: control.send,
    messages: control.messages,
    describe: carrier.describe,
    ...(bulk === undefined ? {} : { bulk }),
  }
  return { machine: accepted.machine, connection }
})

/** Worker-side control stream helper over an already-authenticated `Carrier`. */
export const connect = Effect.fn("Link.connect")(function* (carrier: Carrier) {
  return yield* openControl(
    carrier,
    { decode: toWorker.decode, encode: fromWorker.encode },
    createFrameDecoder(MAX_MESSAGE),
    [],
  )
})

const text = (value: string) => new TextEncoder().encode(value)
const utf8 = new TextDecoder("utf-8", { fatal: true })

const json = <T>(schema: Schema.Codec<T, string>): Codec<T, T> => ({
  decode: (bytes) =>
    Effect.flatMap(
      Effect.try(() => utf8.decode(bytes)),
      Schema.decodeEffect(schema),
    ),
  encode: (message) => Effect.map(Schema.encodeEffect(schema)(message), text),
})

const decodeHelloProtocol = Schema.decodeUnknownOption(
  Schema.Struct({ type: Schema.Literal("hello"), protocol: Schema.Number }),
)
const decodeHello = Schema.decodeUnknownOption(Hello)
const decodeJson = Schema.decodeUnknownOption(Schema.fromJsonString(Schema.Unknown))
const decodeUtf8 = Option.liftThrowable((bytes: Uint8Array) => utf8.decode(bytes))
const fromWorker = json(Schema.fromJsonString(FromWorker))
const toWorker = json(Schema.fromJsonString(ToWorker))
const encodeBulkOpen = json(Schema.fromJsonString(BulkOpen)).encode
const decodeBulkOpenAck = json(Schema.fromJsonString(BulkOpenAck)).decode
const decodeBulkWriteOutcome = json(Schema.fromJsonString(BulkWriteOutcome)).decode

export const workerCodec: Codec<Exclude<FromWorker, Hello>, ToWorker> = {
  // A second hello is as bad as any other message that is not valid here.
  decode: (bytes) =>
    Effect.flatMap(fromWorker.decode(bytes), (message) =>
      message.type === "hello" ? Effect.fail(new Refused()) : Effect.succeed(message),
    ),
  encode: toWorker.encode,
}
