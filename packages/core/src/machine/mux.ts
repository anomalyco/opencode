export * as Mux from "./mux.js"

import { Cause, Deferred, Effect, Option, Queue, Result, Schema, Stream } from "effect"
import { Frames } from "./frames.js"
import type { Carrier } from "./link.js"
import { FileInfo, FsError, NonNegativeInt } from "./wire.js"

// Wire-v4 (`mux-v1`) binary channel multiplexer inside Noise transport messages.
//
// Each carrier message is one Noise transport message whose plaintext begins with a 5-byte big-endian header:
//   byte 0:      (kind << 4) | flags
//   bytes 1..5:  channel_id (u32 big-endian)
//   bytes 5..:   payload (0..=65,514 bytes)
//
// `kind` is 1..7 so byte 0 is always in 0x10..0x7F and never collides with wire-v3 `0x00` (FINAL) / `0x01` (MORE).
// Channel 0 carries link-level frames (`SETTINGS`, `GOAWAY`). Channel 1 is the pre-opened `control` channel carrying
// existing JSON RPCs with `MSG_END`. Dynamic channels (`>= 2`) use odd IDs for home-initiated channels and even IDs
// for worker-initiated channels.

export const HEADER_LEN = 5
/** Largest payload inside one `mux-v1` Noise frame: `65,535 - 16 (tag) - 5 (header) = 65,514`. */
export const MAX_PAYLOAD = Frames.MAX_FRAME - Frames.MIN_FRAME - HEADER_LEN
export const CONTROL_CHANNEL = 1
/** Largest single JSON message carried on pre-opened `control` channel 1 (16 MiB; large files use `bulk`). */
export const MAX_CONTROL_MESSAGE = 16 * 1024 * 1024
/** Safe floor for `control` send credit before the peer's initial `SETTINGS` arrives (0-RTT). */
export const INITIAL_CONTROL_CREDIT = 256 * 1024
export const DEFAULT_CONTROL_CREDIT = 512 * 1024
export const DEFAULT_BULK_CREDIT = 4 * 1024 * 1024
/** Max per-channel direct bulk receive window so 4 concurrent transfers run without starving each other. */
export const PER_CHANNEL_BULK_CREDIT = 1024 * 1024
export const RELAYED_BULK_CREDIT = 256 * 1024
export const RELAYED_PER_CHANNEL_BULK_CREDIT = 128 * 1024
export const RELAYED_BULK_PAYLOAD = 16 * 1024
export const MIN_CHANNEL_WINDOW = 64 * 1024
/** Each `forward` channel's receive window, like the worker's: fixed per channel, never drawn from the bulk budget. */
export const FORWARD_WINDOW = 256 * 1024
export const MAX_CONCURRENT_CHANNELS = 256
export const RESET_TOMBSTONE_CAP = 512
export const MAX_WINDOW = 0xffff_ffff
export const MAX_REASON_BYTES = 512

export const Kind = {
  Settings: 1,
  Open: 2,
  OpenAck: 3,
  Data: 4,
  WindowUpdate: 5,
  Reset: 6,
  GoAway: 7,
} as const
export type Kind = (typeof Kind)[keyof typeof Kind]

export const Flag = {
  Fin: 0x01,
  MsgEnd: 0x02,
} as const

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

const isResetCode = (value: number): value is ResetCode =>
  Number.isInteger(value) && value >= ResetCode.Cancel && value <= ResetCode.Superseded

export const Settings = Schema.Struct({
  version: Schema.Literal(1),
  controlCredit: Schema.Int.check(Schema.isBetween({ minimum: INITIAL_CONTROL_CREDIT, maximum: MAX_WINDOW })),
  maxBulkPayload: Schema.optionalKey(Schema.Int.check(Schema.isBetween({ minimum: 1024, maximum: MAX_PAYLOAD }))),
  channels: Schema.Array(Schema.String),
})
export type Settings = typeof Settings.Type

export const BulkReadOpen = Schema.Struct({
  kind: Schema.Literal("bulk-read"),
  path: Schema.String,
  range: Schema.optionalKey(Schema.Struct({ offset: NonNegativeInt, length: NonNegativeInt })),
  initialCredit: Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: MAX_WINDOW })),
})
export type BulkReadOpen = typeof BulkReadOpen.Type

export const BulkWriteOpen = Schema.Struct({
  kind: Schema.Literal("bulk-write"),
  path: Schema.String,
  mode: Schema.Literals(["write", "append"]),
  initialCredit: Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: MAX_WINDOW })),
})
export type BulkWriteOpen = typeof BulkWriteOpen.Type

/** Opened only by the home: the worker connects `127.0.0.1:<port>` and pipes the connection both ways, FIN as half-close. */
export const ForwardOpen = Schema.Struct({
  kind: Schema.Literal("forward"),
  port: Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 65_535 })),
  initialCredit: Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: MAX_WINDOW })),
})
export type ForwardOpen = typeof ForwardOpen.Type

export const OpenPayload = Schema.Union([BulkReadOpen, BulkWriteOpen, ForwardOpen])
export type OpenPayload = typeof OpenPayload.Type

export const OpenAckPayload = Schema.Union([
  Schema.Struct({
    ok: Schema.Literal(true),
    initialCredit: Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: MAX_WINDOW })),
    info: Schema.optionalKey(FileInfo),
  }),
  Schema.Struct({
    ok: Schema.Literal(false),
    code: Schema.Int.check(Schema.isBetween({ minimum: ResetCode.Cancel, maximum: ResetCode.Superseded })),
    message: Schema.String,
    fsError: Schema.optionalKey(FsError),
  }),
])
export type OpenAckPayload = typeof OpenAckPayload.Type

/** Outcome JSON sent on `bulk-write` as a single `DATA(MSG_END | FIN)` frame once the worker commits or fails. */
export const BulkWriteOutcome = Schema.Union([
  Schema.Struct({ ok: Schema.Literal(true) }),
  Schema.Struct({ ok: Schema.Literal(false), error: FsError }),
])
export type BulkWriteOutcome = typeof BulkWriteOutcome.Type

export type Frame =
  | { readonly _tag: "Settings"; readonly settings: Settings }
  | { readonly _tag: "Open"; readonly channelID: number; readonly open: OpenPayload }
  | { readonly _tag: "OpenAck"; readonly channelID: number; readonly ack: OpenAckPayload }
  | {
      readonly _tag: "Data"
      readonly channelID: number
      readonly fin: boolean
      readonly msgEnd: boolean
      readonly payload: Uint8Array
    }
  | { readonly _tag: "WindowUpdate"; readonly channelID: number; readonly increment: number }
  | { readonly _tag: "Reset"; readonly channelID: number; readonly code: ResetCode; readonly reason?: string }
  | { readonly _tag: "GoAway"; readonly lastChannelID: number; readonly code: ResetCode; readonly reason?: string }

export type FrameError = "BadFrame" | "TooLong" | "FlowControl"

export class ChannelError extends Schema.TaggedError<ChannelError>()("Mux.ChannelError", {
  code: Schema.Int.check(Schema.isBetween({ minimum: ResetCode.Cancel, maximum: ResetCode.Superseded })),
  message: Schema.String,
  fsError: Schema.optionalKey(FsError),
}) {}

