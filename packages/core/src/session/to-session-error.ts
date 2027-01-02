import { AIError, ToolFailure, type FinishReason } from "@opencode/ai/effect"
import { Tool } from "@opencode/schema/tool"
import { GoRefusal } from "@opencode/schema/go-refusal"
import { SessionError } from "@opencode/schema/session-error"
import { PlatformError } from "effect"
import { AppProcess } from "@opencode/util/process"
import { Environment } from "../environment/index.js"
import { EnvironmentPath } from "../environment/path.js"
import { Machine } from "../machine/index.js"
import { Machines } from "../machine/machines.js"
import { Permission } from "../permission.js"
import { Integration } from "../integration.js"
import { AgentNotFoundError, StepFailedError } from "./error.js"
import { ModelResolver } from "../model-resolver.js"
import { ModelRetry } from "../model-retry.js"
import { Workspace } from "../workspace.js"
import { SessionRunnerModel } from "./runner/model.js"

const tokenSharingMessages = {
  subscription_sharing_user_not_eligible:
    "ChatGPT token sharing isn't available for this account. Connect with an API key or choose another provider.",
  subscription_sharing_usage_limit_exceeded: "ChatGPT usage limit reached. Check ChatGPT Settings → Usage for details.",
  subscription_sharing_workplace_individual_usage_limit_exceeded:
    "You've reached the usage limit your ChatGPT workspace admin set for you. Ask them to raise it in the OpenAI Admin Console.",
  subscription_sharing_usage_unavailable: "ChatGPT usage can't be checked right now. Try again later.",
  subscription_sharing_unsupported_capability:
    "This request uses a feature ChatGPT token sharing doesn't support. Remove the unsupported feature and try again.",
  subscription_sharing_route_not_supported:
    "ChatGPT token sharing doesn't support this API route. Check the configured endpoint and HTTP method.",
  subscription_sharing_invalid_user: "This ChatGPT connection is no longer valid. Reconnect to ChatGPT.",
  subscription_sharing_user_unavailable: "Your ChatGPT account is temporarily unavailable. Try again later.",
  chatpass_v2_scope_not_authorized:
    "This ChatGPT connection isn't authorized for this request. Reconnect to ChatGPT or choose another connection.",
  chatpass_v2_invalid_authorization_context:
    "This ChatGPT connection isn't authorized for this request. Reconnect to ChatGPT or choose another connection.",
}

const FREE_USAGE_LIMIT_MESSAGE =
  "Free usage limit reached. Connect a provider or subscribe to OpenCode Go to keep going, or switch models."
const BUDGET_LIMIT_MESSAGE = "Workspace usage limit reached. Model use is paused until the limit resets."
const MODEL_BUDGET_LIMIT_MESSAGE = "You've reached the spend limit for this model. Switch models to keep going."
const CERTIFICATE_HINT =
  "\n\nIf this certificate is trusted elsewhere, the OpenCode background service may have started before it changed. " +
  "Set the CA with `opencode service set env NODE_EXTRA_CA_CERTS <pem>`, then run `opencode service restart`."

// Keep the typed cause available to the runner while showing the note before the resolved failure.
export class ToolFailureWithNote extends Tool.Error {
  readonly sessionError: SessionError.Error

  constructor(failure: Tool.Error, note: string) {
    const resolved = toSessionError(failure)
    const message = `${note}\n\n${resolved.message}`
    super({ message, error: failure.error, metadata: failure.metadata })
    this.sessionError = { ...resolved, message }
  }
}

