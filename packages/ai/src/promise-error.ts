import {
  AIError,
  type HttpContext,
  type HttpRateLimitDetails,
  type TimeoutScope,
  type TransportOperation,
  type TransportType,
} from "./schema/errors.js"
import type { FinishDetails, PartialResponse } from "./schema/finish.js"
import type { ProviderID, RouteID } from "./schema/ids.js"

interface ReasonFields {
  readonly message: string
  readonly body?: string | undefined
  readonly http?: HttpContext | undefined
  readonly cause?: unknown
}

interface ProviderReportFields extends ReasonFields {
  readonly code?: string | undefined
}

interface ReasonBase extends Error {
  readonly message: string
  readonly body?: string | undefined
  readonly http?: HttpContext | undefined
  readonly cause?: unknown
  readonly isRetryable: boolean
}

type ReasonConstructor<Input, Instance> = new (input: Input) => Instance

export interface RateLimitReason extends ReasonBase, ProviderReportFields {
  readonly _tag: "RateLimit"
  readonly retryAfterMs?: number | undefined
  readonly rateLimit?: HttpRateLimitDetails | undefined
}

export interface QuotaExceededReason extends ReasonBase, ProviderReportFields {
  readonly _tag: "QuotaExceeded"
  readonly retryAfterMs?: number | undefined
}

export interface ContextOverflowReason extends ReasonBase, ProviderReportFields {
  readonly _tag: "ContextOverflow"
}

export interface PayloadTooLargeReason extends ReasonBase, ProviderReportFields {
  readonly _tag: "PayloadTooLarge"
}

export interface MediaLimitReason extends ReasonBase, ProviderReportFields {
  readonly _tag: "MediaLimit"
}

export interface InvalidReasoningReason extends ReasonBase, ProviderReportFields {
  readonly _tag: "InvalidReasoning"
}

export interface InvalidRequestReason extends ReasonBase, ProviderReportFields {
  readonly _tag: "InvalidRequest"
  readonly parameter?: string | undefined
}

export interface AuthenticationReason extends ReasonBase, ProviderReportFields {
  readonly _tag: "Authentication"
}

export interface ContentFilterReason extends ReasonBase, ProviderReportFields {
  readonly _tag: "ContentFilter"
}

export interface ProviderReason extends ReasonBase, ProviderReportFields {
  readonly _tag: "Provider"
  readonly problem: "internal" | "incomplete-stream" | "unknown"
  readonly retryAfterMs?: number | undefined
}

export interface InvalidOutputReason extends ReasonBase, ProviderReportFields {
  readonly _tag: "InvalidOutput"
  readonly route?: string | undefined
}

export interface TimeoutReason extends ReasonBase, ReasonFields {
  readonly _tag: "Timeout"
  readonly scope?: TimeoutScope | undefined
  readonly timeoutMs?: number | undefined
  readonly operation?: TransportOperation | undefined
  readonly url?: string | undefined
}

export interface NetworkReason extends ReasonBase, ReasonFields {
  readonly _tag: "Network"
  readonly code?: string | undefined
  readonly transport: TransportType
  readonly operation: TransportOperation
  readonly url?: string | undefined
  readonly phase?:
    | "prepare"
    | "queue"
    | "connect"
    | "send"
    | "receive"
    | "decode"
    | "complete"
    | "fallback"
    | "close"
    | undefined
  readonly delivery?: "not-sent" | "rejected" | "ambiguous" | "accepted" | undefined
  readonly recovery?: "retry-connect" | "retry-full" | "rotate-and-retry-full" | "fallback-http" | "fail" | undefined
}

export interface UnsupportedReason extends ReasonBase, ReasonFields {
  readonly _tag: "Unsupported"
  readonly operation: string
  readonly provider?: ProviderID | undefined
  readonly route?: RouteID | undefined
}

export interface ProviderConfigurationReason extends ReasonBase, ReasonFields {
  readonly _tag: "ProviderConfiguration"
  readonly provider: ProviderID
}

export interface IncompleteReason extends ReasonBase, ReasonFields {
  readonly _tag: "Incomplete"
  readonly finish: FinishDetails
}

export interface StructuredOutputReason extends ReasonBase, ReasonFields {
  readonly _tag: "StructuredOutput"
  readonly problem: "missing" | "decode"
}

export interface JobIncompleteReason extends ReasonBase, ReasonFields {
  readonly _tag: "JobIncomplete"
  readonly state: "running" | "cancelled" | "expired"
  readonly jobId: string
}

export type PromiseAIErrorReason =
  | RateLimitReason
  | QuotaExceededReason
  | ContextOverflowReason
  | PayloadTooLargeReason
  | MediaLimitReason
  | InvalidReasoningReason
  | InvalidRequestReason
  | AuthenticationReason
  | ContentFilterReason
  | ProviderReason
  | InvalidOutputReason
  | TimeoutReason
  | NetworkReason
  | UnsupportedReason
  | ProviderConfigurationReason
  | IncompleteReason
  | StructuredOutputReason
  | JobIncompleteReason

/**
 * Every failure. `reason` says what went wrong as plain data: narrow on `reason._tag` to read the fields that kind of
 * failure carries. The reason classes are `AIError.RateLimit`, `AIError.ContextOverflow` and so on.
 */