/** Compact hibernation state for protocol 4 links (fits well within Durable Object's 2,048-byte attachment limit). */
export const ResumableState = Schema.Struct({
  cs: Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: MAX_WINDOW })), // controlSendCredit
  cr: Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: MAX_WINDOW })), // controlRecvCredit
  cc: Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: MAX_WINDOW })), // controlConsumed
  cw: Schema.Int.check(Schema.isBetween({ minimum: INITIAL_CONTROL_CREDIT, maximum: MAX_WINDOW })), // controlWindow
  nc: Schema.Int.check(Schema.isBetween({ minimum: 2, maximum: MAX_WINDOW })), // nextChannelID
  lr: Schema.Int.check(Schema.isBetween({ minimum: 0, maximum: MAX_WINDOW })), // lastRemoteChannelID
  mb: Schema.Int.check(Schema.isBetween({ minimum: 1024, maximum: MAX_PAYLOAD })), // peerMaxBulkPayload
  ps: Schema.Boolean, // peerSettingsReceived
})
export type ResumableState = typeof ResumableState.Type

export interface Budgets {
  readonly control: number
  readonly pty: number
  readonly mcp: number
  readonly bulk: number
}

export const DEFAULT_BUDGETS: Budgets = {
  control: DEFAULT_CONTROL_CREDIT,
  pty: 512 * 1024,
  mcp: 2 * 1024 * 1024,
  bulk: DEFAULT_BULK_CREDIT,
}

export const WORKERD_BUDGETS: Budgets = {
  control: INITIAL_CONTROL_CREDIT,
  pty: 256 * 1024,
  mcp: 1024 * 1024,
  bulk: 2 * 1024 * 1024,
}

export type Role = "home" | "worker"
export type ChannelClass = "pty" | "mcp" | "forward" | "bulk"

export interface Channel {
  readonly id: number
  readonly ack: Extract<OpenAckPayload, { readonly ok: true }>
  readonly chunks: Stream.Stream<Uint8Array, ChannelError>
  readonly send: (bytes: Uint8Array, options?: { readonly msgEnd?: boolean }) => Effect.Effect<void, ChannelError>
  readonly finish: () => Effect.Effect<void, ChannelError>
  readonly reset: (code: ResetCode, reason?: string) => void
}

export interface IncomingChannel {
  readonly id: number
  readonly open: OpenPayload
  readonly accept: (ack: {
    readonly initialCredit: number
    readonly info?: typeof FileInfo.Type
  }) => Effect.Effect<Channel | undefined>
  readonly reject: (code: ResetCode, message: string, fsError?: FsError) => void
}

export interface OpenOptions {
  readonly role: Role
  readonly budgets?: Budgets
  readonly relayed?: boolean
  readonly sendSettings?: boolean
  readonly supportedChannels?: ReadonlyArray<string>
  readonly initialState?: ResumableState
  readonly onOpen?: (channel: IncomingChannel) => Effect.Effect<void>
  readonly onStateChange?: () => void
  readonly onBusyChange?: (openDynamicChannels: number) => void
}

export interface Session<In, Out> {
  readonly send: (message: Out) => void
  readonly messages: Stream.Stream<In>
  readonly open: (open: OpenPayload, channelClass?: ChannelClass) => Effect.Effect<Channel, ChannelError>
  readonly goAway: (code: ResetCode, reason?: string) => void
  readonly snapshot: () => ResumableState | undefined
  readonly openChannels: () => number
  readonly onChannelsChange: (listener: (open: number) => void) => () => void
  readonly bulkBudget: () => number
  /**
   * The channel kinds the peer's first `SETTINGS` lists, once it arrives. Empty when the link ends first, or for a session
   * resumed from a snapshot, which keeps none.
   */
  readonly peerChannels: Effect.Effect<ReadonlyArray<string>>
}

const textEncoder = new TextEncoder()
const textDecoder = new TextDecoder("utf-8", { fatal: true })

const encodeSettingsJson = Schema.encodeSync(Schema.fromJsonString(Settings))
const decodeSettingsJson = Schema.decodeUnknownOption(Schema.fromJsonString(Settings))
const encodeOpenJson = Schema.encodeSync(Schema.fromJsonString(OpenPayload))
const decodeOpenJson = Schema.decodeUnknownOption(Schema.fromJsonString(OpenPayload))
const encodeOpenAckJson = Schema.encodeSync(Schema.fromJsonString(OpenAckPayload))
const decodeOpenAckJson = Schema.decodeUnknownOption(Schema.fromJsonString(OpenAckPayload))
export const encodeBulkWriteOutcome = Schema.encodeSync(Schema.fromJsonString(BulkWriteOutcome))
export const decodeBulkWriteOutcome = Schema.decodeUnknownOption(Schema.fromJsonString(BulkWriteOutcome))

const decodeUtf8Option = Option.liftThrowable((bytes: Uint8Array) => textDecoder.decode(bytes))

const isUint32 = (value: number) => Number.isInteger(value) && value >= 0 && value <= MAX_WINDOW

const packFrame = (
  kind: Kind,
  flags: number,
  channelID: number,
  payload: Uint8Array,
): Result.Result<Uint8Array, FrameError> => {
  if (!isUint32(channelID)) return Result.fail("BadFrame")
  if (payload.byteLength > MAX_PAYLOAD) return Result.fail("TooLong")
  const out = new Uint8Array(HEADER_LEN + payload.byteLength)
  out[0] = ((kind & 0x0f) << 4) | (flags & 0x0f)
  new DataView(out.buffer, out.byteOffset, HEADER_LEN).setUint32(1, channelID, false)
  if (payload.byteLength > 0) out.set(payload, HEADER_LEN)
  return Result.succeed(out)
}

const truncateReason = (reason: string | undefined): string | undefined => {
  if (reason === undefined || reason.length === 0) return undefined
  const encoded = textEncoder.encode(reason)
  if (encoded.byteLength <= MAX_REASON_BYTES) return reason
  let end = MAX_REASON_BYTES
  // Walk back past UTF-8 continuation bytes (0b10xxxxxx) so we never split a code point.
  while (end > 0 && (encoded[end] & 0xc0) === 0x80) end--
  return textDecoder.decode(encoded.subarray(0, end))
}

const encodeReason = (reason: string | undefined): Result.Result<Uint8Array, FrameError> => {
  if (reason === undefined || reason.length === 0) return Result.succeed(new Uint8Array(0))
  const bytes = textEncoder.encode(reason)
  return bytes.byteLength > MAX_REASON_BYTES ? Result.fail("TooLong") : Result.succeed(bytes)
}

/** Whether a decrypted Noise frame plaintext begins with a `mux-v1` frame kind (`0x10..0x7F`). */
export const isMuxFrame = (plaintext: Uint8Array): boolean => {
  if (plaintext.byteLength < HEADER_LEN) return false
  const kind = plaintext[0] >> 4
  return kind >= Kind.Settings && kind <= Kind.GoAway
}

/**
 * Whether a decrypted or outgoing `mux-v1` plaintext frame leaves a `control` (channel 1) message half-transmitted.
 * Dynamic channels (`>= 2`) are tracked separately by `session.snapshot()` so completing a bulk transfer immediately
 * restores hibernation eligibility without waiting for another channel 1 frame.
 */
