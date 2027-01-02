import { Option, Schema, SchemaGetter } from "effect"
import { ProviderID } from "./schema/ids.js"
import { AIError, type HttpContext, type HttpRateLimitDetails } from "./schema/errors.js"
import { awsErrorType, providerCodes, reportedCode } from "./utils/provider-codes.js"

const patterns = [
  /prompt is too long/i,
  /input is too long for (?:the )?(?:requested|selected) model/i,
  // OpenCode Go
  /too large for the model'?s configured input limit/i,
  // Tencent TokenHub codes 400001/400003, which OpenCode Go passes through.
  /(?:input tokens(?:\s*\([\d,]+\))?|which) exceeds? the model'?s? context limit/i,
  /\bmodel context limit(?:\s+[\d,]+\s+tokens?)?\s+exceeded\b/i,
  // Cloudflare Workers AI reports this as HTTP 413.
  /exceeded this model context window limit/i,
  /exceeds the context window/i,
  /exceeds (?:the )?(?:model'?s )?maximum context length(?: of [\d,]+ tokens?|\s*\([\d,]+\))/i,
  /input token count.*exceeds the maximum/i,
  // Amazon Nova on Bedrock reports this as a mid-stream validationException.
  /number of input tokens exceeds maximum length/i,
  /tokens in request more than max tokens allowed/i,
  /maximum prompt length is \d+/i,
  /reduce the length of the messages/i,
  // DeepInfra
  /requested input length \d+ exceeds maximum input length/i,
  /maximum context length is \d+ tokens/i,
  /exceeds (?:the )?maximum allowed input length of [\d,]+ tokens?/i,
  // Novita omits the token counts.
  /input(?: \(\d+ tokens\))? is longer than the model'?s context length/i,
  /exceeds the limit of \d+/i,
  /exceeds the available context size/i,
  /greater than the context length/i,
  // Hugging Face Text Generation Inference, e.g. Together
  /`inputs` tokens \+ `max_new_tokens` must be <= \d+/i,
  /context window exceeds limit/i,
  // LiteLLM's ContextWindowExceededError
  /context window exceeded/i,
  /exceeded model token limit/i,
  /context[_ ]length[_ ]exceeded/i,
  /context length is only \d+ tokens/i,
  /input length.*exceeds.*context length/i,
  // Z.ai code 1261 arrives as `Prompt too long`, `Prompt exceeds max length` or `Prompt 超长`.
  /prompt (?:too long|exceeds max length|超长)/i,
  /too large for model with \d+ maximum context length/i,
  /prompt has [\d,]+ tokens?, but the configured context size is [\d,]+ tokens?/i,
  /model_context_window_exceeded/i,
  /range of input length should be/i,
  /too many tokens/i,
  /token limit exceeded/i,
]

const payloadPatterns = [
  /request entity too large/i,
  /payload too large/i,
  /request too large/i,
  /\bdecoded body exceeds \d+ bytes\b/i,
  /\brequest bodies must be at most \d+(?:\.\d+)?\s*(?:b|bytes|kb|kib|mb|mib|gb|gib)\b/i,
  /\bmessage size \(\d+ bytes\) exceeds [\d.]+\s*mb limit\b/i,
  /\brequest body(?: is)? too large\b/i,
  /\brequest size exceeds the limit of\b/i,
  /\bexceeds the body size limit\b/i,
  /\brequest exceeds the maximum (?:size|number of bytes)\b/i,
  // GitHub Copilot answers a body it can't read in time with HTTP 408 user_request_timeout and this hint.
  /\buse a smaller request size\b/i,
  // Bedrock's OpenAI Responses endpoint rejects a body over its byte cap with HTTP 400 `validation_error` and
  // exactly this message, even below the token limit. Anchored so other "too long" validation errors don't match.
  /^input is too long\.?$/im,
]

const MEDIA_LIMIT_CODES = new Set(["too_many_images", "too_many_videos", "too_many_pdfs", "too_many_audios"])

const mediaLimitPatterns = [
  /\btoo many (?:images?|pdfs?|videos?|audios?|media files?)\b(?!\s*(?:pages?|tokens?|pixels?|px|bytes?))/i,
  /\btoo much media\b/i,
  /\b(?:image|pdf|video|audio) count exceeds (?:the )?(?:max(?:imum)?|limit)\b/i,
  /\brequest contains \d+ (?:images?|pdfs?|videos?|audios?),?\s*exceeding (?:the )?(?:max(?:imum)?|limit)\b/i,
  /\b(?:total )?number of (?:the )?(?:input )?(?:images?|pdfs?|videos?|audios?)\b(?!\s*(?:pages?|tokens?|pixels?|px|bytes?)).{0,20}\bexceeds?\b.{0,25}\b(?:max(?:imum)?|limit)\b/i,
  /\bexceed(?:s|ed|ing) (?:the )?max(?:imum)? (?:allowed )?(?:number|count) of (?:images?|pdfs?|videos?|audios?)\b(?!\s*(?:pages?|tokens?|pixels?|px|bytes?))/i,
  /\bat most \d+ (?:new )?(?:image|pdf|video|audio)(?:s|\(s\))?\b(?!\s*(?:pixels?|px|mb|mib|kb|kib|gb|gib|bytes?|pages?|tokens?))/i,
  /\b(?:images?|pdfs?|videos?|audios?) exceed(?:s|ed)? the api limit\b/i,
  /\ba request may include (?:one|\d+) (?:images?|pdfs?|videos?|audios?)\b/i,
]

const exclusions = [
  /^(throttling error|service unavailable):/i,
  /rate limit/i,
  /too many requests/i,
  // Request-body byte caps such as Z.ai's and Console's 64 MiB 413 are payload-too-large, not token overflow.
  /\brequest size exceeds the limit of\b/i,
  /\brequest bodies must be at most\b/i,
  // Cohere reports an output limit above the model maximum as "too many tokens"; compaction cannot fix it.
  /max[_ ]tokens must be less than/i,
  // Bedrock phrases throttling as "Too many tokens[, per day], please wait..."; it is a 429 to retry, not overflow.
  /too many tokens(?: per day)?, please wait/i,
]

export const isContextOverflowMessage = (message: string) =>
  !exclusions.some((pattern) => pattern.test(message)) &&
  (patterns.some((pattern) => pattern.test(message)) || /^4(?:00|13)\s*(status code)?\s*\(no body\)/i.test(message))

const isPayloadTooLarge = (message: string) => payloadPatterns.some((pattern) => pattern.test(message))

const isMediaLimit = (message: string) => mediaLimitPatterns.some((pattern) => pattern.test(message))

// OpenCode Zen reports account caps as typed 429/402 errors that are not throttles.
// Anthropic reports contract and tier spend limits as 429 `error.details.error_code` values.
const QUOTA_CODES = new Set([
  "insufficient_quota",
  "usage_not_included",
  "billing_error",
  "contract_spend_limit_reached",
  "enforced_spend_limit_reached",
  "gousagelimiterror",
  "budgetlimiterror",
  "freeusagelimiterror",
  "freelimitgoactiveerror",
  "creditlimitexceeded",
])
// Google reports an invalid API key as HTTP 400 INVALID_ARGUMENT with this `details[].reason`.
// Z.ai's Responses API reports account and plan rejections mid-stream as `permission_denied`.
const AUTH_CODES = new Set(["authentication_error", "permission_error", "permission_denied", "api_key_invalid"])
const SERVER_CODES = new Set([
  "api_error",
  "internal_error",
  "internalserverexception",
  "modelstreamerrorexception",
  "overloaded_error",
  "server_error",
  "server_is_overloaded",
  "slow_down",
  "serviceunavailableexception",
])
// `invalid_request` is the Vercel AI Gateway's code for an upstream request rejection.
const INVALID_REQUEST_CODES = new Set([
  "model_not_found",
  "invalid_prompt",
  "invalid_request",
  "invalid_request_error",
  "validationexception",
])
// Azure OpenAI reports `content_filter` with `innererror.code` ResponsibleAIPolicyViolation.
// OpenRouter tags provider failures with a typed `error_type`; its Responses skin also
// emits `image_content_policy_violation` as the native code. Alibaba Model Studio reports
// moderation rejections as `DataInspectionFailed`. OpenAI Images reports `moderation_blocked`.
const CONTENT_POLICY_CODES = new Set([
  "content_filter",
  "content_moderation",
  "responsibleaipolicyviolation",
  "content_policy_violation",
  "image_content_policy_violation",
  // OpenAI's cybersecurity safeguard, as an HTTP 400 or a mid-stream error frame.
  "cyber_policy",
  "refusal",
  "datainspectionfailed",
  "moderation_blocked",
  "imagine:content-moderated",
  // Gemini Decisions rejects blocked input with these `error.code` strings on a 400.
  "safety",
  "prohibited_content",
  "blocklist",
  "image_safety",
  "content_blocked",
  // NewAPI-based proxies report their word filter as HTTP 500 with this `error.code`.
  "sensitive_words_detected",
])
// OpenCode Zen replaces upstream codes outside its allow-list but keeps the original
// as a `[code]` label at the start of the rewritten message.
const GATEWAY_CODE_LABEL = /^[^:\n]+: \[([A-Za-z0-9_.-]+)\]/
// xAI reports an invalid API key as HTTP 400 with the generic `invalid-argument` code.
const AUTH_TEXT = /incorrect api key provided/i
const RATE_LIMIT_TEXT = /rate increased too quickly|rate[-_\s]?limit|too[_\s]?many[_\s]?requests/i
// Only consulted on 429, where throttles and account caps share a status.
// Z.ai reports balance, plan expiry, plan limits, and plan model access on 429.
// Cerebras reports its per-minute token throttle as `token_quota_exceeded`; that is a rate limit.
const QUOTA_TEXT =
  /insufficient[-_\s]?(?:quota|balance)|(?<!token_)quota[-_\s]?exceeded|budget exceeded|usage limit|(?<!rate[-_\s]?)limit exhausted|package has expired|plan does not yet include/i
// Policy rejections without a dedicated code, matched against the provider's own
// explanation only. OpenAI reuses `invalid_prompt` for usage-policy rejections while
// Bedrock Mantle reuses it for schema validation; Anthropic reports blocked output
// under `invalid_request_error`. The Vercel AI Gateway drops OpenAI's `moderation_blocked` code.
const CONTENT_POLICY_TEXT =
  /violating our usage policy|blocked by content filtering policy|content[-_\s]?policy|rejected (?:as a result of our|by the) safety system|detected potentially unsafe or sensitive content|rejected in accordance with our terms of use|contains sensitive content/i
// Anthropic: "messages.1.content.0: Invalid `signature` in `thinking` block".
const THINKING_SIGNATURE_TEXT = /invalid \W?signature\W? in \W?thinking\W? block/i
const SERVER_ERROR_TEXT =
  /\b(?:try again|(?:please |you can )?retry (?:the |this |your )?request|try (?:the |this |your )?request again|(?:currently |temporarily )?at capacity|overloaded|temporarily unavailable|service[-_\s]?unavailable|(?:server|internal)[-_\s]?error|server (?:is )?busy|provider returned (?:an )?error|resource[-_\s]?exhausted|upstream (?:connect|connection|request)|request buffer limit while retrying upstream)\b/i

const Message = Schema.String.check(Schema.isPattern(/\S/))

const ErrorEnvelope = Schema.Struct({ error: Schema.Struct({ message: Message }) })

const messageFrom = <S extends Schema.Top>(schema: S, message: (body: S["Type"]) => string) =>
  schema.pipe(
    Schema.decodeTo(Schema.String, {
      decode: SchemaGetter.transform(message),
      encode: SchemaGetter.forbidden(() => "Provider error messages are decode-only"),
    }),
  )

const messageAt = <Fields extends Schema.Struct.Fields>(
  fields: Fields,
  message: (body: Schema.Struct<Fields>["Type"]) => string,
) => messageFrom(Schema.Struct(fields), message)

// Common error body layouts that carry a human-readable message, in priority order.
// Provider-specific layouts belong in their protocol.
const decodeMessage: (body: string) => Option.Option<string> = Schema.decodeUnknownOption(
  Schema.fromJsonString(
    Schema.Union([
      // Gateways such as OpenRouter keep the upstream failure inside a JSON-encoded
      // `error.metadata.raw` while the outer message only says "Provider returned error".
      messageAt(
        {
          error: Schema.Struct({
            message: Message,
            metadata: Schema.Struct({ raw: Schema.String }),
          }),
        },
        (body) => Option.getOrElse(decodeMessage(body.error.metadata.raw), () => body.error.message),
      ),
      messageFrom(ErrorEnvelope, (body) => body.error.message),
      // Google/Vertex streaming endpoints (e.g. `:streamRawPredict`) wrap `{ error }` in a one-element array.
      messageFrom(Schema.Tuple([ErrorEnvelope]), ([body]) => body.error.message),
      messageAt({ error: Message }, (body) => body.error),
      messageAt({ message: Message }, (body) => body.message),
      // AWS services
      messageAt({ Message: Message }, (body) => body.Message),
      // RFC 9457 problem details
      messageAt({ detail: Message }, (body) => body.detail),
      messageAt(
        { errors: Schema.NonEmptyArray(Schema.Struct({ message: Message })) },
        (body) => body.errors[0].message,
      ),
    ]),
  ),
)

export const providerErrorMessage = (body: string) => Option.getOrUndefined(decodeMessage(body))

// Google words per-minute and per-second throttles as "Quota exceeded" with the wait in
// `google.rpc.RetryInfo` instead of a `Retry-After` header.
const GoogleDetailsEnvelope = Schema.Struct({
  error: Schema.Struct({
    details: Schema.Array(
      Schema.Struct({
        "@type": Schema.optional(Schema.String),
        retryDelay: Schema.optional(Schema.String),
        violations: Schema.optional(
          Schema.Array(
            Schema.Struct({
              quotaId: Schema.optional(Schema.String),
              quotaValue: Schema.optional(Schema.Union([Schema.String, Schema.Number])),
            }),
          ),
        ),
      }),
    ),
  }),
})
const decodeGoogleDetails = Schema.decodeUnknownOption(
  Schema.fromJsonString(Schema.Union([GoogleDetailsEnvelope, Schema.Tuple([GoogleDetailsEnvelope])])),
)

function googleErrorDetails(body: string) {
  if (!body.includes("google.rpc.")) return { shortQuota: false, retryAfterMs: undefined }
  const decoded = Option.getOrUndefined(decodeGoogleDetails(body))
  if (!decoded) return { shortQuota: false, retryAfterMs: undefined }
  const details = "error" in decoded ? decoded.error.details : decoded[0].error.details
  const violations = details.flatMap((detail) =>
    detail["@type"]?.endsWith("google.rpc.QuotaFailure") ? (detail.violations ?? []) : [],
  )
  const shortQuota =
    violations.length > 0 &&
    !/\blimit:\s*0(?:[^\d.]|$)/i.test(body) &&
    violations.every(
      (v) =>
        v.quotaValue !== 0 && v.quotaValue !== "0" && v.quotaId !== undefined && /Per(?:Minute|Second)/.test(v.quotaId),
    )
  const delay = details.find((detail) => detail["@type"]?.endsWith("google.rpc.RetryInfo"))?.retryDelay
  const match = delay === undefined ? null : /^(\d+(?:\.\d+)?)(ms|s)$/.exec(delay.trim())
  const millis = match ? Number(match[1]) * (match[2] === "ms" ? 1 : 1000) : Number.NaN
  const retryAfterMs = Number.isFinite(millis)
    ? Math.min(Number.MAX_SAFE_INTEGER, Math.max(0, Math.ceil(millis)))
    : undefined
  return { shortQuota, retryAfterMs }
}

export interface ProviderFailure {
  readonly message: string
  readonly status?: number | undefined
  // Raw wire payload, scanned for failure signals (codes, overflow phrases)
  // that the summary message does not carry. Not shown to users.
  readonly rawBody?: string | undefined
  // Some SDKs supply parsed error data separately from the original response text.
  readonly data?: unknown
  readonly http?: HttpContext | undefined
  readonly cause?: unknown
  readonly retryAfterMs?: number | undefined
  readonly rateLimit?: HttpRateLimitDetails | undefined
}

// Classification records affirmative evidence about a failure. Deterministic
// failures need positive identification (a 4xx status, quota/auth/policy
// signals); anything unrecognized stays an `unknown` Provider failure, which the session
// retry policy treats as retry-eligible because transient failures arrive in
// unpredictable shapes while deterministic rejections almost always carry a
// status or known code.
export function classifyProviderFailure(input: ProviderFailure): AIError["reason"] {
  const details = {
    message: input.message,
    body: input.rawBody,
    http: input.http,
    cause: input.cause,
    code: reportedCode(input.rawBody, input.http),
  }
  const body = input.rawBody ?? ""
  const codes = [
    ...providerCodes(input.data),
    ...providerCodes(body),
    ...providerCodes(input.message),
    ...(GATEWAY_CODE_LABEL.exec(input.message)?.slice(1) ?? []),
    ...awsErrorType(input.http?.headers["x-amzn-errortype"]),
  ].map((code) => code.toLowerCase())
  // Scan the raw payload too so signals missing from the summary message
  // (e.g. overflow phrases nested in a JSON error body) still classify.
  const text = [input.message, body].filter((value) => value.length > 0).join("\n")
  const google = googleErrorDetails(body)
  const retryAfterMs = input.retryAfterMs ?? google.retryAfterMs
  const clientScoped = input.status === undefined || (input.status >= 400 && input.status < 500)

  const mediaStatus = input.status === undefined || input.status === 400 || input.status === 413 || input.status === 422
  if (
    mediaStatus &&
    !codes.includes("throttlingexception") &&
    (codes.some((code) => MEDIA_LIMIT_CODES.has(code)) || isMediaLimit(text))
  )
    return new AIError.MediaLimit(details)
  // Check explicit byte-size failures before context-overflow so gateways that wrap a body cap in
  // context_length_exceeded (e.g. Console's 64 MiB 413) or request_too_large (Anthropic's 32 MB 413)
  // trim inline media before falling back to compaction. Bare 413 stays below so Workers AI token 413s
  // still classify as context-overflow.
  if (
    input.status !== 429 &&
    !codes.includes("throttlingexception") &&
    (codes.includes("request_too_large") || codes.includes("user_request_timeout") || isPayloadTooLarge(text))
  )
    return new AIError.PayloadTooLarge(details)
  if (
    clientScoped &&
    (codes.includes("context_length_exceeded") ||
      codes.includes("model_context_window_exceeded") ||
      // 429 bodies are throttles even when their wording matches an overflow phrase, e.g. Cerebras's
      // "too many tokens processed". Text matching stays on for 4xx and mid-stream errors without a status.
      (input.status !== 429 && !codes.includes("throttlingexception") && isContextOverflowMessage(text)))
  )
    return new AIError.ContextOverflow(details)
  if (input.status === 413) return new AIError.PayloadTooLarge(details)
  if (clientScoped && input.status !== 429 && THINKING_SIGNATURE_TEXT.test(input.message))
    return new AIError.InvalidReasoning(details)
  if (codes.some((code) => CONTENT_POLICY_CODES.has(code)) || (clientScoped && CONTENT_POLICY_TEXT.test(input.message)))
    return new AIError.ContentFilter(details)
  if (
    input.status === 402 ||
    codes.some((code) => QUOTA_CODES.has(code)) ||
    (input.status === 429 && QUOTA_TEXT.test(text) && !google.shortQuota)
  )
    return new AIError.QuotaExceeded({ ...details, retryAfterMs })
  if (
    input.status === 401 ||
    input.status === 403 ||
    codes.some((code) => AUTH_CODES.has(code)) ||
    (input.status === 400 && AUTH_TEXT.test(text))
  )
    return new AIError.Authentication(details)
  if (
    input.status === 429 ||
    codes.some(
      (code) => code.includes("rate_limit") || code === "too_many_requests" || code === "throttlingexception",
    ) ||
    RATE_LIMIT_TEXT.test(text)
  )
    return new AIError.RateLimit({
      ...details,
      retryAfterMs,
      rateLimit: input.rateLimit,
    })
  if (
    input.status === 408 ||
    input.status === 409 ||
    (input.status !== undefined && input.status >= 500) ||
    // Server codes and phrasing only decide when no HTTP status contradicts them:
    // gateways such as OpenCode Zen substitute `server_error` for codes they do
    // not forward, so a 4xx with a server code is still a rejected request.
    ((input.status === undefined || input.status < 400) &&
      ((!codes.some((code) => INVALID_REQUEST_CODES.has(code)) && SERVER_ERROR_TEXT.test(text)) ||
        codes.some((code) => SERVER_CODES.has(code) || code.includes("exhausted") || code.includes("unavailable"))))
  )
    return new AIError.Provider({ ...details, problem: "internal", retryAfterMs })
  if (codes.some((code) => INVALID_REQUEST_CODES.has(code))) return new AIError.InvalidRequest(details)
  // Any remaining 4xx is a deterministic rejection of this request.
  if (input.status !== undefined && input.status >= 400 && input.status < 500)
    return new AIError.InvalidRequest(details)
  return new AIError.Provider({ ...details, problem: "unknown" })
}

export const configurationError = (provider: string, message: string) =>
  new AIError({ reason: new AIError.ProviderConfiguration({ provider: ProviderID.make(provider), message }) })
