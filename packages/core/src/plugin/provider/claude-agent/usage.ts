export * as ClaudeUsage from "./usage.js"

import type { Context } from "@opencode/plugin/effect/plugin"
import { Model } from "@opencode/schema/model"
import { Effect } from "effect"
import type { UsageAccounts } from "../../../usage-accounts.js"
import type { ClaudeIO } from "./claude/io.js"
import { ClaudeProbe } from "./claude/probe.js"
import { ClaudeQueryOptions } from "./claude/query-options.js"
import { ClaudeProvider } from "./provider.js"

export const read = Effect.fn("ClaudeUsage.read")(function* (ctx: Context, io: ClaudeIO.Interface) {
  const executable = io.which()
  if (!executable || !(yield* ctx.integration.connection.active(ClaudeProvider.ID))) return []
  const connection = ClaudeQueryOptions.withoutDefaultFolder(yield* ClaudeProvider.connection(ctx), io)
  return yield* ClaudeProbe.withQuery(ClaudeQueryOptions.base({ executable, io, connection }), (query) =>
    Effect.tryPromise(async (): Promise<UsageAccounts.Account[]> => {
      const init = await query.initializationResult()
      if (!ClaudeProbe.isLoggedIn(init.account)) return []
      // The SDK owns the login. Skip its seven-day scan of local conversation files.
      const usage = await query.usage_EXPERIMENTAL_MAY_CHANGE_DO_NOT_RELY_ON_THIS_API_YET({ skipBehaviors: true })
      const rate = usage.rate_limits
      if (!rate) return []
      const limits: UsageAccounts.Limit[] = []
      const add = (id: string, name: string, meter: typeof rate.five_hour, family?: string) => {
        if (meter?.utilization == null) return
        const resetsAt = meter.resets_at ? Date.parse(meter.resets_at) : NaN
        const percent = Math.max(0, Math.min(100, meter.utilization))
        limits.push({
          id,
          name,
          scope: "you",
          amount: { kind: "percent", percent },
          limited: percent >= 100,
          window: (id === "five_hour" ? 5 : 168) * 3_600_000,
          ...(Number.isFinite(resetsAt) ? { resetsAt } : {}),
          ...(family
            ? {
                models: init.models
                  .filter((model) => model.displayName.toLowerCase().includes(family.toLowerCase()))
                  .map((model) => ({
                    providerID: ClaudeProvider.ID,
                    modelID: Model.ID.make(model.value),
                    name: model.displayName,
                  })),
              }
            : {}),
        })
      }
      add("five_hour", "5-hour", rate.five_hour)
      add("seven_day", "Weekly", rate.seven_day)
      add("seven_day_oauth_apps", "Weekly · OAuth apps", rate.seven_day_oauth_apps)
      add("seven_day_opus", "Weekly · Opus", rate.seven_day_opus, "Opus")
      add("seven_day_sonnet", "Weekly · Sonnet", rate.seven_day_sonnet, "Sonnet")
      for (const meter of rate.model_scoped ?? []) {
        add(`model:${meter.display_name}`, `Weekly · ${meter.display_name}`, meter, meter.display_name)
      }
      if (!limits.length) return []
      return [
        {
          id: ClaudeProvider.ID,
          providers: [ClaudeProvider.ID],
          name: init.account.subscriptionType || "Claude",
          url: "https://claude.ai/settings/usage",
          checkedAt: Date.now(),
          limits,
        },
      ]
    }),
  )
})
