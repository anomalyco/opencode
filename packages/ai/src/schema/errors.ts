import { Schema } from "effect"
import { ProviderID, RouteID } from "./ids.js"
import { FinishDetails, PartialResponse } from "./finish.js"
import { reportedCode } from "../utils/provider-codes.js"

const NonNegativeInt = Schema.Int.check(Schema.isGreaterThanOrEqualTo(0))

export class HttpContext extends Schema.Class<HttpContext>("AI.HttpContext")({
  url: Schema.String,
  status: Schema.Int.check(Schema.isBetween({ minimum: 100, maximum: 599 })),
  headers: Schema.Record(Schema.String, Schema.String),
}) {}

export class HttpRateLimitDetails extends Schema.Class<HttpRateLimitDetails>("AI.HttpRateLimitDetails")({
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

// A failure the provider reported, in a failed response or a mid-stream error event.
const ProviderReportFields = {
  ...ReasonFields,
  /** The provider's error code from the response body or `x-amzn-errortype`, such as `"model_not_found"`. */
  code: Schema.optional(Schema.String),
}

/**
 * The provider's `x-should-retry` answer for a failed response. A successful response's header was sent before the
 * failure happened, such as a connection dropped while the body streams, so it says nothing about it.
 */
export const retryHint = (http: HttpContext | undefined) => {
  if (http === undefined || http.status < 400) return undefined
  const header = http.headers["x-should-retry"]
  if (header === "true") return true
  if (header === "false") return false
  return undefined
}

/** Throttled; send again later, after `retryAfterMs` when the provider said. */
export class RateLimit extends Schema.TaggedError<RateLimit>("AI.Error.RateLimit")("RateLimit", {
  ...ProviderReportFields,
  /** Delay the provider asked for before retrying, from `retry-after` style headers. */
  retryAfterMs: Schema.optional(NonNegativeInt),
  rateLimit: Schema.optional(HttpRateLimitDetails),
}) {
  get isRetryable(): boolean {
    return retryHint(this.http) ?? true
  }
}

/** Out of credits or plan limits; waiting rarely helps. */
export class QuotaExceeded extends Schema.TaggedError<QuotaExceeded>("AI.Error.QuotaExceeded")("QuotaExceeded", {
  ...ProviderReportFields,
  retryAfterMs: Schema.optional(NonNegativeInt),
}) {
  get isRetryable(): boolean {
    // OpenCode Console's Go-active refusal is fixed by switching models, so a sampled retry hint must not retry it.
    if (this.body?.includes("FreeLimitGoActiveError")) return false
    return retryHint(this.http) ?? false
  }
}

/** The request is longer than the model's context window. */
export class ContextOverflow extends Schema.TaggedError<ContextOverflow>("AI.Error.ContextOverflow")(
  "ContextOverflow",
  ProviderReportFields,
) {
  get isRetryable(): boolean {
    return retryHint(this.http) ?? false
  }
}

/** The request body is over the provider's size limit. */
export class PayloadTooLarge extends Schema.TaggedError<PayloadTooLarge>("AI.Error.PayloadTooLarge")(
  "PayloadTooLarge",
  ProviderReportFields,
) {
  get isRetryable(): boolean {
    return retryHint(this.http) ?? false
  }
}

/** The request carries more images, PDFs, audio or video attachments than the provider allows. */
export class MediaLimit extends Schema.TaggedError<MediaLimit>("AI.Error.MediaLimit")(
  "MediaLimit",
  ProviderReportFields,
) {
  get isRetryable(): boolean {
    return retryHint(this.http) ?? false
  }
}

/** The provider rejected reasoning state sent back to it, such as a thinking signature. */
export class InvalidReasoning extends Schema.TaggedError<InvalidReasoning>("AI.Error.InvalidReasoning")(
  "InvalidReasoning",
  ProviderReportFields,
) {
  get isRetryable(): boolean {
    return retryHint(this.http) ?? false
  }
}

/** The request was rejected as sent, such as an unknown model or a bad parameter, by the provider or before sending. */
export class InvalidRequest extends Schema.TaggedError<InvalidRequest>("AI.Error.InvalidRequest")("InvalidRequest", {
  ...ProviderReportFields,
  parameter: Schema.optional(Schema.String),
}) {
  get isRetryable(): boolean {
    return retryHint(this.http) ?? false
  }
}

/** Missing, invalid or unauthorized credentials. */
export class Authentication extends Schema.TaggedError<Authentication>("AI.Error.Authentication")(
  "Authentication",
  ProviderReportFields,
) {
  get isRetryable(): boolean {
    return retryHint(this.http) ?? false
  }
}

/** Blocked by the provider's content policy. */
export class ContentFilter extends Schema.TaggedError<ContentFilter>("AI.Error.ContentFilter")(
  "ContentFilter",
  ProviderReportFields,
) {
  get isRetryable(): boolean {
    return retryHint(this.http) ?? false
  }
}

/**
 * The provider failed. `problem` says how: a server error or overload (`internal`), a stream that ended early
 * (`incomplete-stream`) or a failure no classifier recognized (`unknown`). `internal` and `incomplete-stream` retry by
 * default; `unknown` does not unless a failed response sets `x-should-retry: true`.
 */
export class Provider extends Schema.TaggedError<Provider>("AI.Error.Provider")("Provider", {
  ...ProviderReportFields,
  problem: Schema.Literals(["internal", "incomplete-stream", "unknown"]),
  retryAfterMs: Schema.optional(NonNegativeInt),
}) {
  // Unrecognized failures can be silent policy or terminal rejections (such as `response.failed` with `error: null`),
  // so only retry them when a failed HTTP response explicitly asks via `x-should-retry: true`.
  get isRetryable(): boolean {
    return retryHint(this.http) ?? this.problem !== "unknown"
  }
}

/** The provider answered with output that doesn't decode; sending again won't fix it. */
export class InvalidOutput extends Schema.TaggedError<InvalidOutput>("AI.Error.InvalidOutput")("InvalidOutput", {
  ...ProviderReportFields,
  route: Schema.optional(Schema.String),
}) {
  get isRetryable(): boolean {
    return retryHint(this.http) ?? false
  }
}

export const TransportType = Schema.Literals(["http", "websocket"])
export type TransportType = typeof TransportType.Type

export const TransportOperation = Schema.Literals(["request", "read", "write"])
export type TransportOperation = typeof TransportOperation.Type

export const TimeoutScope = Schema.Literals(["headers", "chunk", "total", "poll"])
export type TimeoutScope = typeof TimeoutScope.Type

/**
 * A deadline elapsed. `scope` says which: the HTTP limit for response `headers`, the next body `chunk` or the `total`
 * request, or a job's `poll` deadline. It is absent when the transport timed out on its own rather than at one of the
 * executor's limits.
 */
export class Timeout extends Schema.TaggedError<Timeout>("AI.Error.Timeout")("Timeout", {
  ...ReasonFields,
  scope: Schema.optional(TimeoutScope),
  timeoutMs: Schema.optional(NonNegativeInt),
  /** The HTTP operation that timed out; absent for a job's `poll` deadline. */
  operation: Schema.optional(TransportOperation),
  url: Schema.optional(Schema.String),
}) {
  // A request that timed out may finish when sent again; a job that outlived its poll deadline won't.
  get isRetryable(): boolean {
    return retryHint(this.http) ?? this.scope !== "poll"
  }
}

/** The connection failed. */
// A certificate failure is permanent until the trust store changes, so another attempt cannot fix it.
const CERTIFICATE_FAILURE =
  /(?:ERR_CERT_|ERR_TLS_CERT_|DEPTH_ZERO_SELF_SIGNED_CERT|SELF_SIGNED_CERT_IN_CHAIN|UNABLE_TO_VERIFY_LEAF_SIGNATURE|UNABLE_TO_GET_ISSUER_CERT|CERT_HAS_EXPIRED|CERT_NOT_YET_VALID|CERT_SIGNATURE_FAILURE|CERT_REVOKED|HOSTNAME_MISMATCH|UNKNOWN_CA|certificate verify failed|self[ -]signed certificate)/i

export class Network extends Schema.TaggedError<Network>("AI.Error.Network")("Network", {
  ...ReasonFields,
  /** The system or WebSocket error code, such as `"ECONNRESET"`. */
  code: Schema.optional(Schema.String),
  transport: TransportType,
  operation: TransportOperation,
  url: Schema.optional(Schema.String),
  phase: Schema.optional(
    Schema.Literals(["prepare", "queue", "connect", "send", "receive", "decode", "complete", "fallback", "close"]),
  ),
  delivery: Schema.optional(Schema.Literals(["not-sent", "rejected", "ambiguous", "accepted"])),
  recovery: Schema.optional(
    Schema.Literals(["retry-connect", "retry-full", "rotate-and-retry-full", "fallback-http", "fail"]),
  ),
}) {
  // A WebSocket acknowledgment marks delivery accepted before model output may exist.
  // Read failures can still recover; the caller chooses retry versus continuation from durable output.
  get isRetryable(): boolean {
    if (CERTIFICATE_FAILURE.test(`${this.code ?? ""} ${this.message}`)) return false
    return (
      retryHint(this.http) ??
      (this.delivery !== "rejected" && (this.delivery !== "accepted" || this.operation === "read"))
    )
  }
}

/**
 * A caller-requested operation the selected route does not implement, such as explicit compaction on a route without a
 * compact endpoint. Detected locally before any network I/O.
 */
export class Unsupported extends Schema.TaggedError<Unsupported>("AI.Error.Unsupported")("Unsupported", {
  ...ReasonFields,
  operation: Schema.String,
  provider: Schema.optional(ProviderID),
  route: Schema.optional(RouteID),
}) {
  get isRetryable(): boolean {
    return retryHint(this.http) ?? false
  }
}

/**
 * Provider settings that are missing, conflicting, or unsupported, such as Azure without `resourceName` or `baseURL`.
 * Raised while a provider facade or package entrypoint configures a model, before any request exists.
 */
export class ProviderConfiguration extends Schema.TaggedError<ProviderConfiguration>("AI.Error.ProviderConfiguration")(
  "ProviderConfiguration",
  {
    ...ReasonFields,
    provider: ProviderID,
  },
) {
  get isRetryable(): boolean {
    return false
  }
}

/**
 * A call that returns only a value got no complete answer: the model finished with anything but `stop`. `ai.text`,
 * media calls that must return a complete result fail with it; `finish` says how the model stopped
 * and `AIError.partial` holds what arrived.
 */
export class Incomplete extends Schema.TaggedError<Incomplete>("AI.Error.Incomplete")("Incomplete", {
  ...ReasonFields,
  finish: FinishDetails,
}) {
  get isRetryable(): boolean {
    return retryHint(this.http) ?? false
  }
}

/** `result()` read a queued job that is still running, or was cancelled or expired, so it has no output. */
export class JobIncomplete extends Schema.TaggedError<JobIncomplete>("AI.Error.JobIncomplete")("JobIncomplete", {
  ...ReasonFields,
  state: Schema.Literals(["running", "cancelled", "expired"]),
  jobId: Schema.String,
}) {
  get isRetryable(): boolean {
    return retryHint(this.http) ?? false
  }
}

export const AIErrorReason = Schema.Union([
  RateLimit,
  QuotaExceeded,
  ContextOverflow,
  PayloadTooLarge,
  MediaLimit,
  InvalidReasoning,
  InvalidRequest,
  Authentication,
  ContentFilter,
  Provider,
  InvalidOutput,
  Timeout,
  Network,
  Unsupported,
  ProviderConfiguration,
  Incomplete,
  JobIncomplete,
]).pipe(Schema.toTaggedUnion("_tag"))
export type AIErrorReason = Schema.Schema.Type<typeof AIErrorReason>

/**
 * Every failure. `reason` says what went wrong as plain data: narrow on `reason._tag` to read the fields that kind of
 * failure carries. The reason classes are `AIError.RateLimit`, `AIError.ContextOverflow` and so on.
 */
export class AIError extends Schema.TaggedError<AIError>()("AI.Error", {
  reason: AIErrorReason,
  /** What arrived before the call failed; see `PartialResponse`. */
  partial: Schema.optional(PartialResponse),
}) {
  static readonly RateLimit = RateLimit
  static readonly QuotaExceeded = QuotaExceeded
  static readonly ContextOverflow = ContextOverflow
  static readonly PayloadTooLarge = PayloadTooLarge
  static readonly MediaLimit = MediaLimit
  static readonly InvalidReasoning = InvalidReasoning
  static readonly InvalidRequest = InvalidRequest
  static readonly Authentication = Authentication
  static readonly ContentFilter = ContentFilter
  static readonly Provider = Provider
  static readonly InvalidOutput = InvalidOutput
  static readonly Timeout = Timeout
  static readonly Network = Network
  static readonly Unsupported = Unsupported
  static readonly ProviderConfiguration = ProviderConfiguration
  static readonly Incomplete = Incomplete
  static readonly JobIncomplete = JobIncomplete

  override readonly cause = this.reason
  override get message(): string {
    return this.reason.message
  }

  /** HTTP status of the failed response, when the failure came from one. */
  get status(): number | undefined {
    return this.reason.http?.status
  }

  /** The provider's error code, or the connection's system error code. */
  get code(): string | undefined {
    return "code" in this.reason ? this.reason.code : undefined
  }

  /** Delay the provider asked for before retrying, from `retry-after` style headers. */
  get retryAfterMs(): number | undefined {
    return "retryAfterMs" in this.reason ? this.reason.retryAfterMs : undefined
  }

  /**
   * Whether a failed call may succeed when sent again: rate limits, provider-side failures, timeouts and connection
   * failures that did not deliver an accepted write. Callers decide which calls are safe to repeat.
   */
  get isRetryable(): boolean {
    return this.reason.isRetryable
  }
}

export declare namespace AIError {
  export type RateLimit = InstanceType<typeof RateLimit>
  export type QuotaExceeded = InstanceType<typeof QuotaExceeded>
  export type ContextOverflow = InstanceType<typeof ContextOverflow>
  export type PayloadTooLarge = InstanceType<typeof PayloadTooLarge>
  export type MediaLimit = InstanceType<typeof MediaLimit>
  export type InvalidReasoning = InstanceType<typeof InvalidReasoning>
  export type InvalidRequest = InstanceType<typeof InvalidRequest>
  export type Authentication = InstanceType<typeof Authentication>
  export type ContentFilter = InstanceType<typeof ContentFilter>
  export type Provider = InstanceType<typeof Provider>
  export type InvalidOutput = InstanceType<typeof InvalidOutput>
  export type Timeout = InstanceType<typeof Timeout>
  export type Network = InstanceType<typeof Network>
  export type Unsupported = InstanceType<typeof Unsupported>
  export type ProviderConfiguration = InstanceType<typeof ProviderConfiguration>
  export type Incomplete = InstanceType<typeof Incomplete>
  export type JobIncomplete = InstanceType<typeof JobIncomplete>
}

/** Whether `error` is an `AIError` that may succeed when sent again; see `AIError.isRetryable`. */
export const isRetryable = (error: unknown): boolean => error instanceof AIError && error.isRetryable

/** Whether `error` is an `AIError` for a request longer than the model's context window. */
export const isContextOverflow = (error: unknown): boolean =>
  error instanceof AIError && error.reason._tag === "ContextOverflow"

/**
 * A copy of `reason` with its `body` or `http` replaced. A failure the provider reported reads its code from them when
 * it has none.
 */
export const withContext = (
  reason: AIErrorReason,
  context: { readonly body?: string | undefined; readonly http?: HttpContext | undefined },
): AIErrorReason => {
  const next = { ...reason, message: reason.message, cause: reason.cause, ...context }
  const code =
    "code" in AIErrorReason.cases[reason._tag].fields &&
    reason._tag !== "Network" &&
    (!("code" in reason) || reason.code === undefined)
      ? reportedCode(next.body, next.http)
      : undefined
  // Spreading a reason drops its getters, which `make` rebuilds.
  return AIErrorReason.make((code === undefined ? next : { ...next, code }) as AIErrorReason)
}

/** Return `error` with `partial` attached, or unchanged when there is no partial output. */
export const withPartial = (error: AIError, partial: PartialResponse | undefined) =>
  partial === undefined ? error : new AIError({ reason: error.reason, partial })
/**
 * Failure type for tool execute handlers. Handlers must map their internal
 * errors to this shape; the runtime catches `ToolFailure`s and surfaces them
 * as a `tool-result` of `type: "error"` so the model can self-correct.
 *
 * Anything thrown or yielded by a handler that is not a `ToolFailure` is
 * treated as a defect and fails the stream.
 */
export class ToolFailure extends Schema.TaggedError<ToolFailure>()("Tool.Error", {
  message: Schema.String,
  error: Schema.optional(Schema.Defect()),
  metadata: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
}) {}