export const continues = (plaintext: Uint8Array): boolean => {
  if (plaintext.byteLength < HEADER_LEN) return true
  const kind = plaintext[0] >> 4
  const flags = plaintext[0] & 0x0f
  const channelID = new DataView(plaintext.buffer, plaintext.byteOffset, HEADER_LEN).getUint32(1, false)
  return kind === Kind.Data && channelID === CONTROL_CHANNEL && (flags & Flag.MsgEnd) === 0
}

/** Encodes a `mux-v1` frame into Noise plaintext bytes. Pure, synchronous, zero I/O. */
export const encodeFrame = (frame: Frame): Result.Result<Uint8Array, FrameError> => {
  switch (frame._tag) {
    case "Settings":
      return packFrame(Kind.Settings, 0, 0, textEncoder.encode(encodeSettingsJson(frame.settings)))
    case "Open":
      if (frame.channelID < 2) return Result.fail("BadFrame")
      return packFrame(Kind.Open, 0, frame.channelID, textEncoder.encode(encodeOpenJson(frame.open)))
    case "OpenAck":
      if (frame.channelID < 2) return Result.fail("BadFrame")
      return packFrame(Kind.OpenAck, 0, frame.channelID, textEncoder.encode(encodeOpenAckJson(frame.ack)))
    case "Data": {
      if (frame.channelID < 1) return Result.fail("BadFrame")
      if (frame.channelID === CONTROL_CHANNEL && frame.fin) return Result.fail("BadFrame")
      const flags = (frame.fin ? Flag.Fin : 0) | (frame.msgEnd ? Flag.MsgEnd : 0)
      return packFrame(Kind.Data, flags, frame.channelID, frame.payload)
    }
    case "WindowUpdate": {
      if (frame.channelID < 1 || !isUint32(frame.increment) || frame.increment === 0) return Result.fail("BadFrame")
      const payload = new Uint8Array(4)
      new DataView(payload.buffer).setUint32(0, frame.increment, false)
      return packFrame(Kind.WindowUpdate, 0, frame.channelID, payload)
    }
    case "Reset": {
      if (frame.channelID < 2 || !isResetCode(frame.code)) return Result.fail("BadFrame")
      const reason = encodeReason(frame.reason)
      if (Result.isFailure(reason)) return reason
      const payload = new Uint8Array(1 + reason.success.byteLength)
      payload[0] = frame.code
      if (reason.success.byteLength > 0) payload.set(reason.success, 1)
      return packFrame(Kind.Reset, 0, frame.channelID, payload)
    }
    case "GoAway": {
      if (!isUint32(frame.lastChannelID) || !isResetCode(frame.code)) return Result.fail("BadFrame")
      const reason = encodeReason(frame.reason)
      if (Result.isFailure(reason)) return reason
      const payload = new Uint8Array(5 + reason.success.byteLength)
      new DataView(payload.buffer).setUint32(0, frame.lastChannelID, false)
      payload[4] = frame.code
      if (reason.success.byteLength > 0) payload.set(reason.success, 5)
      return packFrame(Kind.GoAway, 0, 0, payload)
    }
  }
}

/** Decodes a decrypted Noise plaintext buffer into a validated `mux-v1` frame. Pure, synchronous, zero I/O. */
export const decodeFrame = (plaintext: Uint8Array): Result.Result<Frame, FrameError> => {
  if (plaintext.byteLength < HEADER_LEN || plaintext.byteLength > HEADER_LEN + MAX_PAYLOAD) return Result.fail("BadFrame")
  const kind = plaintext[0] >> 4
  const flags = plaintext[0] & 0x0f
  const channelID = new DataView(plaintext.buffer, plaintext.byteOffset, HEADER_LEN).getUint32(1, false)
  const payload = plaintext.subarray(HEADER_LEN)

  switch (kind) {
    case Kind.Settings: {
      if (flags !== 0 || channelID !== 0) return Result.fail("BadFrame")
      const parsed = Option.flatMap(decodeUtf8Option(payload), decodeSettingsJson)
      return Option.isSome(parsed)
        ? Result.succeed({ _tag: "Settings", settings: parsed.value })
        : Result.fail("BadFrame")
    }
    case Kind.Open: {
      if (flags !== 0 || channelID < 2) return Result.fail("BadFrame")
      const parsed = Option.flatMap(decodeUtf8Option(payload), decodeOpenJson)
      return Option.isSome(parsed)
        ? Result.succeed({ _tag: "Open", channelID, open: parsed.value })
        : Result.fail("BadFrame")
    }
    case Kind.OpenAck: {
      if (flags !== 0 || channelID < 2) return Result.fail("BadFrame")
      const parsed = Option.flatMap(decodeUtf8Option(payload), decodeOpenAckJson)
      return Option.isSome(parsed)
        ? Result.succeed({ _tag: "OpenAck", channelID, ack: parsed.value })
        : Result.fail("BadFrame")
    }
    case Kind.Data: {
      if (channelID < 1 || (flags & ~(Flag.Fin | Flag.MsgEnd)) !== 0) return Result.fail("BadFrame")
      const fin = (flags & Flag.Fin) !== 0
      const msgEnd = (flags & Flag.MsgEnd) !== 0
      if (channelID === CONTROL_CHANNEL && fin) return Result.fail("BadFrame")
      return Result.succeed({ _tag: "Data", channelID, fin, msgEnd, payload })
    }
    case Kind.WindowUpdate: {
      if (flags !== 0 || channelID < 1 || payload.byteLength !== 4) return Result.fail("BadFrame")
      const increment = new DataView(payload.buffer, payload.byteOffset, 4).getUint32(0, false)
      if (increment === 0) return Result.fail("BadFrame")
      return Result.succeed({ _tag: "WindowUpdate", channelID, increment })
    }
    case Kind.Reset: {
      if (flags !== 0 || channelID < 2 || payload.byteLength < 1 || payload.byteLength - 1 > MAX_REASON_BYTES)
        return Result.fail("BadFrame")
      const code = payload[0]
      if (!isResetCode(code)) return Result.fail("BadFrame")
      const reasonBytes = payload.subarray(1)
      if (reasonBytes.byteLength === 0) return Result.succeed({ _tag: "Reset", channelID, code })
      const reason = decodeUtf8Option(reasonBytes)
      return Option.isSome(reason)
        ? Result.succeed({ _tag: "Reset", channelID, code, reason: reason.value })
        : Result.fail("BadFrame")
    }
    case Kind.GoAway: {
      if (flags !== 0 || channelID !== 0 || payload.byteLength < 5 || payload.byteLength - 5 > MAX_REASON_BYTES)
        return Result.fail("BadFrame")
      const lastChannelID = new DataView(payload.buffer, payload.byteOffset, 4).getUint32(0, false)
      const code = payload[4]
      if (!isResetCode(code)) return Result.fail("BadFrame")
      const reasonBytes = payload.subarray(5)
      if (reasonBytes.byteLength === 0) return Result.succeed({ _tag: "GoAway", lastChannelID, code })
      const reason = decodeUtf8Option(reasonBytes)
      return Option.isSome(reason)
        ? Result.succeed({ _tag: "GoAway", lastChannelID, code, reason: reason.value })
        : Result.fail("BadFrame")
    }
    default:
      return Result.fail("BadFrame")
  }
}

const classOfOpen = (open: OpenPayload): ChannelClass => {
  switch (open.kind) {
    case "bulk-read":
    case "bulk-write":
      return "bulk"
    case "forward":
      return "forward"
  }
}

