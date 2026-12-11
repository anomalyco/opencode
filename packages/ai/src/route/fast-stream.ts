import { Effect, type Schema, Stream } from "effect"
import type { NonEmptyReadonlyArray } from "effect/Array"
import type { HttpClientError, HttpClientResponse } from "effect/http"
import type { AIError, StreamEvent } from "../schema/index.js"
import type { ProtocolStream } from "./protocol.js"

/**
 * Internal fast-path hooks for protocol stream decoders and step functions.
 *
 * Kept out of the public `ProtocolStream` interface via WeakMaps so emitted
 * declarations remain unchanged. Every `decode` hook must return `undefined` on
 * any unrecognized or malformed input so the runtime falls back to the
 * canonical Effect Schema decoder and produces identical validation errors.
 */
export interface FastDecodeResult<Event> {
  readonly value: Event
}

export type FastDecoder<Frame, Event> = (frame: Frame) => FastDecodeResult<Event> | undefined

export type FastStep<Event, State> = (
  state: State,
  event: Event,
) =>
  | readonly [State, ReadonlyArray<StreamEvent>]
  | AIError
  | Effect.Effect<readonly [State, ReadonlyArray<StreamEvent>], AIError>

const decoders = new WeakMap<object, FastDecoder<unknown, unknown>>()
const steps = new WeakMap<object, FastStep<unknown, unknown>>()

export const registerFastDecoder = <Frame, Event>(
  schema: Schema.Codec<Event, Frame>,
  decode: FastDecoder<Frame, Event>,
): void => {
  decoders.set(schema, decode as FastDecoder<unknown, unknown>)
}

export const lookupFastDecoder = <Frame, Event>(
  schema: Schema.Codec<Event, Frame>,
): FastDecoder<Frame, Event> | undefined => decoders.get(schema) as FastDecoder<Frame, Event> | undefined

export const registerFastStep = <Frame, Event, State>(
  stream: ProtocolStream<Frame, Event, State>,
  step: FastStep<Event, State>,
): void => {
  steps.set(stream, step as FastStep<unknown, unknown>)
}

export const lookupFastStep = <Frame, Event, State>(
  stream: ProtocolStream<Frame, Event, State>,
): FastStep<Event, State> | undefined => steps.get(stream) as FastStep<Event, State> | undefined

export const isNonEmpty = <T>(items: ReadonlyArray<T>): items is NonEmptyReadonlyArray<T> => items.length > 0

export const asNonEmpty = <T>(items: ReadonlyArray<T>): NonEmptyReadonlyArray<T> =>
  items as unknown as NonEmptyReadonlyArray<T>

export const isPlainObject = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value)

export const isOptionalString = (value: unknown): value is string | undefined =>
  value === undefined || typeof value === "string"

export const isOptionalNullString = (value: unknown): value is string | null | undefined =>
  value === undefined || value === null || typeof value === "string"

export const isOptionalNumber = (value: unknown): value is number | undefined =>
  value === undefined || typeof value === "number"

export const isOptionalNullNumber = (value: unknown): value is number | null | undefined =>
  value === undefined || value === null || typeof value === "number"

export const isOptionalNullBoolean = (value: unknown): value is boolean | null | undefined =>
  value === undefined || value === null || typeof value === "boolean"

/**
 * Parse a JSON string expecting a plain JSON object. Returns `undefined` on
 * syntax error or non-object JSON so callers can fall back to Effect Schema.
 */
export const parseJsonObject = (input: unknown): Record<string, unknown> | undefined => {
  if (typeof input !== "string") return undefined
  let parsed: unknown
  try {
    parsed = JSON.parse(input)
  } catch {
    return undefined
  }
  return isPlainObject(parsed) ? parsed : undefined
}

const timedStreams = new WeakMap<
  HttpClientResponse.HttpClientResponse,
  Stream.Stream<Uint8Array, HttpClientError.HttpClientError>
>()

export const registerTimedStream = (
  response: HttpClientResponse.HttpClientResponse,
  stream: Stream.Stream<Uint8Array, HttpClientError.HttpClientError>,
): void => {
  timedStreams.set(response, stream)
}

export const lookupTimedStream = (
  response: HttpClientResponse.HttpClientResponse,
): Stream.Stream<Uint8Array, HttpClientError.HttpClientError> | undefined => timedStreams.get(response)

export const concatBytes = (chunks: ReadonlyArray<Uint8Array>): Uint8Array => {
  if (chunks.length === 0) return new Uint8Array(0)
  if (chunks.length === 1) return chunks[0]!
  let total = 0
  for (let i = 0; i < chunks.length; i++) total += chunks[i]!.byteLength
  const out = new Uint8Array(total)
  let offset = 0
  for (let i = 0; i < chunks.length; i++) {
    out.set(chunks[i]!, offset)
    offset += chunks[i]!.byteLength
  }
  return out
}

export const rawResponseText = (
  response: HttpClientResponse.HttpClientResponse,
): Effect.Effect<string, HttpClientError.HttpClientError> => {
  const stream = timedStreams.get(response)
  if (stream === undefined) return response.text
  return Stream.runCollect(stream).pipe(Effect.map((chunks) => new TextDecoder().decode(concatBytes(chunks))))
}
