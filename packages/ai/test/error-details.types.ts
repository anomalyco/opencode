import type { AIError } from "../src/effect.js"
import type { AIErrorDetails, AIErrorKind } from "../src/index.js"

type Equal<A, B> = [A, B] extends [B, A] ? true : false
type Assert<T extends Record<string, true>> = T

// The Effect entry's `AIError` reads the same details the Promise entry exports.
export type Checks = [
  Assert<{ sameDetails: Equal<AIError["details"], AIErrorDetails> }>,
  Assert<{
    kinds: Equal<
      AIErrorKind,
      | "rate-limit"
      | "quota-exceeded"
      | "context-overflow"
      | "payload-too-large"
      | "media-limit"
      | "invalid-reasoning"
      | "invalid-request"
      | "auth"
      | "content-filter"
      | "provider"
      | "invalid-output"
      | "timeout"
      | "network"
      | "unsupported"
      | "incomplete"
      | "structured-output"
      | "job-incomplete"
    >
  }>,
]

export const narrowing = (details: AIErrorDetails) => {
  // @ts-expect-error only some kinds carry `retryAfterMs`
  details.retryAfterMs
  // @ts-expect-error only failures the provider reported carry `status`
  details.status

  switch (details.kind) {
    case "rate-limit":
    case "quota-exceeded":
    case "provider":
      return [details.status, details.code, details.retryAfterMs]
    case "context-overflow":
    case "payload-too-large":
    case "media-limit":
    case "invalid-reasoning":
    case "auth":
    case "content-filter":
      // @ts-expect-error a rejection that is not a throttle carries no `retryAfterMs`
      details.retryAfterMs
      return [details.status, details.code]
    case "invalid-request":
      return [details.status, details.code, details.parameter]
    case "invalid-output":
      // @ts-expect-error output that doesn't decode is not retried, so it carries no `retryAfterMs`
      details.retryAfterMs
      return [details.status, details.code, details.route]
    case "timeout":
      // @ts-expect-error a timeout has no HTTP status
      details.status
      return [details.scope, details.timeoutMs]
    case "network":
      // @ts-expect-error a connection failure has no HTTP status
      details.status
      return [details.code]
    case "unsupported":
      // @ts-expect-error an operation the route lacks never reached the provider
      details.code
      return [details.operation]
    case "incomplete":
      // @ts-expect-error how the model stopped is not an HTTP failure
      details.status
      return [details.finish.reason, details.partial.text]
    case "structured-output":
      return [details.problem]
    case "job-incomplete":
      return [details.state, details.jobId]
    default: {
      const exhaustive: never = details
      return exhaustive
    }
  }
}

// The getter narrows on repeated reads, without a local.
export const retryAfter = (error: AIError) =>
  error.details.kind === "rate-limit" ? error.details.retryAfterMs : undefined