const quantumOfClass = (channelClass: ChannelClass, relayed: boolean) => {
  if (channelClass === "mcp") return 32 * 1024
  if (channelClass === "bulk") return relayed ? RELAYED_BULK_PAYLOAD : MAX_PAYLOAD
  return 16 * 1024
}

interface OutboundPiece {
  readonly bytes: Uint8Array
  offset: number
  readonly msgEnd: boolean
}

interface DynamicChannelState {
  readonly id: number
  readonly channelClass: ChannelClass
  readonly recvWindow: number
  reservedBudget: number
  sendCredit: number
  sendWindow: number
  recvCredit: number
  consumedSinceUpdate: number
  localFinQueued: boolean
  localFinSent: boolean
  remoteFin: boolean
  closed: boolean
  deficit: number
  readonly outbound: OutboundPiece[]
  outboundBytes: number
  readonly drainWaiters: Deferred.Deferred<void, ChannelError>[]
  readonly finWaiters: Deferred.Deferred<void, ChannelError>[]
  readonly inbound: Queue.Queue<Uint8Array, Cause.Done | ChannelError>
  readonly ackDeferred?: Deferred.Deferred<Extract<OpenAckPayload, { readonly ok: true }>, ChannelError>
}

const defaultSupportedChannels: ReadonlyArray<string> = ["bulk-read", "bulk-write"]

/**
 * Opens a `mux-v1` multiplexed session over an authenticated Noise carrier.
 *
 * Channel 1 (`control`) carries `ToWorker`/`FromWorker` JSON messages with `MSG_END` at Tier 1 priority, preempting
 * active `bulk`/`forward`/`mcp` transfers after at most one Noise frame. Dynamic channels (`>= 2`) enforce strict
 * receiver-budgeted per-channel flow control and end-to-end sender backpressure.
 */