export function toSessionError(cause: unknown): SessionError.Error {
  if (cause instanceof ToolFailureWithNote) return cause.sessionError
  if (cause instanceof AIError) {
    // ChatGPT's usage limit arrives in HTTP and stream errors alike, whatever their reason, so its code decides the type.
    if (cause.reason.body?.includes("subscription_sharing_usage_limit_exceeded"))
      return providerError("provider.chatgpt-limit", cause.reason)
    if (cause.reason.body?.includes("subscription_sharing_workplace_individual_usage_limit_exceeded"))
      return providerError("provider.chatgpt-workspace-limit", cause.reason)
    const reason = cause.reason
    // OpenCode Console refuses a lapsed, paused or ended Go subscription with 403 and says why in its metadata, so it
    // reads as Go's standing, not as a credential to replace.
    if (reason._tag === "Authentication" && reason.http?.status === 403) {
      const refusal = GoRefusal.decode(reason.body)
      if (refusal?.reason !== undefined && refusal.workspace !== undefined)
        return providerError("provider.go-access", reason)
    }
    if (reason._tag === "QuotaExceeded") {
      // Console says the workspace has Go when its free limit refuses a client still on a free model. The refusal is
      // about which model is selected, not Go's standing, so it gets its own type and a step the client can offer.
      if (reason.body?.includes("FreeLimitGoActiveError"))
        return {
          ...providerError("provider.go-active", reason),
          message: "Free usage limit reached. Switch to an OpenCode Go model to keep going.",
        }
      if (reason.body?.includes("FreeUsageLimitError"))
        return { ...providerError("provider.free-limit", reason), message: FREE_USAGE_LIMIT_MESSAGE }
      if (reason.body?.includes("BudgetLimitError")) return budgetLimit(reason)
      if (reason.body?.includes("GoUsageLimitError")) return goLimit(reason)
    }
    if (reason._tag === "Network" && ModelRetry.isUnreachable(cause)) return unreachable(reason)
    return providerError(legacyNames(reason).type, reason)
  }
  if (cause instanceof Permission.BlockedError) return { type: "permission.rejected", message: cause.message }
  if (cause instanceof Permission.CorrectedError) return { type: "permission.rejected", message: cause.feedback }
  if (cause instanceof ToolFailure || cause instanceof Tool.Error) {
    if (cause.error === undefined) return { type: "tool.execution", message: cause.message }
    // A machine failure says why, however the tool wrapped it; other file failures keep the tool's message and type.
    const machine = machineMessage(cause.error)
    if (machine !== undefined) return { type: "tool.execution", message: machine }
    if (cause.error instanceof Environment.Failed)
      return {
        type: "tool.execution",
        message: cause.error.message === "" ? cause.message : `${cause.message}: ${cause.error.message}`,
      }
    // The canonical error is the sole model-visible representation, so a cause
    // with no message must not erase the tool's curated failure message.
    const unwrapped = toSessionError(cause.error)
    return unwrapped.message === "" ? { ...unwrapped, type: "tool.execution", message: cause.message } : unwrapped
  }
  if (cause instanceof StepFailedError) return cause.error
  if (cause instanceof ModelResolver.UnsupportedCompactionError)
    return { type: "provider.unsupported-operation", message: cause.message }
  if (cause instanceof AgentNotFoundError) return { type: "unknown", message: cause.message }
  if (
    cause instanceof SessionRunnerModel.ModelNotSelectedError ||
    cause instanceof SessionRunnerModel.ModelUnavailableError ||
    cause instanceof ModelResolver.VariantUnavailableError ||
    cause instanceof ModelResolver.UnsupportedPackageError ||
    cause instanceof ModelResolver.ModelConfigurationError ||
    cause instanceof ModelResolver.ModelInitializationError ||
    cause instanceof ModelResolver.UnresolvedProviderVariablesError
  )
    return { type: "provider.no-route", message: cause.message }
  if (cause instanceof Integration.AuthorizationError) return { type: "provider.auth", message: cause.message }
  return { type: "unknown", message: cause instanceof Error ? cause.message : String(cause) }
}

/**
 * The names an `AIError` reason had before each failure kind got its own tag: its reason tag (span `error.type`), its
 * kind (logs) and its session error type. Session events, spans and logs keep them, since dashboards and alerts query
 * those values.
 */
export function legacyNames(reason: AIError["reason"]): { tag: string; kind: string; type: string } {
  switch (reason._tag) {
    case "RateLimit":
      return { tag: "RateLimit", kind: "rate-limit", type: "provider.rate-limit" }
    case "QuotaExceeded":
      return { tag: "QuotaExceeded", kind: "quota-exceeded", type: "provider.quota" }
    case "ContextOverflow":
      return { tag: "InvalidRequest", kind: "context-overflow", type: "provider.invalid-request" }
    case "PayloadTooLarge":
      return { tag: "InvalidRequest", kind: "payload-too-large", type: "provider.invalid-request" }
    case "MediaLimit":
      return { tag: "InvalidRequest", kind: "media-limit", type: "provider.invalid-request" }
    case "InvalidReasoning":
      return { tag: "InvalidRequest", kind: "invalid-reasoning", type: "provider.invalid-request" }
    case "InvalidRequest":
      return { tag: "InvalidRequest", kind: "invalid-request", type: "provider.invalid-request" }
    case "Authentication":
      return { tag: "Authentication", kind: "auth", type: "provider.auth" }
    case "ContentFilter":
      return { tag: "ContentPolicy", kind: "content-filter", type: "provider.content-filter" }
    case "Provider":
      if (reason.problem === "internal") return { tag: "ProviderInternal", kind: "provider", type: "provider.internal" }
      if (reason.problem === "unknown") return { tag: "UnknownProvider", kind: "provider", type: "provider.unknown" }
      return { tag: "InvalidProviderOutput", kind: "provider", type: "provider.invalid-output" }
    case "InvalidOutput":
      return { tag: "InvalidProviderOutput", kind: "invalid-output", type: "provider.invalid-output" }
    // Only a job's poll deadline was a timeout of its own; an HTTP timeout was a transport failure.
    case "Timeout":
      if (reason.scope === "poll") return { tag: "Timeout", kind: "timeout", type: "provider.timeout" }
      return { tag: "Transport", kind: "timeout", type: "provider.transport" }
    case "Network":
      return { tag: "Transport", kind: "network", type: "provider.transport" }
    case "Unsupported":
      return { tag: "UnsupportedOperation", kind: "unsupported", type: "provider.unsupported-operation" }
    // Raised while a model is made, before any request, so it reads like any other failure to start.
    case "ProviderConfiguration":
      return { tag: "ProviderConfiguration", kind: "provider-configuration", type: "unknown" }
    // Only calls that need a complete answer (`ai.text`, media) fail this way; sessions use `generate`.
    case "Incomplete":
      return { tag: "Incomplete", kind: "incomplete", type: incompleteType[reason.finish.reason] }
    // Only media job results fail this way, and sessions don't read them.
    case "JobIncomplete":
      return { tag: "JobIncomplete", kind: "job-incomplete", type: "provider.invalid-request" }
    default: {
      const exhaustive: never = reason
      return exhaustive
    }
  }
}

