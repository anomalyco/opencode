import { AIError, ToolFailure } from "@opencode/ai/effect"
import { Tool } from "@opencode/schema/tool"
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

// What a provider failure says when the provider's own message names nothing.
const genericMessages: Record<string, string> = {
  "provider.rate-limit": "The provider rate limited this request. Try again later.",
  "provider.auth": "The provider rejected the credentials. Check the API key or reconnect the provider.",
  "provider.quota": "The provider's usage quota is used up. Check the account's plan or billing.",
  "provider.content-filter": "The provider blocked this request under its content policy.",
  "provider.transport": "The connection to the provider failed.",
  "provider.internal": "The provider had an internal error. Try again later.",
  "provider.invalid-output": "The provider sent a response that couldn't be read.",
  "provider.invalid-request": "The provider rejected the request.",
  "provider.timeout": "The provider request timed out.",
}

const FREE_USAGE_LIMIT_MESSAGE =
  "Free usage limit reached. Connect a provider or subscribe to OpenCode Go to keep going, or switch models."
const BUDGET_LIMIT_MESSAGE = "Workspace usage limit reached. Model use is paused until the limit resets."
const MODEL_BUDGET_LIMIT_MESSAGE = "You've reached the spend limit for this model. Switch models to keep going."

export function toSessionError(cause: unknown): SessionError.Error {
  if (cause instanceof AIError) {
    // ChatGPT's usage limit arrives in HTTP and stream errors alike, whatever their reason, so its code decides the type.
    if (cause.reason.body?.includes("subscription_sharing_usage_limit_exceeded"))
      return providerError("provider.chatgpt-limit", cause.reason)
    if (cause.reason.body?.includes("subscription_sharing_workplace_individual_usage_limit_exceeded"))
      return providerError("provider.chatgpt-workspace-limit", cause.reason)
    switch (cause.reason._tag) {
      case "RateLimit":
        return providerError("provider.rate-limit", cause.reason)
      case "Authentication":
        return providerError("provider.auth", cause.reason)
      case "QuotaExceeded":
        if (cause.reason.body?.includes("FreeUsageLimitError"))
          return { ...providerError("provider.free-limit", cause.reason), message: FREE_USAGE_LIMIT_MESSAGE }
        if (cause.reason.body?.includes("BudgetLimitError")) return budgetLimit(cause.reason)
        if (cause.reason.body?.includes("GoUsageLimitError")) return goLimit(cause.reason)
        return providerError("provider.quota", cause.reason)
      case "ContentPolicy":
        return providerError("provider.content-filter", cause.reason)
      case "Transport":
        if (ModelRetry.isUnreachable(cause)) return unreachable(cause.reason)
        return providerError("provider.transport", cause.reason)
      case "ProviderInternal":
        return providerError("provider.internal", cause.reason)
      case "InvalidProviderOutput":
        return providerError("provider.invalid-output", cause.reason)
      case "InvalidRequest":
        return providerError("provider.invalid-request", cause.reason)
      case "UnsupportedOperation":
        return providerError("provider.unsupported-operation", cause.reason)
      case "UnknownProvider":
        return providerError("provider.unknown", cause.reason)
      case "Timeout":
        return providerError("provider.timeout", cause.reason)
      default: {
        const exhaustive: never = cause.reason
        return exhaustive
      }
    }
  }
  if (cause instanceof Permission.BlockedError) return { type: "permission.rejected", message: cause.message }
  if (cause instanceof Permission.CorrectedError) return { type: "permission.rejected", message: cause.feedback }
  if (cause instanceof ToolFailure || cause instanceof Tool.Error) {
    if (cause.error === undefined) return { type: "tool.execution", message: cause.message }
    // A machine failure says why, however the tool wrapped it; every other cause keeps the tool's curated message.
    const machine = machineMessage(cause.error)
    if (machine !== undefined) return { type: "tool.execution", message: machine }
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
  return {
    type,
    message:
      Object.entries(tokenSharingMessages).find(([code]) => reason.body?.includes(code))?.[1] ??
      providerMessage(type, reason.message, status),
    ...(status === undefined ? {} : { status }),
    ...(reason.body === undefined ? {} : { response: { body: reason.body } }),
    ...(retryAfterMs === undefined ? {} : { retryAfterMs }),
  }
}

// Some providers send a bare "Error" as the message, as Anthropic does for subscription rate limits, which would show
// as "Error: Error". The failure's type still says what went wrong, so that names it instead.
function providerMessage(type: string, message: string, status: number | undefined) {
  if (!/^(error\.?)?$/i.test(message.trim())) return message
  const summary = genericMessages[type] ?? "The provider request failed."
  return status === undefined ? summary : `${summary} (HTTP ${status})`
}

/**
 * The message of a machine failure, through the wrappers a tool may have put around it. A local failure has no
 * machine error anywhere in its cause, so its text is untouched.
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
