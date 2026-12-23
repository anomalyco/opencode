export * as ClaudeAgentError from "./claude-agent-error.js"

import type { SDKAssistantMessageError, SDKMessage, SDKRateLimitInfo } from "@anthropic-ai/claude-agent-sdk"

export class Failure extends Error {
  constructor(
    message: string,
    readonly limited: boolean,
    /** How long until the refused usage window resets, when Claude Code reported one. */
    readonly retryAfterMs?: number,
    /** The rejected usage window Claude Code reported, as JSON, so plugins can read it without parsing the message. */
    readonly body?: string,
  ) {
    super(message)
  }
}

// Keep request-local diagnostics until the terminal result. A usage warning alone
// is not a failed request, and Claude Code owns any retries before this result.
export function make() {
  let code: SDKAssistantMessageError | undefined
  let rejected: SDKRateLimitInfo | undefined
  return (message: SDKMessage): Failure | undefined => {
    if (message.type === "rate_limit_event") {
      rejected = message.rate_limit_info.status === "rejected" ? message.rate_limit_info : undefined
    }
    if (message.type === "assistant" && message.parent_tool_use_id === null && message.error) code = message.error
    if (message.type !== "result") return

    const status = message.subtype === "success" ? (message.api_error_status ?? undefined) : undefined
    const httpError = status !== undefined && status >= 400
    if (message.subtype === "success" && !message.is_error && !httpError) return
    const result = (message.subtype === "success" ? message.result : message.errors.join("\n")).replaceAll(
      "Please run /login",
      "Run `claude auth login` in a terminal",
    )
    const failure =
      status !== undefined && status >= 500
        ? (status === 529 ? "Anthropic is overloaded (529)." : `Anthropic returned HTTP ${status}.`) +
          " Claude Code exhausted its retries. Try again shortly."
        : result
    const limited = code === "rate_limit" || (rejected !== undefined && status === 429)
    const window = rejected?.rateLimitType?.replaceAll("_", " ")
    const limit =
      limited && !failure ? `Claude Code subscription limit reached${window ? ` (${window})` : ""}.` : failure
    // Claude Code's own limit text gives the reset in local time, so a UTC timestamp
    // here reads as a different hour for the same instant.
    const reset =
      limited && rejected?.resetsAt
        ? ` Resets at ${new Date(rejected.resetsAt * 1000).toLocaleString(undefined, { timeZoneName: "short" })}.`
        : ""
    const text = limit + reset
    const retryAfterMs =
      limited && rejected?.resetsAt ? Math.max(0, Math.ceil(rejected.resetsAt * 1000 - Date.now())) : undefined

    const body = limited && rejected ? JSON.stringify(rejected) : undefined

    if (text) return new Failure(text, limited, retryAfterMs, body)
    if (status) return new Failure(`Claude Code could not finish its reply (HTTP ${status})`, limited)
    return new Failure("Claude Code could not finish its reply", limited)
  }
}
