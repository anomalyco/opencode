import type { Effect, Stream } from "effect"
import type { HttpMiddleware, Media } from "../src/index.js"
import type { RequestExecutor } from "../src/route/executor.js"

// The Promise entry's `Media` takes fetch-typed download middleware and has no Effect-returning functions, and
// `Media.Asset` is plain data: both APIs read assets with `ai.media.bytes(asset)` and friends.

type Equal<A, B> = [A, B] extends [B, A] ? true : false
type Assert<T extends Record<string, true>> = T

type Functions = {
  [K in keyof typeof Media]: (typeof Media)[K] extends (...args: never) => unknown ? K : never
}[keyof typeof Media]
type AssetMethods = {
  [K in keyof Media.Asset]-?: Media.Asset[K] extends (...args: never) => unknown ? K : never
}[keyof Media.Asset]
type Returns<F> = F extends (...args: never) => infer R ? R : never
type Effectful = Effect.Effect<unknown, unknown, unknown> | Stream.Stream<unknown, unknown, unknown>

type Middleware<F> = F extends (...args: infer P) => unknown
  ? { [I in keyof P]: NonNullable<P[I]> extends { readonly middleware?: infer M } ? M : never }[number]
  : never

export type Checks = [
  Assert<{ returns: Equal<Extract<Returns<(typeof Media)[Functions]>, Effectful>, never> }>,
  Assert<{ asset: Equal<Extract<Returns<Media.Asset[AssetMethods]>, Effectful>, never> }>,
  Assert<{ options: Equal<Media.AssetOptions["middleware"], HttpMiddleware | undefined> }>,
  Assert<{ parameters: Equal<Extract<Middleware<(typeof Media)[Functions]>, RequestExecutor.HttpMiddleware>, never> }>,
]
