import type { Effect, Stream } from "effect"
import type { FetchMiddleware, Media } from "../src/index.js"
import type { HttpMiddleware } from "../src/route/executor-service.js"

// The Promise entry's `Media` takes fetch-typed download middleware and has no Effect-returning functions. `Media.Asset`
// is the shared class, so its read methods stay Effect-typed; Promise callers read assets with `ai.bytes(asset)` and
// friends.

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
]
