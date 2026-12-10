import { Schema } from "effect"
import { NonNegativeInt } from "@opencode/schema"
import { Tool } from "@opencode/schema/tool"
import { ProviderID, RouteID } from "./ids.js"
import type { TextResponse } from "./events.js"
import { awsErrorType, providerCodes } from "../utils/provider-codes.js"

export const ProviderFailureClassification = Schema.Literals([
  "context-overflow",
  "payload-too-large",
  "media-limit",
  "invalid-reasoning",
])
export type ProviderFailureClassification = typeof ProviderFailureClassification.Type

export class HttpContext extends Schema.Class<HttpContext>("AI.HttpContext")({
  url: Schema.String,
  status: Schema.Int.check(Schema.isBetween({ minimum: 100, maximum: 599 })),
  headers: Schema.Record(Schema.String, Schema.String),
}) {}

export class HttpRateLimitDetails extends Schema.Class<HttpRateLimitDetails>("AI.HttpRateLimitDetails")({
  retryAfterMs: Schema.optional(NonNegativeInt),
  limit: Schema.optional(Schema.Record(Schema.String, Schema.String)),
  remaining: Schema.optional(Schema.Record(Schema.String, Schema.String)),
  reset: Schema.optional(Schema.Record(Schema.String, Schema.String)),
}) {}

const ReasonFields = {
  message: Schema.String,
  // Preserve the complete original response or triggering event before decoding narrows it.
  body: Schema.optional(Schema.String),
  http: Schema.optional(HttpContext),
  cause: Schema.optional(Schema.Defect({ includeStack: true })),
}

export class InvalidRequestError extends Schema.TaggedError<InvalidRequestError>("AI.Error.InvalidRequest")(
  "InvalidRequest",
  {
    ...ReasonFields,
    parameter: Schema.optional(Schema.String),
    classification: Schema.optional(ProviderFailureClassification),
  },
) {}

/**
 * A caller-requested operation the selected route does not implement, such as
 * explicit compaction on a route without a compact endpoint. Detected locally
 * before any network I/O, so unlike transport or provider-output failures it
 * never carries HTTP context from a provider round-trip.
 */
export class UnsupportedOperationError extends Schema.TaggedError<UnsupportedOperationError>(
  "AI.Error.UnsupportedOperation",
)("UnsupportedOperation", {
  ...ReasonFields,
  operation: Schema.String,
  provider: Schema.optional(ProviderID),
  route: Schema.optional(RouteID),
}) {}

/**
 * Provider settings that are missing, conflicting, or unsupported, such as
 * Azure without `resourceName` or `baseURL`. Thrown synchronously while a
 * provider facade or package entrypoint configures a model, before any
 * request exists, so it is not an `AIError` reason.
 */
export class ProviderConfigurationError extends Schema.TaggedError<ProviderConfigurationError>(
  "AI.Error.ProviderConfiguration",
)("ProviderConfiguration", {
  provider: ProviderID,
  message: Schema.String,
}) {}

export class AuthenticationError extends Schema.TaggedError<AuthenticationError>("AI.Error.Authentication")(
  "Authentication",
  ReasonFields,
) {}

export class RateLimitError extends Schema.TaggedError<RateLimitError>("AI.Error.RateLimit")("RateLimit", {
  ...ReasonFields,
  retryAfterMs: Schema.optional(NonNegativeInt),
  rateLimit: Schema.optional(HttpRateLimitDetails),
}) {}

export class QuotaExceededError extends Schema.TaggedError<QuotaExceededError>("AI.Error.QuotaExceeded")(
  "QuotaExceeded",
  {
    ...ReasonFields,
    retryAfterMs: Schema.optional(NonNegativeInt),
  },
) {}

export class ContentPolicyError extends Schema.TaggedError<ContentPolicyError>("AI.Error.ContentPolicy")(
  "ContentPolicy",
  ReasonFields,
) {}

export class ProviderInternalError extends Schema.TaggedError<ProviderInternalError>("AI.Error.ProviderInternal")(
  "ProviderInternal",
  {
    ...ReasonFields,
    retryAfterMs: Schema.optional(NonNegativeInt),
  },
) {}

export const TransportType = Schema.Literals(["http", "websocket"])
export type TransportType = typeof TransportType.Type

export const TransportOperation = Schema.Literals(["request", "read", "write"])
export type TransportOperation = typeof TransportOperation.Type

