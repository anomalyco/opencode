import type { EventStreamCodec } from "@smithy/eventstream-codec"
import { Effect, Stream } from "effect"
import { Base64 } from "effect/encoding"
import { AIError, withContext } from "../schema/index.js"
import { Framing } from "../route/framing.js"
import { ProviderShared } from "./shared.js"

// Bedrock streams responses using the AWS event stream binary protocol — each
// frame is `[length:4][headers-length:4][prelude-crc:4][headers][payload][crc:4]`.
// We use `@smithy/eventstream-codec` to validate framing and CRCs, then
// reconstruct the JSON wrapping by `:event-type` so the chunk schema can match.
const utf8 = new TextDecoder()

// Cursor-tracking buffer state. Bytes accumulate in `buffer`; `offset` is the
// read position. Reading by `subarray` is zero-copy. We only allocate a fresh
// buffer when a new network chunk arrives and we need to append.
interface FrameBufferState {
  readonly buffer: Uint8Array
  readonly offset: number
}

const initialFrameBuffer: FrameBufferState = { buffer: new Uint8Array(0), offset: 0 }

export const Frame = ProviderShared.JsonObject
export type Frame = typeof Frame.Type

// Keep wire headers and payload off `Frame` so happy-path frames skip JSON encoding
// and `Schema.decode` does not read or copy a `rawBody` field on every frame.
const rawBodies = new WeakMap<Frame, { readonly headers: unknown; readonly body: string }>()

type FrameInput = { readonly _tag: "Chunk"; readonly bytes: Uint8Array } | { readonly _tag: "End" }

const endOfStream: FrameInput = { _tag: "End" }

const appendChunk = (state: FrameBufferState, chunk: Uint8Array): FrameBufferState => {
  const remaining = state.buffer.length - state.offset
  // Compact: drop the consumed prefix and append the new chunk in one alloc.
  // This bounds buffer growth to at most one network chunk past the live
  // window, regardless of stream length.
  const next = new Uint8Array(remaining + chunk.length)
  next.set(state.buffer.subarray(state.offset), 0)
  next.set(chunk, remaining)
  return { buffer: next, offset: 0 }
}

const consumeFrames = (route: string, eventCodec: EventStreamCodec) => (state: FrameBufferState, input: FrameInput) =>
  Effect.gen(function* () {
    if (input._tag === "End") {
      const remaining = state.buffer.subarray(state.offset)
      if (remaining.length > 0)
        return yield* new AIError({
          reason: new AIError.Provider({
            problem: "incomplete-stream",
            message: `Incomplete Bedrock Converse event-stream frame: ${remaining.length} buffered bytes remain at end of stream`,
            body: Base64.encode(remaining),
          }),
        })
      return [state, []] as const
    }

    let cursor = appendChunk(state, input.bytes)
    const out: Frame[] = []
    while (cursor.buffer.length - cursor.offset >= 4) {
      const view = cursor.buffer.subarray(cursor.offset)
      const totalLength = new DataView(view.buffer, view.byteOffset, view.byteLength).getUint32(0, false)
      if (view.length < totalLength) break

      const decoded = yield* Effect.try({
        try: () => eventCodec.decode(view.subarray(0, totalLength)),
        catch: (error) =>
          ProviderShared.eventError(
            route,
            `Failed to decode Bedrock Converse event-stream frame: ${
              error instanceof Error ? error.message : String(error)
            }`,
            Base64.encode(view.subarray(0, totalLength)),
            error,
          ),
      })
      cursor = { buffer: cursor.buffer, offset: cursor.offset + totalLength }

      const payload = utf8.decode(decoded.body)
      const messageType = decoded.headers[":message-type"]?.value
      if (messageType === "error") {
        const code = decoded.headers[":error-code"]?.value
        const message = decoded.headers[":error-message"]?.value
        return yield* ProviderShared.eventError(
          route,
          [code, message].filter((value): value is string => typeof value === "string").join(": ") ||
            "Bedrock Converse event-stream error",
          ProviderShared.encodeJson({ headers: decoded.headers, body: payload }),
        )
      }
      const eventType =
        messageType === "event"
          ? decoded.headers[":event-type"]?.value
          : messageType === "exception"
            ? decoded.headers[":exception-type"]?.value
            : undefined
      if (typeof eventType !== "string") continue
      if (!payload) continue
      // The AWS event stream pads short payloads with a `p` field. Drop it
      // before handing the object to the chunk schema. JSON decode goes
      // through the shared Schema-driven codec to satisfy the package rule
      // against ad-hoc `JSON.parse` calls.
      const parsed = yield* ProviderShared.parseJson(
        route,
        payload,
        "Failed to parse Bedrock Converse event-stream payload",
      ).pipe(
        Effect.mapError(
          (error) =>
            new AIError({
              reason: withContext(error.reason, {
                body: ProviderShared.encodeJson({ headers: decoded.headers, body: payload }),
              }),
            }),
        ),
      )
      if (!ProviderShared.isRecord(parsed))
        return yield* ProviderShared.eventError(
          route,
          "Failed to parse Bedrock Converse event-stream payload",
          ProviderShared.encodeJson({ headers: decoded.headers, body: payload }),
        )
      const { p: _, ...event } = parsed
      const frame: Frame =
        messageType === "exception" ? { exception: { type: eventType, details: event } } : { [eventType]: event }
      rawBodies.set(frame, { headers: decoded.headers, body: payload })
      out.push(frame)
    }
    return [cursor, out] as const
  })

/**
 * AWS event-stream framing for Bedrock Converse. Each frame is decoded by
 * `@smithy/eventstream-codec` (length + header + payload + CRC) and rewrapped
 * under its `:event-type` header so the chunk schema can match the JSON
 * payload directly.
 */
export const framing = (route: string): Framing.Definition<Frame> => ({
  body: (frame) => {
    const raw = rawBodies.get(frame)
    return raw === undefined ? undefined : ProviderShared.encodeJson(raw)
  },
  // Copy so callers retaining raw events do not keep the `rawBodies` WeakMap entry alive.
  raw: (frame) => ({ ...frame }),
  frame: (bytes) =>
    Stream.unwrap(
      loadCodec(route).pipe(
        Effect.map((eventCodec) =>
          bytes.pipe(
            Stream.map((bytes): FrameInput => ({ _tag: "Chunk", bytes })),
            Stream.concat(Stream.succeed(endOfStream)),
            Stream.mapAccumEffect(() => initialFrameBuffer, consumeFrames(route, eventCodec)),
          ),
        ),
      ),
    ),
})

// Loaded with the first response, so importing a Bedrock provider does not load the AWS codec.
const loadCodec = (route: string) =>
  Effect.tryPromise({
    try: async () => {
      const [{ EventStreamCodec }, { fromUtf8, toUtf8 }] = await Promise.all([
        import("@smithy/eventstream-codec"),
        import("@smithy/util-utf8"),
      ])
      return new EventStreamCodec(toUtf8, fromUtf8)
    },
    catch: (error) =>
      ProviderShared.eventError(
        route,
        `Failed to load the Bedrock Converse event-stream decoder: ${ProviderShared.errorText(error)}`,
        undefined,
        error,
      ),
  })

export * as BedrockEventStream from "./bedrock-event-stream.js"