export const open = <In, Out>(
  carrier: Carrier,
  ciphers: Frames.Ciphers,
  codec: Frames.Codec<In, Out>,
  options: OpenOptions,
) =>
  Effect.gen(function* () {
    const scope = yield* Effect.scope
    const budgets = options.budgets ?? DEFAULT_BUDGETS
    const supported = options.supportedChannels ?? defaultSupportedChannels
    const initial = options.initialState
    const isHome = options.role === "home"

    const relayed = options.relayed ?? false
    let peerMaxBulkPayload = initial?.mb ?? (relayed ? RELAYED_BULK_PAYLOAD : MAX_PAYLOAD)
    let peerSettingsReceived = initial?.ps ?? false
    const peerChannels = Deferred.makeUnsafe<ReadonlyArray<string>>()
    if (peerSettingsReceived) Deferred.doneUnsafe(peerChannels, Effect.succeed([]))
    let nextChannelID = initial?.nc ?? (isHome ? 3 : 2)
    let lastRemoteChannelID = initial?.lr ?? 0
    let peerGoAway: number | undefined
    let localGoAway = false
    let closed = false

    // `forward` channels have no shared pool: idle forwarded connections would otherwise hold the bulk budget and stall
    // every transfer. Each is bounded by `FORWARD_WINDOW` instead, and their number by `MAX_CONCURRENT_CHANNELS`.
    const availableBudget = {
      pty: budgets.pty,
      mcp: budgets.mcp,
      bulk: budgets.bulk,
      forward: Number.POSITIVE_INFINITY,
    }
    const budgetWaiters: Record<keyof typeof availableBudget, Array<Deferred.Deferred<void, ChannelError>>> = {
      pty: [],
      mcp: [],
      bulk: [],
      forward: [],
    }

    const budgetKey = (channelClass: ChannelClass): keyof typeof availableBudget => channelClass

    const wakeBudgetWaiters = (key: keyof typeof availableBudget) => {
      for (const waiter of budgetWaiters[key].splice(0)) Deferred.doneUnsafe(waiter, Effect.void)
    }

    const returnBudget = (ch: DynamicChannelState) => {
      if (ch.reservedBudget === 0) return
      const key = budgetKey(ch.channelClass)
      availableBudget[key] += ch.reservedBudget
      ch.reservedBudget = 0
      wakeBudgetWaiters(key)
    }

    const ch1 = {
      sendCredit: initial?.cs ?? INITIAL_CONTROL_CREDIT,
      recvCredit: initial?.cr ?? budgets.control,
      consumed: initial?.cc ?? 0,
      window: initial?.cw ?? budgets.control,
      outbound: [] as OutboundPiece[],
      pendingIn: [] as Uint8Array[],
      pendingInBytes: 0,
      pendingInUncounted: 0,
      inboxBytes: 0,
      sendingPartial: false,
      receivingPartial: false,
    }

    const tier0: Frame[] = []
    const dynamicChannels = new Map<number, DynamicChannelState>()
    const pendingIncoming = new Set<number>()
    const tier2Order: number[] = []
    const tier3Order: number[] = []
    const tombstones = new Set<number>()
    const tombstoneOrder: number[] = []

    const controlInbox = yield* Queue.unbounded<{ readonly message: In; readonly bytes: number }, Cause.Done>()
    const controlPendingEncode = yield* Queue.unbounded<Out>()
    const wake = yield* Queue.dropping<void>(1)

    const notifyWriter = () => {
      if (!closed) Queue.offerUnsafe(wake, undefined)
    }

    const notifyState = () => {
      options.onStateChange?.()
    }

    const recordTombstone = (channelID: number) => {
      if (tombstones.has(channelID)) return
      tombstones.add(channelID)
      tombstoneOrder.push(channelID)
      if (tombstoneOrder.length > RESET_TOMBSTONE_CAP) {
        const oldest = tombstoneOrder.shift()
        if (oldest !== undefined) tombstones.delete(oldest)
      }
    }

    const isClosedChannelID = (channelID: number) => {
      if (tombstones.has(channelID)) return true
      if (channelID < 2 || dynamicChannels.has(channelID) || pendingIncoming.has(channelID)) return false
      return (channelID % 2 === 1) === isHome ? channelID < nextChannelID : channelID <= lastRemoteChannelID
    }

    const channelListeners = new Set<(open: number) => void>()
    const notifyBusy = () => {
      options.onBusyChange?.(dynamicChannels.size)
      for (const listener of channelListeners) listener(dynamicChannels.size)
      notifyState()
    }

    const enqueueTier0 = (frame: Frame) => {
      if (closed) return
      tier0.push(frame)
      notifyWriter()
    }

    const removeOrder = (list: number[], id: number) => {
      const idx = list.indexOf(id)
      if (idx >= 0) list.splice(idx, 1)
    }

    const releaseChannel = (ch: DynamicChannelState, error?: ChannelError) => {
      if (ch.closed) return
      ch.closed = true
      recordTombstone(ch.id)
      dynamicChannels.delete(ch.id)
      removeOrder(tier2Order, ch.id)
      removeOrder(tier3Order, ch.id)
      returnBudget(ch)
      ch.outbound.length = 0
      ch.outboundBytes = 0
      const failure = error ?? new ChannelError({ code: ResetCode.Cancel, message: "Channel closed" })
      for (const waiter of ch.drainWaiters.splice(0)) Deferred.doneUnsafe(waiter, Effect.fail(failure))
      for (const waiter of ch.finWaiters.splice(0)) Deferred.doneUnsafe(waiter, Effect.fail(failure))
      if (ch.ackDeferred) Deferred.doneUnsafe(ch.ackDeferred, Effect.fail(failure))
      if (error) Queue.failCauseUnsafe(ch.inbound, Cause.fail(error))
      if (!error) Queue.endUnsafe(ch.inbound)
      notifyBusy()
    }

    const maybeFinalizeChannel = (ch: DynamicChannelState) => {
      if (ch.localFinSent && ch.remoteFin) releaseChannel(ch)
    }

    const endAll = Effect.suspend(() => {
      if (closed) return Effect.void
      closed = true
      const linkClosed = new ChannelError({ code: ResetCode.Cancel, message: "Link closed" })
      for (const ch of [...dynamicChannels.values()]) releaseChannel(ch, linkClosed)
      for (const list of Object.values(budgetWaiters)) {
        for (const waiter of list.splice(0)) Deferred.doneUnsafe(waiter, Effect.fail(linkClosed))
      }
      Queue.endUnsafe(controlInbox)
      Deferred.doneUnsafe(peerChannels, Effect.succeed([]))
      notifyState()
      return Effect.all([Queue.shutdown(controlPendingEncode), Queue.shutdown(wake)], { discard: true })
    })

    const sendControlWindowIfReady = () => {
      if (closed || ch1.consumed === 0) return
      const inboxEmpty = Queue.sizeUnsafe(controlInbox) === 0
      if (ch1.consumed < Math.floor(ch1.window / 2) && !(inboxEmpty && ch1.recvCredit < MAX_PAYLOAD)) return
      const inc = ch1.consumed
      ch1.consumed = 0
      ch1.recvCredit += inc
      enqueueTier0({ _tag: "WindowUpdate", channelID: CONTROL_CHANNEL, increment: inc })
    }

    const sendChannelWindow = (ch: DynamicChannelState, consumedBytes: number) => {
      if (ch.closed || ch.remoteFin || consumedBytes <= 0 || ch.recvWindow === 0) return
      ch.consumedSinceUpdate += consumedBytes
      if (ch.consumedSinceUpdate < Math.floor(ch.recvWindow / 2)) return
      const inc = ch.consumedSinceUpdate
      ch.consumedSinceUpdate = 0
      ch.recvCredit += inc
      enqueueTier0({ _tag: "WindowUpdate", channelID: ch.id, increment: inc })
    }

    const makeChannelHandle = (
      ch: DynamicChannelState,
      ack: Extract<OpenAckPayload, { readonly ok: true }>,
    ): Channel => {
      const chunks = Stream.fromEffectRepeat(
        Queue.take(ch.inbound).pipe(
          Effect.tap((chunk) => Effect.sync(() => sendChannelWindow(ch, chunk.byteLength))),
        ),
      ).pipe(
        Stream.catchCause((cause) => {
          const failure = Cause.squash(cause)
          if (Cause.isDone(failure)) return Stream.empty
          if (failure instanceof ChannelError) return Stream.fail(failure)
          return Stream.failCause(cause)
        }),
      )

      const send = (bytes: Uint8Array, sendOpts?: { readonly msgEnd?: boolean }) =>
        Effect.suspend(() => {
          if (ch.closed || ch.localFinQueued)
            return Effect.fail(new ChannelError({ code: ResetCode.Cancel, message: "Channel closed for writing" }))
          if (bytes.byteLength === 0 && !sendOpts?.msgEnd) return Effect.void
          ch.outbound.push({ bytes, offset: 0, msgEnd: sendOpts?.msgEnd ?? false })
          ch.outboundBytes += bytes.byteLength
          notifyWriter()
          const highWater = Math.max(ch.sendWindow, 256 * 1024)
          if (ch.outboundBytes < highWater) return Effect.void
          const waiter = Deferred.makeUnsafe<void, ChannelError>()
          ch.drainWaiters.push(waiter)
          return Deferred.await(waiter)
        })

      const finish = () =>
        Effect.suspend(() => {
          if (ch.localFinSent) return Effect.void
          if (ch.closed)
            return Effect.fail(new ChannelError({ code: ResetCode.Cancel, message: "Channel closed before finish" }))
          ch.localFinQueued = true
          notifyWriter()
          const waiter = Deferred.makeUnsafe<void, ChannelError>()
          ch.finWaiters.push(waiter)
          return Deferred.await(waiter)
        })

      const reset = (code: ResetCode, reason?: string) => {
        if (ch.closed) return
        const safeReason = truncateReason(reason)
        recordTombstone(ch.id)
        enqueueTier0({ _tag: "Reset", channelID: ch.id, code, ...(safeReason === undefined ? {} : { reason: safeReason }) })
        releaseChannel(ch, new ChannelError({ code, message: safeReason ?? "Channel reset" }))
      }

      return { id: ch.id, ack, chunks, send, finish, reset }
    }

    const pickNextFrame = (): Frame | undefined => {
      if (tier0.length > 0) return tier0.shift()

      // Tier 1: strict-priority pre-opened control channel (`ch 1`)
      if (ch1.outbound.length > 0 && ch1.sendCredit > 0) {
        const head = ch1.outbound[0]
        const remaining = head.bytes.byteLength - head.offset
        const take = Math.min(remaining, MAX_PAYLOAD, ch1.sendCredit)
        const slice = head.bytes.subarray(head.offset, head.offset + take)
        head.offset += take
        ch1.sendCredit -= take
        const done = head.offset >= head.bytes.byteLength
        if (done) ch1.outbound.shift()
        ch1.sendingPartial = !done
        return {
          _tag: "Data",
          channelID: CONTROL_CHANNEL,
          fin: false,
          msgEnd: done && head.msgEnd,
          payload: slice,
        }
      }

      // Tier 2: interactive `pty` channels (round-robin)
      const ptyFrame = takeDynamicFrame(tier2Order, MAX_PAYLOAD)
      if (ptyFrame) return ptyFrame

      // Tier 3: weighted DRR across `mcp`, `forward`, `bulk`
      return takeDynamicFrame(tier3Order, peerMaxBulkPayload)
    }

    const takeDynamicFrame = (order: number[], maxChunkCap: number): Frame | undefined => {
      const count = order.length
      if (count === 0) return undefined
      const maxSlice = Math.min(MAX_PAYLOAD, maxChunkCap)

      for (let visited = 0; visited < count; visited++) {
        const id = order.shift()
        if (id === undefined) break
        const ch = dynamicChannels.get(id)
        if (!ch || ch.closed) continue
        order.push(id)

        if (ch.outbound.length === 0) {
          if (ch.localFinQueued && !ch.localFinSent) {
            ch.localFinSent = true
            for (const waiter of ch.finWaiters.splice(0)) Deferred.doneUnsafe(waiter, Effect.void)
            maybeFinalizeChannel(ch)
            return { _tag: "Data", channelID: id, fin: true, msgEnd: false, payload: new Uint8Array(0) }
          }
          ch.deficit = 0
          continue
        }

        if (ch.sendCredit === 0) continue

        const quantum = quantumOfClass(ch.channelClass, relayed)
        if (ch.deficit <= 0) ch.deficit += quantum
        const head = ch.outbound[0]
        const remaining = head.bytes.byteLength - head.offset
        const cap = Math.min(remaining, maxSlice, ch.sendCredit, Math.max(ch.deficit, 1))
        const slice = head.bytes.subarray(head.offset, head.offset + cap)
        head.offset += cap
        ch.outboundBytes -= cap
        ch.sendCredit -= cap
        ch.deficit = Math.max(0, ch.deficit - cap)

        const pieceDone = head.offset >= head.bytes.byteLength
        if (pieceDone) ch.outbound.shift()
        const msgEnd = pieceDone && head.msgEnd

        const sendFinNow = ch.outbound.length === 0 && ch.localFinQueued && !ch.localFinSent
        if (sendFinNow) {
          ch.localFinSent = true
          for (const waiter of ch.finWaiters.splice(0)) Deferred.doneUnsafe(waiter, Effect.void)
        }

        const lowWater = Math.max(Math.floor(ch.sendWindow / 2), 128 * 1024)
        if (ch.outboundBytes <= lowWater && ch.drainWaiters.length > 0) {
          for (const waiter of ch.drainWaiters.splice(0)) Deferred.doneUnsafe(waiter, Effect.void)
        }

        if (sendFinNow) maybeFinalizeChannel(ch)
        return { _tag: "Data", channelID: id, fin: sendFinNow, msgEnd, payload: slice }
      }
      return undefined
    }

    const currentSettings = (): Settings => ({
      version: 1,
      controlCredit: budgets.control,
      maxBulkPayload: relayed ? RELAYED_BULK_PAYLOAD : MAX_PAYLOAD,
      channels: [...supported],
    })

    if (options.sendSettings !== false) enqueueTier0({ _tag: "Settings", settings: currentSettings() })

    yield* Effect.addFinalizer(() => endAll)

    // Control encoder fiber: serializes outbound `control` JSON messages into `ch1.outbound` without blocking callers.
    yield* Effect.forkScoped(
      Effect.forever(
        Effect.flatMap(Queue.take(controlPendingEncode), (message) =>
          Effect.flatMap(codec.encode(message), (bytes) =>
            bytes.byteLength > MAX_CONTROL_MESSAGE
              ? Effect.fail("TooLong" as const)
              : Effect.sync(() => {
                  ch1.outbound.push({ bytes, offset: 0, msgEnd: true })
                  notifyWriter()
                }),
          ),
        ),
      ).pipe(Effect.ignore, Effect.ensuring(endAll)),
    )

    // Single outbound DRR writer fiber.
    yield* Effect.forkScoped(
      Effect.forever(
        Effect.gen(function* () {
          const frame = pickNextFrame()
          if (!frame) {
            yield* Queue.take(wake)
            return
          }
          const plaintext = yield* Effect.fromResult(encodeFrame(frame))
          const ciphertext = yield* Effect.fromResult(ciphers.send.encrypt(plaintext))
          yield* carrier.send(ciphertext)
          notifyState()
        }),
      ).pipe(Effect.ignore, Effect.ensuring(endAll)),
    )

    const perChannelCapFor = (channelClass: ChannelClass, requested: number) =>
      channelClass === "forward"
        ? Math.min(requested, FORWARD_WINDOW)
        : channelClass === "bulk"
          ? Math.min(
              requested,
              relayed
                ? RELAYED_PER_CHANNEL_BULK_CREDIT
                : Math.min(PER_CHANNEL_BULK_CREDIT, Math.max(MIN_CHANNEL_WINDOW, Math.floor(budgets.bulk / 2))),
            )
          : requested

    const reserveBudget = (key: keyof typeof availableBudget, requested: number, minRequired: number) =>
      Effect.gen(function* () {
        while (true) {
          if (closed) return yield* Effect.fail(new ChannelError({ code: ResetCode.Cancel, message: "Link closed" }))
          if (peerGoAway !== undefined || localGoAway)
            return yield* Effect.fail(new ChannelError({ code: ResetCode.Superseded, message: "Link superseded" }))
          if (requested === 0) return 0
          if (availableBudget[key] >= minRequired) {
            const take = Math.min(requested, availableBudget[key])
            availableBudget[key] -= take
            return take
          }
          const waiter = Deferred.makeUnsafe<void, ChannelError>()
          budgetWaiters[key].push(waiter)
          yield* Deferred.await(waiter).pipe(
            Effect.onInterrupt(() =>
              Effect.sync(() => {
                const idx = budgetWaiters[key].indexOf(waiter)
                if (idx >= 0) budgetWaiters[key].splice(idx, 1)
              }),
            ),
          )
        }
      })

    const handleFrame = (frame: Frame): Effect.Effect<void, FrameError> => {
      switch (frame._tag) {
        case "Settings": {
          if (frame.settings.maxBulkPayload !== undefined) peerMaxBulkPayload = frame.settings.maxBulkPayload
          if (!peerSettingsReceived) {
            peerSettingsReceived = true
            Deferred.doneUnsafe(peerChannels, Effect.succeed(frame.settings.channels))
            const delta = frame.settings.controlCredit - INITIAL_CONTROL_CREDIT
            if (delta > 0) {
              if (ch1.sendCredit + delta > MAX_WINDOW) return Effect.fail("FlowControl")
              ch1.sendCredit += delta
              notifyWriter()
            }
          }
          return Effect.void
        }
        case "WindowUpdate": {
          if (frame.channelID === CONTROL_CHANNEL) {
            if (ch1.sendCredit + frame.increment > MAX_WINDOW) return Effect.fail("FlowControl")
            ch1.sendCredit += frame.increment
            notifyWriter()
            return Effect.void
          }
          if (isClosedChannelID(frame.channelID)) return Effect.void
          const ch = dynamicChannels.get(frame.channelID)
          if (!ch) return Effect.fail("BadFrame")
          if (ch.sendCredit + frame.increment > MAX_WINDOW) return Effect.fail("FlowControl")
          ch.sendCredit += frame.increment
          if (ch.sendCredit > ch.sendWindow) ch.sendWindow = ch.sendCredit
          notifyWriter()
          return Effect.void
        }
        case "Open": {
          const expectedEven = isHome
          if ((frame.channelID % 2 === 0) !== expectedEven || frame.channelID <= lastRemoteChannelID)
            return Effect.fail("BadFrame")
          lastRemoteChannelID = frame.channelID
          if (localGoAway) {
            recordTombstone(frame.channelID)
            enqueueTier0({
              _tag: "OpenAck",
              channelID: frame.channelID,
              ack: { ok: false, code: ResetCode.Superseded, message: "Link draining" },
            })
            return Effect.void
          }
          if (dynamicChannels.size + pendingIncoming.size >= MAX_CONCURRENT_CHANNELS) {
            recordTombstone(frame.channelID)
            enqueueTier0({
              _tag: "OpenAck",
              channelID: frame.channelID,
              ack: { ok: false, code: ResetCode.FlowControl, message: "Too many concurrent channels" },
            })
            return Effect.void
          }
          if (!options.onOpen) {
            recordTombstone(frame.channelID)
            enqueueTier0({
              _tag: "OpenAck",
              channelID: frame.channelID,
              ack: { ok: false, code: ResetCode.Unsupported, message: `Unsupported channel kind: ${frame.open.kind}` },
            })
            return Effect.void
          }
          const channelClass = classOfOpen(frame.open)
          pendingIncoming.add(frame.channelID)
          let settled = false
          const incoming: IncomingChannel = {
            id: frame.channelID,
            open: frame.open,
            accept: (ack) =>
              Effect.uninterruptibleMask((restore) =>
                Effect.gen(function* () {
                  if (settled || closed || localGoAway || tombstones.has(frame.channelID)) return undefined
                  settled = true
                  const key = budgetKey(channelClass)
                  const requested = perChannelCapFor(channelClass, ack.initialCredit)
                  const minRequired = requested > 0 ? Math.min(requested, MIN_CHANNEL_WINDOW) : 0
                  const reserved = yield* restore(reserveBudget(key, requested, minRequired))
                  pendingIncoming.delete(frame.channelID)
                  if (closed || localGoAway || tombstones.has(frame.channelID)) {
                    availableBudget[key] += reserved
                    wakeBudgetWaiters(key)
                    return undefined
                  }
                  const ch: DynamicChannelState = {
                    id: frame.channelID,
                    channelClass,
                    recvWindow: reserved,
                    reservedBudget: reserved,
                    sendCredit: frame.open.initialCredit,
                    sendWindow: frame.open.initialCredit,
                    recvCredit: reserved,
                    consumedSinceUpdate: 0,
                    localFinQueued: false,
                    localFinSent: false,
                    remoteFin: frame.open.kind === "bulk-read",
                    closed: false,
                    deficit: 0,
                    outbound: [],
                    outboundBytes: 0,
                    drainWaiters: [],
                    finWaiters: [],
                    inbound: Effect.runSync(Queue.unbounded()),
                  }
                  dynamicChannels.set(frame.channelID, ch)
                  ;(channelClass === "pty" ? tier2Order : tier3Order).push(frame.channelID)
                  notifyBusy()
                  const ackPayload: Extract<OpenAckPayload, { readonly ok: true }> = {
                    ok: true,
                    initialCredit: reserved,
                    ...(ack.info === undefined ? {} : { info: ack.info }),
                  }
                  enqueueTier0({ _tag: "OpenAck", channelID: frame.channelID, ack: ackPayload })
                  return makeChannelHandle(ch, ackPayload)
                }),
              ).pipe(Effect.orElseSucceed(() => undefined)),
            reject: (code, message, fsError) => {
              if (settled || closed || tombstones.has(frame.channelID)) return
              settled = true
              pendingIncoming.delete(frame.channelID)
              recordTombstone(frame.channelID)
              enqueueTier0({
                _tag: "OpenAck",
                channelID: frame.channelID,
                ack: {
                  ok: false,
                  code,
                  message,
                  ...(fsError === undefined ? {} : { fsError }),
                },
              })
            },
          }
          return options
            .onOpen(incoming)
            .pipe(
              Effect.ensuring(Effect.sync(() => void pendingIncoming.delete(frame.channelID))),
              Effect.forkIn(scope),
              Effect.asVoid,
            )
        }
        case "OpenAck": {
          if (isClosedChannelID(frame.channelID)) return Effect.void
          const ch = dynamicChannels.get(frame.channelID)
          if (!ch || !ch.ackDeferred) return Effect.fail("BadFrame")
          if (!frame.ack.ok) {
            recordTombstone(frame.channelID)
            releaseChannel(
              ch,
              new ChannelError({
                code: frame.ack.code,
                message: frame.ack.message,
                ...(frame.ack.fsError === undefined ? {} : { fsError: frame.ack.fsError }),
              }),
            )
            return Effect.void
          }
          ch.sendCredit = frame.ack.initialCredit
          ch.sendWindow = frame.ack.initialCredit
          Deferred.doneUnsafe(ch.ackDeferred, Effect.succeed(frame.ack))
          notifyWriter()
          return Effect.void
        }
        case "Data": {
          if (frame.channelID === CONTROL_CHANNEL) {
            if (frame.payload.byteLength > ch1.recvCredit) return Effect.fail("FlowControl")
            ch1.recvCredit -= frame.payload.byteLength
            ch1.pendingInBytes += frame.payload.byteLength
            if (ch1.pendingInBytes > MAX_CONTROL_MESSAGE) return Effect.fail("TooLong")
            ch1.pendingIn.push(frame.payload)
            ch1.receivingPartial = !frame.msgEnd
            if (!frame.msgEnd) {
              if (Queue.sizeUnsafe(controlInbox) === 0) {
                ch1.consumed += frame.payload.byteLength
                sendControlWindowIfReady()
                return Effect.void
              }
              ch1.pendingInUncounted += frame.payload.byteLength
              return Effect.void
            }
            const totalBytes = ch1.pendingInBytes
            const uncounted = ch1.pendingInUncounted + frame.payload.byteLength
            const assembled =
              ch1.pendingIn.length === 1
                ? ch1.pendingIn[0]
                : (() => {
                    const merged = new Uint8Array(totalBytes)
                    ch1.pendingIn.reduce((offset, piece) => {
                      merged.set(piece, offset)
                      return offset + piece.byteLength
                    }, 0)
                    return merged
                  })()
            ch1.pendingIn = []
            ch1.pendingInBytes = 0
            ch1.pendingInUncounted = 0
            return codec.decode(assembled).pipe(
              Effect.mapError(() => "BadFrame" as const),
              Effect.tap((message) =>
                Effect.sync(() => {
                  ch1.inboxBytes += uncounted
                  Queue.offerUnsafe(controlInbox, { message, bytes: uncounted })
                }),
              ),
              Effect.asVoid,
            )
          }

          if (isClosedChannelID(frame.channelID)) return Effect.void
          const ch = dynamicChannels.get(frame.channelID)
          if (!ch || ch.remoteFin) return Effect.fail("BadFrame")
          if (frame.payload.byteLength > ch.recvCredit) return Effect.fail("FlowControl")
          ch.recvCredit -= frame.payload.byteLength
          if (frame.payload.byteLength > 0) Queue.offerUnsafe(ch.inbound, frame.payload)
          if (frame.fin) {
            ch.remoteFin = true
            returnBudget(ch)
            Queue.endUnsafe(ch.inbound)
            maybeFinalizeChannel(ch)
          }
          return Effect.void
        }
        case "Reset": {
          if (isClosedChannelID(frame.channelID)) return Effect.void
          if (pendingIncoming.delete(frame.channelID)) {
            recordTombstone(frame.channelID)
            return Effect.void
          }
          const ch = dynamicChannels.get(frame.channelID)
          if (!ch) return Effect.fail("BadFrame")
          recordTombstone(frame.channelID)
          releaseChannel(
            ch,
            new ChannelError({
              code: frame.code,
              message: frame.reason ?? `Channel reset (${frame.code})`,
            }),
          )
          return Effect.void
        }
        case "GoAway": {
          peerGoAway = frame.lastChannelID
          const err = new ChannelError({
            code: frame.code,
            message: frame.reason ?? "Link going away",
          })
          for (const ch of [...dynamicChannels.values()]) {
            const localInitiated = (ch.id % 2 === 1) === isHome
            if (localInitiated && ch.id > frame.lastChannelID) {
              recordTombstone(ch.id)
              releaseChannel(ch, err)
            }
          }
          return Effect.void
        }
      }
    }

    // Single inbound demux reader fiber.
    yield* Effect.forkScoped(
      Effect.forever(
        Effect.gen(function* () {
          const ciphertext = yield* carrier.receive
          const plaintext = yield* Effect.fromResult(ciphers.receive.decrypt(ciphertext))
          const frame = yield* Effect.fromResult(decodeFrame(plaintext))
          yield* handleFrame(frame)
          notifyState()
        }),
      ).pipe(
        Effect.tapError((error) =>
          typeof error !== "string" && error._tag === "Link.Closed"
            ? Effect.void
            : Effect.logWarning("Mux link reader failed", error),
        ),
        Effect.ignore,
        Effect.ensuring(endAll),
      ),
    )

    const openDynamic = (payload: OpenPayload, channelClass = classOfOpen(payload)) =>
      Effect.uninterruptibleMask((restore) =>
        Effect.gen(function* () {
          if (closed) return yield* Effect.fail(new ChannelError({ code: ResetCode.Cancel, message: "Link closed" }))
          if (peerGoAway !== undefined || localGoAway)
            return yield* Effect.fail(new ChannelError({ code: ResetCode.Superseded, message: "Link superseded" }))
          if (dynamicChannels.size >= MAX_CONCURRENT_CHANNELS)
            return yield* Effect.fail(new ChannelError({ code: ResetCode.FlowControl, message: "Too many open channels" }))
          if (nextChannelID > MAX_WINDOW - 2)
            return yield* Effect.fail(
              new ChannelError({ code: ResetCode.FlowControl, message: "Channel ID space exhausted" }),
            )

          const key = budgetKey(channelClass)
          const requested = perChannelCapFor(channelClass, payload.initialCredit)
          const minRequired = requested > 0 ? Math.min(requested, MIN_CHANNEL_WINDOW) : 0
          const reserved = yield* restore(reserveBudget(key, requested, minRequired))

          const releaseReserved = () => {
            availableBudget[key] += reserved
            wakeBudgetWaiters(key)
          }
          if (closed || peerGoAway !== undefined || localGoAway) {
            releaseReserved()
            return yield* Effect.fail(
              new ChannelError({
                code: peerGoAway !== undefined || localGoAway ? ResetCode.Superseded : ResetCode.Cancel,
                message: peerGoAway !== undefined || localGoAway ? "Link superseded" : "Link closed",
              }),
            )
          }
          if (dynamicChannels.size + pendingIncoming.size >= MAX_CONCURRENT_CHANNELS) {
            releaseReserved()
            return yield* Effect.fail(
              new ChannelError({ code: ResetCode.FlowControl, message: "Too many open channels" }),
            )
          }

          const openWithBudget: OpenPayload = { ...payload, initialCredit: reserved }
          const encodedOpen = encodeFrame({ _tag: "Open", channelID: nextChannelID, open: openWithBudget })
          if (Result.isFailure(encodedOpen)) {
            releaseReserved()
            return yield* Effect.fail(
              new ChannelError({ code: ResetCode.ProtocolError, message: `Invalid OPEN frame: ${encodedOpen.failure}` }),
            )
          }

          const id = nextChannelID
          nextChannelID += 2
          const ackDeferred = Deferred.makeUnsafe<Extract<OpenAckPayload, { readonly ok: true }>, ChannelError>()
          const ch: DynamicChannelState = {
            id,
            channelClass,
            recvWindow: reserved,
            reservedBudget: reserved,
            sendCredit: 0,
            sendWindow: 0,
            recvCredit: reserved,
            consumedSinceUpdate: 0,
            localFinQueued: payload.kind === "bulk-read",
            localFinSent: payload.kind === "bulk-read",
            remoteFin: false,
            closed: false,
            deficit: 0,
            outbound: [],
            outboundBytes: 0,
            drainWaiters: [],
            finWaiters: [],
            inbound: Effect.runSync(Queue.unbounded()),
            ackDeferred,
          }
          dynamicChannels.set(id, ch)
          ;(channelClass === "pty" ? tier2Order : tier3Order).push(id)
          notifyBusy()
          enqueueTier0({ _tag: "Open", channelID: id, open: openWithBudget })
          return yield* restore(Deferred.await(ackDeferred)).pipe(
            Effect.map((ack) => makeChannelHandle(ch, ack)),
            Effect.onInterrupt(() =>
              Effect.sync(() => {
                if (!ch.closed) {
                  recordTombstone(id)
                  enqueueTier0({ _tag: "Reset", channelID: id, code: ResetCode.Cancel, reason: "Interrupted" })
                  releaseChannel(ch, new ChannelError({ code: ResetCode.Cancel, message: "Interrupted" }))
                }
              }),
            ),
          )
        }),
      )

    const messages: Stream.Stream<In> = Stream.fromEffectRepeat(
      Queue.take(controlInbox).pipe(
        Effect.tap(({ bytes }) =>
          Effect.sync(() => {
            ch1.inboxBytes = Math.max(0, ch1.inboxBytes - bytes)
            ch1.consumed += bytes
            if (Queue.sizeUnsafe(controlInbox) === 0 && ch1.pendingInUncounted > 0) {
              ch1.consumed += ch1.pendingInUncounted
              ch1.pendingInUncounted = 0
            }
            sendControlWindowIfReady()
            notifyState()
          }),
        ),
        Effect.map(({ message }) => message),
      ),
    ).pipe(
      Stream.catchCause((cause) => (Cause.isDone(Cause.squash(cause)) ? Stream.empty : Stream.failCause(cause))),
      Stream.ignore,
    )

    const session: Session<In, Out> = {
      send: (message) => {
        if (!closed) Queue.offerUnsafe(controlPendingEncode, message)
      },
      messages,
      open: openDynamic,
      goAway: (code, reason) => {
        localGoAway = true
        const safeReason = truncateReason(reason)
        enqueueTier0({
          _tag: "GoAway",
          lastChannelID: lastRemoteChannelID,
          code,
          ...(safeReason === undefined ? {} : { reason: safeReason }),
        })
        const superseded = new ChannelError({ code: ResetCode.Superseded, message: "Link draining" })
        for (const list of Object.values(budgetWaiters)) {
          for (const waiter of list.splice(0)) Deferred.doneUnsafe(waiter, Effect.fail(superseded))
        }
      },
      snapshot: () => {
        if (
          closed ||
          localGoAway ||
          peerGoAway !== undefined ||
          dynamicChannels.size > 0 ||
          pendingIncoming.size > 0 ||
          tier0.length > 0 ||
          ch1.outbound.length > 0 ||
          ch1.pendingInBytes > 0 ||
          ch1.inboxBytes > 0 ||
          Queue.sizeUnsafe(controlInbox) > 0 ||
          Queue.sizeUnsafe(controlPendingEncode) > 0 ||
          ch1.sendingPartial ||
          ch1.receivingPartial
        )
          return undefined
        return {
          cs: ch1.sendCredit,
          cr: ch1.recvCredit,
          cc: ch1.consumed,
          cw: ch1.window,
          nc: nextChannelID,
          lr: lastRemoteChannelID,
          mb: peerMaxBulkPayload,
          ps: peerSettingsReceived,
        }
      },
      openChannels: () => dynamicChannels.size,
      onChannelsChange: (listener) => {
        channelListeners.add(listener)
        return () => {
          channelListeners.delete(listener)
        }
      },
      bulkBudget: () => budgets.bulk,
      peerChannels: Deferred.await(peerChannels),
    }

    return session
  })
