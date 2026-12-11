import type { AIError as EffectAIError } from "../src/effect.js"
import { AIError, type AIErrorReason } from "../src/index.js"

type Equal<A, B> = [A, B] extends [B, A] ? true : false
type Assert<T extends Record<string, true>> = T
type Tag = AIErrorReason["_tag"]

type ReasonConstructorsChecked = {
  readonly [K in Tag]: (typeof AIError)[K] extends new (input: infer PInput) => infer PInstance
    ? (typeof EffectAIError)[K] extends new (input: infer EInput, ...rest: never[]) => infer EInstance
      ? Equal<PInput, EInput> extends true
        ? EInstance extends PInstance
          ? true
          : false
        : false
      : false
    : false
}

// The Effect entry's `AIError` has the same reasons and constructor inputs the Promise entry exports (with Effect's
// YieldableError properties stripped on the Promise side).
export type Checks = [
  Assert<{ sameTags: Equal<EffectAIError["reason"]["_tag"], AIErrorReason["_tag"]> }>,
  Assert<{ errorAssignable: EffectAIError extends AIError ? true : false }>,
  Assert<{ reasonAssignable: EffectAIError["reason"] extends AIErrorReason ? true : false }>,
  Assert<ReasonConstructorsChecked>,
  Assert<{
    tags: Equal<
      AIErrorReason["_tag"],
      | "RateLimit"
      | "QuotaExceeded"
      | "ContextOverflow"
      | "PayloadTooLarge"
      | "MediaLimit"
      | "InvalidReasoning"
      | "InvalidRequest"
      | "Authentication"
      | "ContentFilter"
      | "Provider"
      | "InvalidOutput"
      | "Timeout"
      | "Network"
      | "Unsupported"
      | "ProviderConfiguration"
      | "Incomplete"
      | "StructuredOutput"
      | "JobIncomplete"
    >
  }>,
  Assert<{ namespaced: Equal<AIError.RateLimit, Extract<AIErrorReason, { readonly _tag: "RateLimit" }>> }>,
]

export const narrowing = (reason: AIErrorReason) => {
  // @ts-expect-error only some reasons carry `retryAfterMs`
  reason.retryAfterMs
  // @ts-expect-error only failures the provider reported carry `code`
  reason.code

  switch (reason._tag) {
    case "RateLimit":
    case "QuotaExceeded":
    case "Provider":
      return [reason.http?.status, reason.code, reason.retryAfterMs]
    case "ContextOverflow":
    case "PayloadTooLarge":
    case "MediaLimit":
    case "InvalidReasoning":
    case "Authentication":
    case "ContentFilter":
      // @ts-expect-error a rejection that is not a throttle carries no `retryAfterMs`
      reason.retryAfterMs
      return [reason.http?.status, reason.code]
    case "InvalidRequest":
      return [reason.http?.status, reason.code, reason.parameter]
    case "InvalidOutput":
      return [reason.http?.status, reason.code, reason.route]
    case "Timeout":
      // @ts-expect-error a timeout has no error code
      reason.code
      return [reason.scope, reason.timeoutMs]
    case "Network":
      return [reason.code]
    case "Unsupported":
      // @ts-expect-error an operation the route lacks never reached the provider
      reason.code
      return [reason.operation]
    case "ProviderConfiguration":
      return [reason.provider]
    case "Incomplete":
      return [reason.finish.reason]
    case "StructuredOutput":
      return [reason.problem]
    case "JobIncomplete":
      return [reason.state, reason.jobId]
    default: {
      const exhaustive: never = reason
      return exhaustive
    }
  }
}

export const construct = () => new AIError({ reason: new AIError.ContextOverflow({ message: "Too long" }) })
