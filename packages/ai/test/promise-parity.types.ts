import type { Effect, Stream } from "effect"
import type * as PromiseModule from "../src/index.js"
import type { Client, Poll, PromiseRequest, RunOptions } from "../src/index.js"
import type * as EffectModule from "../src/effect.js"
import type { ai } from "../src/effect.js"

// The Promise `ai` mirrors the Effect `ai`: same namespaces, methods, arguments and results. The only allowed differences
// are `RunOptions` (`signal`, `middleware`) in place of the Effect-typed `http` middleware, no `continuation`, polling and request `http` time
// limits and `webSocket` session times in milliseconds instead of `Duration`, Promise for Effect and AsyncIterable for Stream (in results and arguments).

type Equal<A, B> = [A, B] extends [B, A] ? true : false
type Assert<T extends Record<string, true>> = T

type PromiseAI = Omit<Client, "dispose">
type EffectAI = typeof ai
// Effect values with no Promise counterpart: Promise tools throw instead of failing with `ToolFailure`, and `ai.loop`
// runs their tools itself.
type EffectOnly = "ToolFailure" | "ToolRuntime"
type Namespaces = "image" | "decision" | "embedding" | "video" | "speech" | "transcription"

type Signatures<F> = F extends {
  (...args: infer A1): infer R1
  (...args: infer A2): infer R2
  (...args: infer A3): infer R3
}
  ? [A1, R1] | [A2, R2] | [A3, R3]
  : F extends { (...args: infer A1): infer R1; (...args: infer A2): infer R2 }
    ? [A1, R1] | [A2, R2]
    : F extends (...args: infer A) => infer R
      ? [A, R]
      : never

type Positional<P> = P extends readonly [infer A, ...infer Rest]
  ? [Iterated<WithoutRunOptions<A>>, ...Positional<Rest>]
  : []
// The Promise side takes and builds requests with `http` time limits in milliseconds.
type Milliseconds<T> = T extends { readonly http?: unknown } ? PromiseRequest<T> : T
type MillisecondArgs<P> = { readonly [K in keyof P]: Milliseconds<P[K]> }
type Iterated<T> = T extends Stream.Stream<infer A, infer _E, infer _R> ? AsyncIterable<A> : T
// Paired with its keys: an options bag of optional fields is otherwise assignable to `{}` and back.
type Options<P> = P extends readonly [unknown, ...infer Rest]
  ? Options<Rest>
  : P extends readonly [(infer O)?]
    ? Keyed<WithoutRunOptions<Polled<NonNullable<O>>>>
    : Keyed<{}>
type Keyed<T> = [keyof T, T]
// The Promise side swaps the Effect-typed `http` middleware for `RunOptions.middleware`, drops the Effect-typed
// `continuation`, and takes `webSocket` times in milliseconds (`test/durations.types.ts` checks them).
type WithoutRunOptions<T> = T extends object ? Omit<T, keyof RunOptions | "http" | "webSocket" | "continuation"> : T
// The Promise side polls in milliseconds.
type Polled<T> = "poll" extends keyof T ? Omit<T, "poll"> & { readonly poll?: Poll } : T

type Promised<R> =
  R extends Effect.Effect<infer A, infer _E, infer _R>
    ? Promise<A>
    : R extends Stream.Stream<infer A, infer _E, infer _R>
      ? AsyncIterable<A>
      : R

type EffectShape<F> =
  Signatures<F> extends infer S
    ? S extends [infer A, infer R]
      ? [Positional<MillisecondArgs<A>>, Options<A>, Milliseconds<Promised<R>>]
      : never
    : never
type PromiseShape<F> =
  Signatures<F> extends infer S ? (S extends [infer A, infer R] ? [Positional<A>, Options<A>, R] : never) : never

export type Drift<Promise, Effect> = {
  readonly [K in keyof Promise | keyof Effect]: K extends keyof Promise
    ? K extends keyof Effect
      ? Equal<PromiseShape<Promise[K]>, EffectShape<Effect[K]>>
      : "missing in Effect"
    : "missing in Promise"
}

type Same<A, B> = [Exclude<A, B> | Exclude<B, A>] extends [never]
  ? true
  : { readonly drift: Exclude<A, B> | Exclude<B, A> }

export type Checks = [
  Assert<{ exports: Same<keyof typeof PromiseModule, Exclude<keyof typeof EffectModule, EffectOnly>> }>,
  Assert<{ media: Same<keyof typeof PromiseModule.Media, keyof typeof EffectModule.Media> }>,
  Assert<{ api: Same<keyof typeof PromiseModule.Api, keyof typeof EffectModule.Api> }>,
  Assert<{ keys: Same<keyof PromiseAI, keyof EffectAI> }>,
  Assert<Drift<Omit<PromiseAI, Namespaces>, Omit<EffectAI, Namespaces>>>,
  Assert<Drift<PromiseAI["image"], EffectAI["image"]>>,
  Assert<Drift<PromiseAI["decision"], EffectAI["decision"]>>,
  Assert<Drift<PromiseAI["embedding"], EffectAI["embedding"]>>,
  Assert<Drift<PromiseAI["video"], EffectAI["video"]>>,
  Assert<Drift<PromiseAI["speech"], EffectAI["speech"]>>,
  Assert<Drift<PromiseAI["transcription"], EffectAI["transcription"]>>,
]
