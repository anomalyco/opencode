export * as OpenAIUsage from "./openai-usage.js"

import { Provider } from "@opencode/schema/provider"
import { Effect, Schema } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import type { Credential } from "../../credential.js"
import type { UsageAccounts } from "../../usage-accounts.js"

const Window = Schema.Struct({
  used_percent: Schema.Finite,
  limit_window_seconds: Schema.Finite,
  reset_at: Schema.Finite,
})
const Usage = Schema.Struct({
  plan_type: Schema.optional(Schema.String),
  rate_limit: Schema.NullOr(
    Schema.Struct({
      primary_window: Schema.NullOr(Window),
      secondary_window: Schema.optional(Schema.NullOr(Window)),
      limit_reached: Schema.Boolean,
    }),
  ),
})

export const read = Effect.fn("OpenAIUsage.read")(function* (
  client: HttpClient.HttpClient,
  credential: Credential.OAuth,
) {
  const account = credential.metadata?.accountID
  const request = HttpClientRequest.get("https://chatgpt.com/backend-api/wham/usage").pipe(
    HttpClientRequest.acceptJson,
    HttpClientRequest.bearerToken(credential.access),
    (req) => (typeof account === "string" ? HttpClientRequest.setHeader(req, "ChatGPT-Account-Id", account) : req),
  )
  const response = yield* HttpClient.filterStatusOk(client).execute(request)
  return accounts(yield* HttpClientResponse.schemaBodyJson(Usage)(response))
})

export function accounts(info: typeof Usage.Type): UsageAccounts.Account[] {
  const rate = info.rate_limit
  if (!rate) return []
  // A weekly-only plan reports its week as the primary window.
  const windows = [rate.primary_window, rate.secondary_window].filter((w) => w != null)
  if (!windows.length) return []
  const peak = Math.max(...windows.map((w) => w.used_percent))
  const plan = info.plan_type?.replaceAll("_", " ").replace(/\b\w/g, (letter) => letter.toUpperCase())
  return [
    {
      id: "openai",
      providers: [Provider.ID.openai],
      name: plan ? `ChatGPT ${plan}` : "ChatGPT",
      url: "https://chatgpt.com/codex/settings/usage",
      checkedAt: Date.now(),
      limits: windows.map((w) => {
        const hours = w.limit_window_seconds / 3600
        return {
          id: `${w.limit_window_seconds}s`,
          name: hours === 168 ? "Weekly" : hours === 24 ? "Daily" : `${hours}-hour`,
          scope: "you",
          amount: { kind: "percent", percent: Math.min(100, Math.max(0, w.used_percent)) },
          limited: rate.limit_reached && w.used_percent === peak,
          window: w.limit_window_seconds * 1000,
          resetsAt: w.reset_at * 1000,
        }
      }),
    },
  ]
}
