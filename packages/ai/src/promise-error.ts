import { AIError, type AIErrorReason } from "./schema/errors.js"

// Effect's `Schema.TaggedError` mixes `YieldableError` (symbol keys, `~effect/*` markers, `pipe`, `toJSON`,
// `toString`) and a `_tag` declaration from `effect/Schema` onto every error class. Strip those members and re-bind
// `_tag` locally so the Promise entry derives its error and reason shapes directly from `./schema/errors.js` without
// leaking Effect types.
type EffectErrorKey = "_tag" | "pipe" | "toJSON" | "toString" | keyof Error

type PlainFields<T> = {
  readonly [K in keyof T as K extends string ? (K extends EffectErrorKey | `~${string}` ? never : K) : never]: T[K]
}

type PlainError<T extends { readonly _tag: string }> = Error & {
  readonly _tag: T["_tag"]
} & PlainFields<T>

type PlainReason<R extends { readonly _tag: string }> = R extends unknown ? PlainError<R> : never

type ReasonTag = AIErrorReason["_tag"]

type ReasonByTag<Tag extends ReasonTag> = Extract<AIErrorReason, { readonly _tag: Tag }>

type ReasonInput<Tag extends ReasonTag> = {
  readonly [K in keyof ConstructorParameters<(typeof AIError)[Tag]>[0] as K extends "_tag"
    ? never
    : K]: ConstructorParameters<(typeof AIError)[Tag]>[0][K]
}

type ReasonConstructor<Tag extends ReasonTag> = new (input: ReasonInput<Tag>) => PlainReason<ReasonByTag<Tag>>

export type PromiseAIErrorReason = PlainReason<AIErrorReason>

/**
 * Every failure. `reason` says what went wrong as plain data: narrow on `reason._tag` to read the fields that kind of
 * failure carries. The reason classes are `AIError.RateLimit`, `AIError.ContextOverflow` and so on.
 */
export interface PromiseAIError extends Omit<PlainError<AIError>, "reason" | "cause"> {
  readonly reason: PromiseAIErrorReason
  readonly cause: PromiseAIErrorReason
}

type AIErrorInput = {
  readonly [K in keyof ConstructorParameters<typeof AIError>[0] as K extends "_tag" | "reason"
    ? never
    : K]: ConstructorParameters<typeof AIError>[0][K]
} & {
  readonly reason: PromiseAIErrorReason
}

export type PromiseAIErrorConstructor = {
  new (input: AIErrorInput): PromiseAIError
  readonly prototype: PromiseAIError
} & {
  readonly [K in ReasonTag]: ReasonConstructor<K>
}

// Same runtime class as `@opencode/ai/effect`'s `AIError` so `instanceof AIError` works across both entry points,
// typed without Effect's `YieldableError` or `Schema` statics on the Promise surface.
export const PromiseAIError: PromiseAIErrorConstructor = AIError as unknown as PromiseAIErrorConstructor

export declare namespace PromiseAIError {
  export type RateLimit = PlainReason<AIError.RateLimit>
  export type QuotaExceeded = PlainReason<AIError.QuotaExceeded>
  export type ContextOverflow = PlainReason<AIError.ContextOverflow>
  export type PayloadTooLarge = PlainReason<AIError.PayloadTooLarge>
  export type MediaLimit = PlainReason<AIError.MediaLimit>
  export type InvalidReasoning = PlainReason<AIError.InvalidReasoning>
  export type InvalidRequest = PlainReason<AIError.InvalidRequest>
  export type Authentication = PlainReason<AIError.Authentication>
  export type ContentFilter = PlainReason<AIError.ContentFilter>
  export type Provider = PlainReason<AIError.Provider>
  export type InvalidOutput = PlainReason<AIError.InvalidOutput>
  export type Timeout = PlainReason<AIError.Timeout>
  export type Network = PlainReason<AIError.Network>
  export type Unsupported = PlainReason<AIError.Unsupported>
  export type ProviderConfiguration = PlainReason<AIError.ProviderConfiguration>
  export type Incomplete = PlainReason<AIError.Incomplete>
  export type StructuredOutput = PlainReason<AIError.StructuredOutput>
  export type JobIncomplete = PlainReason<AIError.JobIncomplete>
}