export interface PromiseAIError extends Error {
  readonly _tag: "AI.Error"
  readonly reason: PromiseAIErrorReason
  /** What arrived before the call failed; see `PartialResponse`. */
  readonly partial?: PartialResponse | undefined
  readonly cause: PromiseAIErrorReason
  readonly message: string
  /** HTTP status of the failed response, when the failure came from one. */
  readonly status: number | undefined
  /** The provider's error code, or the connection's system error code. */
  readonly code: string | undefined
  /** Delay the provider asked for before retrying, from `retry-after` style headers. */
  readonly retryAfterMs: number | undefined
  /**
   * Whether a failed call may succeed when sent again: rate limits, provider-side failures, timeouts and connection
   * failures that did not deliver an accepted write. Callers decide which calls are safe to repeat.
   */
  readonly isRetryable: boolean
}

export interface PromiseAIErrorConstructor {
  new (input: { readonly reason: PromiseAIErrorReason; readonly partial?: PartialResponse | undefined }): PromiseAIError
  readonly prototype: PromiseAIError
  readonly RateLimit: ReasonConstructor<
    ProviderReportFields & {
      readonly retryAfterMs?: number | undefined
      readonly rateLimit?: HttpRateLimitDetails | undefined
    },
    RateLimitReason
  >
  readonly QuotaExceeded: ReasonConstructor<
    ProviderReportFields & { readonly retryAfterMs?: number | undefined },
    QuotaExceededReason
  >
  readonly ContextOverflow: ReasonConstructor<ProviderReportFields, ContextOverflowReason>
  readonly PayloadTooLarge: ReasonConstructor<ProviderReportFields, PayloadTooLargeReason>
  readonly MediaLimit: ReasonConstructor<ProviderReportFields, MediaLimitReason>
  readonly InvalidReasoning: ReasonConstructor<ProviderReportFields, InvalidReasoningReason>
  readonly InvalidRequest: ReasonConstructor<
    ProviderReportFields & { readonly parameter?: string | undefined },
    InvalidRequestReason
  >
  readonly Authentication: ReasonConstructor<ProviderReportFields, AuthenticationReason>
  readonly ContentFilter: ReasonConstructor<ProviderReportFields, ContentFilterReason>
  readonly Provider: ReasonConstructor<
    ProviderReportFields & {
      readonly problem: "internal" | "incomplete-stream" | "unknown"
      readonly retryAfterMs?: number | undefined
    },
    ProviderReason
  >
  readonly InvalidOutput: ReasonConstructor<
    ProviderReportFields & { readonly route?: string | undefined },
    InvalidOutputReason
  >
  readonly Timeout: ReasonConstructor<
    ReasonFields & {
      readonly scope?: TimeoutScope | undefined
      readonly timeoutMs?: number | undefined
      readonly operation?: TransportOperation | undefined
      readonly url?: string | undefined
    },
    TimeoutReason
  >
  readonly Network: ReasonConstructor<
    ReasonFields & {
      readonly code?: string | undefined
      readonly transport: TransportType
      readonly operation: TransportOperation
      readonly url?: string | undefined
      readonly phase?: NetworkReason["phase"]
      readonly delivery?: NetworkReason["delivery"]
      readonly recovery?: NetworkReason["recovery"]
    },
    NetworkReason
  >
  readonly Unsupported: ReasonConstructor<
    ReasonFields & {
      readonly operation: string
      readonly provider?: ProviderID | undefined
      readonly route?: RouteID | undefined
    },
    UnsupportedReason
  >
  readonly ProviderConfiguration: ReasonConstructor<
    ReasonFields & { readonly provider: ProviderID },
    ProviderConfigurationReason
  >
  readonly Incomplete: ReasonConstructor<ReasonFields & { readonly finish: FinishDetails }, IncompleteReason>
  readonly StructuredOutput: ReasonConstructor<
    ReasonFields & { readonly problem: "missing" | "decode" },
    StructuredOutputReason
  >
  readonly JobIncomplete: ReasonConstructor<
    ReasonFields & { readonly state: "running" | "cancelled" | "expired"; readonly jobId: string },
    JobIncompleteReason
  >
}

// Same runtime class as `@opencode/ai/effect`'s `AIError` so `instanceof AIError` works across both entry points,
// typed without Effect's `YieldableError` or `Schema` statics on the Promise surface.
export const PromiseAIError: PromiseAIErrorConstructor = AIError as unknown as PromiseAIErrorConstructor

export declare namespace PromiseAIError {
  export type RateLimit = RateLimitReason
  export type QuotaExceeded = QuotaExceededReason
  export type ContextOverflow = ContextOverflowReason
  export type PayloadTooLarge = PayloadTooLargeReason
  export type MediaLimit = MediaLimitReason
  export type InvalidReasoning = InvalidReasoningReason
  export type InvalidRequest = InvalidRequestReason
  export type Authentication = AuthenticationReason
  export type ContentFilter = ContentFilterReason
  export type Provider = ProviderReason
  export type InvalidOutput = InvalidOutputReason
  export type Timeout = TimeoutReason
  export type Network = NetworkReason
  export type Unsupported = UnsupportedReason
  export type ProviderConfiguration = ProviderConfigurationReason
  export type Incomplete = IncompleteReason
  export type StructuredOutput = StructuredOutputReason
  export type JobIncomplete = JobIncompleteReason
}
