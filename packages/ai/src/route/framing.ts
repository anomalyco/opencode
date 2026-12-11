import { Cause, Effect, Pull, Stream } from "effect"
import type { NonEmptyReadonlyArray } from "effect/Array"
import { makeParser } from "effect/encoding/Sse"
import { AIError } from "../schema/index.js"
import { isNonEmpty } from "./fast-stream.js"
import { reportedCode } from "../utils/provider-codes.js"

/**
 * Decode a streaming HTTP response body into provider-protocol frames.
 *
 * `Framing` is the byte-stream-shaped seam between transport and protocol:
 *
 * - SSE (`Framing.sse`) — UTF-8 decode the body, run the SSE channel decoder,
 *   and emit the `data:` payload of each non-empty event. The default drops
 *   `[DONE]`; protocols that use it as a terminal select `sseWithDone`.
 * - AWS event stream — length-prefixed binary frames with CRC checksums.
 *   Each emitted frame is one parsed binary event record.
 * - Media streams — newline-delimited JSON (`lines`) or the whole body as one
 *   frame (`document`); chunked binary bodies need no framing.
 *
 * The frame type is opaque to this layer; the protocol's event schema decodes
 * each frame before its state machine handles it.
 */
export interface Definition<Frame> {
  readonly id: string
  readonly frame: (bytes: Stream.Stream<Uint8Array, AIError>) => Stream.Stream<Frame, AIError>
  /** Original wire representation when framing transforms the provider payload. */
  readonly body?: (frame: Frame) => string | undefined
  /** Provider value exposed as a `raw` event when framing adds fields of its own. Defaults to the frame. */
  readonly raw?: (frame: Frame) => unknown
}

/**
 * `framing` step for Server-Sent Events. Decodes UTF-8, runs the SSE channel
 * decoder, optionally filters named events, and drops empty events and known
 * keepalives that proxies send as data. `[DONE]` is dropped by default or
 * retained for protocols that use it as their stream boundary. Retry control events are ignored without
 * interrupting the stream. Decoder failures become provider output errors so
 * the public error channel stays `AIError`.
 */
export const sseFraming = (
  bytes: Stream.Stream<Uint8Array, AIError>,
  events?: ReadonlySet<string>,
  includeDone = false,
): Stream.Stream<string, AIError> =>
  Stream.transformPull(bytes, (pull) =>
      Effect.sync(() => {
        const decoder = new TextDecoder("utf-8")
        let output: string[] = []
        let finished = false
        let pendingError: AIError | undefined
        const parser = makeParser((event) => {
          if (
            event._tag === "Event" &&
            (events === undefined || events.has(event.event)) &&
            event.data.length > 0 &&
            // Some OpenAI-compatible proxies serialize an empty flush as a bare
            // `data: null`, between events or after `[DONE]`. No protocol has a
            // null event, so it carries nothing and must not abort the stream.
            event.data !== "null" &&
            // Vertex AI partner models (e.g. `xai/grok-4.6`) send their SSE
            // keepalive comment as `data: : keepalive` while reasoning.
            event.data !== ": keepalive" &&
            (event.data !== "[DONE]" || includeDone || (events !== undefined && event.event !== "message"))
          )
            output.push(event.data)
        })
        const feedChunk = (chunk: string): AIError | undefined => {
          const error = parser.feed(chunk)
          if (!error) return undefined
          const reason = new AIError.InvalidOutput({
            route: "sse",
            message: error.message,
            body: chunk,
            cause: error,
            code: reportedCode(chunk, undefined),
          })
          return new AIError({ reason })
        }
        type FramePull = Pull.Pull<NonEmptyReadonlyArray<string>, AIError, void>
        const pullStep: FramePull = Pull.matchEffect(pull, {
          onSuccess: (chunks): FramePull => {
            for (let i = 0; i < chunks.length; i++) {
              const text = decoder.decode(chunks[i], { stream: true })
              if (text.length === 0) continue
              const error = feedChunk(text)
              if (error !== undefined) {
                if (isNonEmpty(output)) {
                  const batch = output
                  output = []
                  pendingError = error
                  return Effect.succeed(batch)
                }
                return Effect.fail(error)
              }
            }
            if (isNonEmpty(output)) {
              const batch = output
              output = []
              return Effect.succeed(batch)
            }
            return next
          },
          onFailure: Effect.failCause,
          onDone: (): FramePull => {
            finished = true
            const tail = decoder.decode()
            if (tail.length > 0) {
              const error = feedChunk(tail)
              if (error !== undefined) {
                if (isNonEmpty(output)) {
                  const batch = output
                  output = []
                  pendingError = error
                  return Effect.succeed(batch)
                }
                return Effect.fail(error)
              }
            }
            if (isNonEmpty(output)) {
              const batch = output
              output = []
              return Effect.succeed(batch)
            }
            return Cause.done()
          },
        })
        const next: FramePull = Effect.suspend(() => {
          if (pendingError !== undefined) {
            const error = pendingError
            pendingError = undefined
            return Effect.fail(error)
          }
          if (finished) return Cause.done()
          return pullStep
        })
        return next
      }),
  )

/** Server-Sent Events framing. Used by every JSON-streaming HTTP provider. */
export const sse: Definition<string> = { id: "sse", frame: sseFraming }

/** Server-Sent Events framing that retains the conventional `[DONE]` sentinel. */
export const sseWithDone: Definition<string> = {
  id: "sse",
  frame: (bytes) => sseFraming(bytes, undefined, true),
}

/** SSE framing restricted to protocol-recognized event names. */
export const sseEvents = (events: ReadonlySet<string>): Definition<string> => ({
  id: "sse",
  frame: (bytes) => sseFraming(bytes, events),
})

export const lines: Definition<string> = {
  id: "lines",
  frame: (bytes) =>
    bytes.pipe(
      Stream.decodeText(),
      Stream.splitLines,
      Stream.filter((line) => line.trim().length > 0),
    ),
}

export const document: Definition<string> = {
  id: "document",
  frame: (bytes) => Stream.fromEffect(Stream.mkString(bytes.pipe(Stream.decodeText()))),
}

export * as Framing from "./framing.js"