const incompleteType = {
  length: "output-limit",
  "content-filter": "provider.content-filter",
  "tool-calls": "provider.invalid-output",
  error: "provider.unknown",
  unknown: "provider.invalid-output",
  stop: "provider.invalid-output",
} satisfies Record<FinishReason, string>

/** Names the provider's raw finish reason, when it sent one, so an unrecognized stop such as `repetition` is diagnosable. */
export function unknownFinishMessage(raw: string | undefined) {
  return raw
    ? `The provider response ended with an unknown finish reason: ${raw}.`
    : "The provider response ended with an unknown finish reason."
}

export function contentFilterError(summary: string, detail: string | undefined): SessionError.Error {
  return { type: "provider.content-filter", message: detail ? `${summary}: ${detail}` : summary }
}

// OpenCode Console names what a refusing budget covers, in its envelope's metadata or, for Google clients, ErrorInfo.
function budgetLimit(reason: AIError["reason"]): SessionError.Error {
  if (/"coverage"\s*:\s*"models"/.test(reason.body ?? ""))
    return { ...providerError("provider.model-budget-limit", reason), message: MODEL_BUDGET_LIMIT_MESSAGE }
  return { ...providerError("provider.budget-limit", reason), message: BUDGET_LIMIT_MESSAGE }
}

// OpenCode Console names the Go limit that refused the request (5 hour, weekly or monthly) in its envelope's metadata.
function goLimit(reason: AIError["reason"]): SessionError.Error {
  const name = /"limitName"\s*:\s*"([^"]+)"/.exec(reason.body ?? "")?.[1]
  return {
    ...providerError("provider.go-limit", reason),
    message: `OpenCode Go ${name ? `${name} ` : ""}usage limit reached. Switch to a free model, or turn on Extra Usage on the Go page in OpenCode Console to keep going.`,
  }
}

// Names the network as the problem, so a DNS outage doesn't read like a broken model or provider.
function unreachable(reason: AIError["reason"]): SessionError.Error {
  const host = "url" in reason && reason.url !== undefined ? URL.parse(reason.url)?.hostname : undefined
  return {
    ...providerError("provider.transport", reason),
    message: `Can't reach ${host || "the provider"}. Check the network connection. (${reason.message})`,
  }
}

function providerError(type: string, reason: AIError["reason"]): SessionError.Error {
  const status = reason.http?.status
  const retryAfterMs = "retryAfterMs" in reason ? reason.retryAfterMs : undefined
  const message = Object.entries(tokenSharingMessages).find(([code]) => reason.body?.includes(code))?.[1] ?? reason.message
  return {
    type,
    message: ModelRetry.isCertificateFailure(reason) ? message + CERTIFICATE_HINT : message,
    ...(status === undefined ? {} : { status }),
    ...(reason.body === undefined ? {} : { response: { body: reason.body } }),
    ...(retryAfterMs === undefined ? {} : { retryAfterMs }),
  }
}

/**
 * The message of a machine failure, through the wrappers a tool may have put around it.
 */
const machineMessage = (error: unknown): string | undefined => {
  if (error instanceof Machine.NotSent || error instanceof Machine.Unknown || error instanceof Machine.ProcessLost)
    return error.message
  if (
    error instanceof Machines.NotFound ||
    error instanceof Workspace.NotFound ||
    error instanceof EnvironmentPath.NotAbsolute
  )
    return error.message
  if (
    error instanceof Environment.Failed ||
    error instanceof AppProcess.AppProcessError ||
    error instanceof PlatformError.PlatformError
  )
    return machineMessage(error.cause)
}