export class TransportError extends Schema.TaggedError<TransportError>("AI.Error.Transport")("Transport", {
  ...ReasonFields,
  transport: TransportType,
  operation: TransportOperation,
  code: Schema.optional(Schema.String),
  url: Schema.optional(Schema.String),
  phase: Schema.optional(
    Schema.Literals(["prepare", "queue", "connect", "send", "receive", "decode", "complete", "fallback", "close"]),
  ),
  delivery: Schema.optional(Schema.Literals(["not-sent", "rejected", "ambiguous", "accepted"])),
  recovery: Schema.optional(
    Schema.Literals(["retry-connect", "retry-full", "rotate-and-retry-full", "fallback-http", "fail"]),
  ),
  /** Which HTTP limit elapsed, when `code` is `"Timeout"`: response headers, the next body chunk or the whole request. */
  timeout: Schema.optional(Schema.Literals(["headers", "chunk", "total"])),
}) {}

export class InvalidProviderOutputError extends Schema.TaggedError<InvalidProviderOutputError>(
  "AI.Error.InvalidProviderOutput",
)("InvalidProviderOutput", {
  ...ReasonFields,
  classification: Schema.optional(Schema.Literals(["incomplete-stream"])),
  route: Schema.optional(Schema.String),
}) {}

export class UnknownProviderError extends Schema.TaggedError<UnknownProviderError>("AI.Error.UnknownProvider")(
  "UnknownProvider",
  ReasonFields,
) {}

/** A caller-supplied deadline elapsed: `generate` polled a job past its `Poll.timeout`. */
export class TimeoutError extends Schema.TaggedError<TimeoutError>("AI.Error.Timeout")("Timeout", {
  ...ReasonFields,
  timeoutMs: Schema.optional(NonNegativeInt),
}) {}

/**
 * The model stopped before finishing its answer, at its output limit or a content filter. `ai.text` fails with it,
 * since its plain string cannot carry `finish.reason`, and so do Google speech and transcription at their output
 * limit. `partial` is the text that arrived (empty for audio); `raw` and `detail` are the provider's finish reason
 * and explanation.
 */
export class AnswerCutOffError extends Schema.TaggedError<AnswerCutOffError>("AI.Error.AnswerCutOff")("AnswerCutOff", {
  ...ReasonFields,
  stop: Schema.Literals(["output-limit", "content-filter"]),
  partial: Schema.String,
  raw: Schema.optional(Schema.String),
  detail: Schema.optional(Schema.String),
  maxTokens: Schema.optional(Schema.Number),
}) {}

/** `result()` read a queued job that is still running, or was cancelled or expired, so it has no output. */
export class JobIncompleteError extends Schema.TaggedError<JobIncompleteError>("AI.Error.JobIncomplete")(
  "JobIncomplete",
  {
    ...ReasonFields,
    state: Schema.Literals(["running", "cancelled", "expired"]),
    jobId: Schema.String,
  },
) {}

export const AIErrorReason = Schema.Union([
  InvalidRequestError,
  UnsupportedOperationError,
  AuthenticationError,
  RateLimitError,
  QuotaExceededError,
  ContentPolicyError,
  ProviderInternalError,
  TransportError,
  InvalidProviderOutputError,
  UnknownProviderError,
  TimeoutError,
  AnswerCutOffError,
  JobIncompleteError,
]).pipe(Schema.toTaggedUnion("_tag"))
export type AIErrorReason = Schema.Schema.Type<typeof AIErrorReason>

/** Fields of a failure the provider reported, in a failed response or a mid-stream error event. */
interface ProviderReport {
  /** HTTP status of the failed response; absent for an error reported mid-stream. */
  readonly status?: number
  /** The provider's error code from the response body or `x-amzn-errortype`, such as `"model_not_found"`. */
  readonly code?: string
}

/** What `ai.text` received before the model stopped early. */
interface CutOff {
  /** The text that arrived before the model stopped. */
  readonly partial: string
  /** The provider's finish reason, such as `"max_tokens"`. */
  readonly raw?: string
  /** The provider's explanation, such as why a content filter stopped the answer. */
  readonly detail?: string
}

interface RetryAfter {
  /** Delay the provider asked for before retrying, from `retry-after` style headers. */
  readonly retryAfterMs?: number
}

/**
 * What went wrong, as plain data. Narrow on `kind` to read the fields that kind of failure carries:
 *
 * - `rate-limit`: throttled; send again later. `quota-exceeded`: out of credits or plan limits; waiting rarely helps.
 * - `context-overflow`: the request is longer than the model's context window. `payload-too-large`: the request
 *   body is over the provider's size limit. `media-limit`: the request contains more images, PDFs, audio or video
 *   attachments than the provider allows.
 * - `invalid-reasoning`: the provider rejected reasoning state sent back to it, such as a thinking signature.
 * - `invalid-request`: the provider rejected the request as sent, such as an unknown model or a bad parameter.
 * - `auth`: missing, invalid or unauthorized credentials. `content-filter`: blocked by the provider's content policy;
 *   from `ai.text`, a filter stopped the answer partway and `partial` holds what arrived.
 * - `output-limit`: `ai.text`'s answer hit the output token limit before finishing; `partial` holds what arrived.
 * - `provider`: the provider failed: a server error, an overload, a stream that ended early or an unrecognized error.
 *   Sending again may work.
 * - `invalid-output`: the provider answered with output that doesn't decode; sending again won't fix it.
 * - `timeout`: a deadline elapsed; `scope` says which: the HTTP limit for response `headers`, the next body
 *   `chunk` or the `total` request, or a job's `poll` deadline. `network`: the connection failed.
 * - `unsupported`: the model's route does not implement the operation; detected before any request.
 * - `job-incomplete`: `result()` read a queued job that is still `running`, or was `cancelled` or `expired`.
 */
