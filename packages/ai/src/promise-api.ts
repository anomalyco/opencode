export * as Api from "./promise-api.js"

import { Effect, Stream } from "effect"
import { CustomApi } from "./custom-api.js"
import type { LLMRequest, StreamEvent } from "./schema/index.js"

// `Api` for the Promise API: `stream` is an async iterable of events. Built-in wire APIs come from `@opencode/ai/apis`.

export type { Context, Fetch } from "./custom-api.js"

/**
 * Turns a normalized request into events; the last one must be a `finish` event. It may throw anything; what it throws
 * is classified like an Effect `StreamFunction`'s failure.
 */
export type StreamFunction = (request: LLMRequest, context: CustomApi.Context) => AsyncIterable<StreamEvent>

/** `Api.make` with `stream` as an async generator. */
export const make = <const Name extends string>(input: {
  readonly name: Name
  readonly kind: "language"
  readonly stream: StreamFunction
  readonly fetch?: typeof globalThis.fetch
}) =>
  CustomApi.make({
    ...input,
    stream: (request, context) =>
      Stream.unwrap(
        Effect.try({
          try: () => Stream.fromAsyncIterable(input.stream(request, context), (error) => error),
          catch: (error) => error,
        }),
      ),
  })
