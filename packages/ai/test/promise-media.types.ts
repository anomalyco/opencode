import type { Effect, Stream } from "effect"
import type { FetchMiddleware, Media } from "../src/index.js"
import type { AIError } from "../src/schema/errors.js"
import type { HttpMiddleware, Service } from "../src/route/executor-service.js"

// The Promise entry's `Media` takes fetch-typed download middleware and has no Effect-returning functions. `Media.Asset`
// is the shared class: its reads are Effects that Promise callers can also await, and `stream()` a Stream they can also
// iterate with `for await`.

type Equal<A, B> = [A, B] extends [B, A] ? true : false
type Assert<T extends Record<string, true>> = T

type Functions = {
  [K in keyof typeof Media]: (typeof Media)[K] extends (...args: never) => unknown ? K : never
}[keyof typeof Media]
type Returns<F> = F extends (...args: never) => infer R ? R : never
type Effectful = Effect.Effect<unknown, unknown, unknown> | Stream.Stream<unknown, unknown, unknown>

type Middleware<F> = F extends (...args: infer P) => unknown
  ? { [I in keyof P]: NonNullable<P[I]> extends { readonly middleware?: infer M } ? M : never }[number]
  : never

export type Checks = [
  Assert<{ effectOnly: Equal<Extract<keyof typeof Media, "file" | "write">, never> }>,
  Assert<{ returns: Equal<Extract<Returns<(typeof Media)[Functions]>, Effectful>, never> }>,
  Assert<{ options: Equal<Media.AssetOptions["middleware"], FetchMiddleware | undefined> }>,
  Assert<{ parameters: Equal<Extract<Middleware<(typeof Media)[Functions]>, HttpMiddleware>, never> }>,
  Assert<{ bytes: Equal<Awaited<ReturnType<Media.Asset["bytes"]>>, Uint8Array> }>,
  Assert<{ base64: Equal<Awaited<ReturnType<Media.Asset["base64"]>>, string> }>,
  Assert<{ dataUrl: Equal<Awaited<ReturnType<Media.Asset["dataUrl"]>>, string> }>,
  Assert<{ materialize: Equal<Awaited<ReturnType<Media.Asset["materialize"]>>, Media.Asset> }>,
  Assert<{ stream: ReturnType<Media.Asset["stream"]> extends AsyncIterable<Uint8Array> ? true : false }>,
  Assert<{
    effect: ReturnType<Media.Asset["bytes"]> extends Effect.Effect<Uint8Array, AIError, Service> ? true : false
  }>,
]