export type AIErrorDetails =
  | ({ readonly kind: "rate-limit" } & ProviderReport & RetryAfter)
  | ({ readonly kind: "quota-exceeded" } & ProviderReport & RetryAfter)
  | ({ readonly kind: "context-overflow" } & ProviderReport)
  | ({ readonly kind: "payload-too-large" } & ProviderReport)
  | ({ readonly kind: "media-limit" } & ProviderReport)
  | ({ readonly kind: "invalid-reasoning" } & ProviderReport)
  | ({ readonly kind: "invalid-request"; readonly parameter?: string } & ProviderReport)
  | ({ readonly kind: "auth" } & ProviderReport)
  | ({ readonly kind: "content-filter" } & ProviderReport & Partial<CutOff>)
  | ({ readonly kind: "output-limit"; readonly maxTokens?: number } & CutOff)
  | ({ readonly kind: "provider" } & ProviderReport & RetryAfter)
  | ({ readonly kind: "invalid-output"; readonly route?: string } & ProviderReport)
  | {
      readonly kind: "timeout"
      /** Absent when the transport timed out on its own rather than at one of the executor's limits. */
      readonly scope?: TimeoutScope
      readonly timeoutMs?: number
    }
  | {
      readonly kind: "network"
      /** The system or WebSocket error code, such as `"ECONNRESET"`. */
      readonly code?: string
    }
  | { readonly kind: "unsupported"; readonly operation: string }
  | ({ readonly kind: "job-incomplete" } & Pick<JobIncompleteError, "state" | "jobId">)

export type AIErrorKind = AIErrorDetails["kind"]

export type TimeoutScope = "headers" | "chunk" | "total" | "poll"

export class AIError extends Schema.TaggedError<AIError>()("AI.Error", {
  reason: AIErrorReason,
}) {
  override readonly cause = this.reason
  /**
   * The response that arrived before `generate` (including its `schema` decode) or a `loop` step failed; an
   * unfinished one reports `finish.reason: "error"`. Not in the schema, so encoding omits it.
   */
  readonly partial?: TextResponse

  constructor(props: Pick<AIError, "reason" | "partial">) {
    super({ reason: props.reason })
    this.partial = props.partial
  }

  override get message(): string {
    return this.reason.message
  }

  /** HTTP status of the failed response, when the failure came from one. */
  get status(): number | undefined {
    return this.reason.http?.status
  }

  /** The provider's error code from the response body or `x-amzn-errortype`, or the transport's system error code. */
  get code(): string | undefined {
    if (this.reason._tag === "Transport" && this.reason.code !== undefined) return this.reason.code
    return [
      ...(this.reason.body === undefined ? [] : providerCodes(this.reason.body)),
      ...awsErrorType(this.reason.http?.headers["x-amzn-errortype"]),
    ][0]
  }

  /** Delay the provider asked for before retrying, from `retry-after` style headers. */
  get retryAfterMs(): number | undefined {
    if (this.reason._tag === "RateLimit") return this.reason.retryAfterMs ?? this.reason.rateLimit?.retryAfterMs
    if (this.reason._tag === "QuotaExceeded" || this.reason._tag === "ProviderInternal") return this.reason.retryAfterMs
    return undefined
  }

  /**
   * The provider's `x-should-retry` answer for a failed response. A successful response's header was sent before the
   * failure happened, such as a connection dropped while the body streams, so it says nothing about it.
   */
  get retryHint(): boolean | undefined {
    const http = this.reason.http
    if (http === undefined || http.status < 400) return undefined
    const header = http.headers["x-should-retry"]
    if (header === "true") return true
    if (header === "false") return false
    return undefined
  }

  /** What went wrong, as plain data discriminated by `kind`. Read from `reason`, which keeps every detail. */
  get details(): AIErrorDetails {
    const reason = this.reason
    const report = { status: this.status, code: this.code }
    switch (reason._tag) {
      case "RateLimit":
        return { kind: "rate-limit", ...report, retryAfterMs: this.retryAfterMs }
      case "QuotaExceeded":
        return { kind: "quota-exceeded", ...report, retryAfterMs: this.retryAfterMs }
      case "InvalidRequest":
        if (reason.classification === "context-overflow") return { kind: "context-overflow", ...report }
        if (reason.classification === "payload-too-large") return { kind: "payload-too-large", ...report }
        if (reason.classification === "media-limit") return { kind: "media-limit", ...report }
        if (reason.classification === "invalid-reasoning") return { kind: "invalid-reasoning", ...report }
        return { kind: "invalid-request", ...report, parameter: reason.parameter }
      case "Authentication":
        return { kind: "auth", ...report }
      case "ContentPolicy":
        return { kind: "content-filter", ...report }
      case "ProviderInternal":
        return { kind: "provider", ...report, retryAfterMs: this.retryAfterMs }
      // A stream that ended early may finish when sent again; output that doesn't decode won't.
      case "InvalidProviderOutput":
        if (reason.classification === "incomplete-stream") return { kind: "provider", ...report }
        return { kind: "invalid-output", ...report, route: reason.route }
      case "UnknownProvider":
        return { kind: "provider", ...report }
      case "Timeout":
        return { kind: "timeout", scope: "poll", timeoutMs: reason.timeoutMs }
      // The executor reports its request and response deadlines as a transport failure with code `Timeout`.
      case "Transport":
        if (reason.code === "Timeout")
          return reason.timeout === undefined ? { kind: "timeout" } : { kind: "timeout", scope: reason.timeout }
        return { kind: "network", code: this.code }
      case "UnsupportedOperation":
        return { kind: "unsupported", operation: reason.operation }
      case "AnswerCutOff": {
        const cutOff = { partial: reason.partial, raw: reason.raw, detail: reason.detail }
        if (reason.stop === "output-limit") return { kind: "output-limit", ...cutOff, maxTokens: reason.maxTokens }
        return { kind: "content-filter", ...report, ...cutOff }
      }
      case "JobIncomplete":
        return { kind: "job-incomplete", state: reason.state, jobId: reason.jobId }
      default: {
        const exhaustive: never = reason
        return exhaustive
      }
    }
  }

  /** Whether the request is longer than the model's context window. */
  get isContextOverflow(): boolean {
    return this.reason._tag === "InvalidRequest" && this.reason.classification === "context-overflow"
  }

  /**
   * Whether a failed call may succeed when sent again: rate limits, provider-side failures, transport failures that did
   * not deliver an accepted write, and unrecognized failures. Callers decide which calls are safe to repeat.
   */
  get isRetryable(): boolean {
    if (this.retryHint !== undefined) return this.retryHint
    switch (this.reason._tag) {
      case "RateLimit":
      case "ProviderInternal":
        return true
      // A WebSocket acknowledgment marks delivery accepted before model output may exist.
      // Read failures can still recover; the caller chooses retry versus continuation from durable output.
      case "Transport":
        return (
          this.reason.delivery !== "rejected" &&
          (this.reason.delivery !== "accepted" || this.reason.operation === "read")
        )
      case "InvalidProviderOutput":
        return this.reason.classification === "incomplete-stream"
      // Unrecognized failures retry: classification records affirmative
      // deterministic evidence, and transient failures are exactly the ones
      // that arrive in shapes no classifier anticipates.
      case "UnknownProvider":
        return true
      case "Authentication":
      case "QuotaExceeded":
      case "ContentPolicy":
      case "InvalidRequest":
      case "UnsupportedOperation":
      case "Timeout":
      case "AnswerCutOff":
      case "JobIncomplete":
        return false
      default: {
        const exhaustive: never = this.reason
        return exhaustive
      }
    }
  }
}

/** Whether `error` is an `AIError` that may succeed when sent again; see `AIError.isRetryable`. */
export const isRetryable = (error: unknown): boolean => error instanceof AIError && error.isRetryable

/** Whether `error` is an `AIError` for a request longer than the model's context window. */
export const isContextOverflow = (error: unknown): boolean => error instanceof AIError && error.isContextOverflow

/** Return `error` with `partial` attached, or unchanged when there is no partial output. */
export const withPartial = (error: AIError, partial: TextResponse | undefined) =>
  partial === undefined ? error : new AIError({ reason: error.reason, partial })

/**
 * Failure type for tool execute handlers. Handlers must map their internal
 * errors to this shape; the runtime catches `ToolFailure`s and surfaces them
 * as a `tool-result` of `type: "error"` so the model can self-correct.
 *
 * Anything thrown or yielded by a handler that is not a `ToolFailure` is
 * treated as a defect and fails the stream.
 */
export class ToolFailure extends Tool.Error {}
