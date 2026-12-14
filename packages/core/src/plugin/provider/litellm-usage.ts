export * as LiteLLMUsage from "./litellm-usage.js"

import { Money } from "@opencode/schema/money"
import { Model } from "@opencode/schema/model"
import { Provider } from "@opencode/schema/provider"
import type { UsageLimits } from "@opencode/schema/usage-limits"
import { Effect, Option, Schema } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { App } from "../../app.js"

const Amount = Schema.optional(Schema.NullOr(Schema.Number))
const Text = Schema.optional(Schema.NullOr(Schema.String))
// A key keeps its soft budget in its linked budget row rather than beside its spend.
const Budget = {
  spend: Amount,
  max_budget: Amount,
  soft_budget: Amount,
  budget_reset_at: Text,
  litellm_budget_table: Schema.optional(Schema.NullOr(Schema.Struct({ soft_budget: Amount }))),
}
const KeyInfo = Schema.Struct({
  info: Schema.Struct({
    ...Budget,
    key_alias: Text,
    user_id: Text,
    team_id: Text,
    model_max_budget: Schema.optional(
      Schema.NullOr(Schema.Record(Schema.String, Schema.Struct({ budget_limit: Amount, time_period: Text }))),
    ),
    model_spend: Schema.optional(Schema.NullOr(Schema.Record(Schema.String, Schema.Number))),
  }),
})
const UserInfo = Schema.Struct({
  user_info: Schema.optional(Schema.NullOr(Schema.Struct({ ...Budget, user_email: Text }))),
})
const TeamInfo = Schema.Struct({ team_info: Schema.Struct({ ...Budget, team_alias: Text }) })

/**
 * What a LiteLLM key reports about itself, its user and its team. Any key may read its own `/key/info`; a proxy that
 * refuses a key its user's or team's info leaves those out. Spend is written in batches, so it can trail by a minute.
 */
export function read(
  http: HttpClient.HttpClient,
  root: string,
  auth: { readonly apiKey: string | undefined; readonly headers: Readonly<Record<string, string>> },
  app: App.Info,
) {
  const get = <S extends Schema.Top>(path: string, params: Record<string, string>, schema: S) =>
    HttpClient.filterStatusOk(http)
      .execute(
        HttpClientRequest.get(`${root}${path}`).pipe(
          HttpClientRequest.setUrlParams(params),
          HttpClientRequest.acceptJson,
          HttpClientRequest.setHeader("User-Agent", App.useragent(app)),
          HttpClientRequest.setHeaders(auth.headers),
          (request) => (auth.apiKey ? HttpClientRequest.bearerToken(request, auth.apiKey) : request),
        ),
      )
      .pipe(Effect.flatMap(HttpClientResponse.schemaBodyJson(schema)), Effect.timeout("10 seconds"))

  return Effect.gen(function* () {
    const key = (yield* get("/key/info", {}, KeyInfo)).info
    const [user, team] = yield* Effect.all(
      [
        key.user_id ? get("/user/info", { user_id: key.user_id }, UserInfo).pipe(Effect.option) : Effect.succeedNone,
        key.team_id ? get("/team/info", { team_id: key.team_id }, TeamInfo).pipe(Effect.option) : Effect.succeedNone,
      ],
      { concurrency: 2 },
    )
    const owner = Option.getOrUndefined(user)?.user_info
    const group = Option.getOrUndefined(team)?.team_info
    const teamName = group?.team_alias ?? key.team_id ?? undefined
    const limits: UsageLimits.Limit[] = [
      limit("key", key.key_alias ? `Key ${key.key_alias}` : "This key", key, { scope: "you" }),
      ...(owner && typeof owner.max_budget === "number" ? [limit("user", "You", owner, { scope: "you" })] : []),
      ...(group && typeof group.max_budget === "number"
        ? [
            limit("team", `Team ${teamName}`, group, {
              scope: "shared",
              sharedWith: `the ${teamName} team`,
            }),
          ]
        : []),
      ...Object.entries(key.model_max_budget ?? {}).flatMap(([model, budget]) =>
        typeof budget.budget_limit === "number"
          ? [
              {
                id: `model:${model}`,
                name: `${model} budget`,
                scope: "you" as const,
                amount: money(key.model_spend?.[model] ?? 0, budget.budget_limit),
                limited: (key.model_spend?.[model] ?? 0) >= budget.budget_limit,
                models: [{ providerID: Provider.ID.make("litellm"), modelID: Model.ID.make(model), name: model }],
              },
            ]
          : [],
      ),
    ]
    const label = [owner?.user_email ?? key.user_id, teamName].filter(Boolean).join(" · ")
    return [
      {
        id: "litellm",
        providers: [Provider.ID.make("litellm")],
        name: "LiteLLM",
        ...(label ? { label } : {}),
        url: `${root}/ui`,
        checkedAt: Date.now(),
        limits,
      },
    ] satisfies UsageLimits.Account[]
  })
}

function limit(
  id: string,
  name: string,
  budget: {
    spend?: number | null
    max_budget?: number | null
    soft_budget?: number | null
    budget_reset_at?: string | null
    litellm_budget_table?: { soft_budget?: number | null } | null
  },
  scope: Pick<UsageLimits.Limit, "scope" | "sharedWith">,
): UsageLimits.Limit {
  const spent = budget.spend ?? 0
  const cap = budget.max_budget ?? undefined
  const soft = budget.soft_budget ?? budget.litellm_budget_table?.soft_budget
  const resetsAt = budget.budget_reset_at ? Date.parse(budget.budget_reset_at) : NaN
  return {
    id,
    name,
    ...scope,
    amount: money(spent, cap),
    limited: cap !== undefined && spent >= cap,
    ...(typeof soft === "number" && spent >= soft ? { warning: true } : {}),
    ...(Number.isFinite(resetsAt) ? { resetsAt } : {}),
  }
}

function money(spent: number, cap: number | undefined) {
  return {
    kind: "money" as const,
    spent: Money.USD.make(spent),
    ...(cap === undefined ? {} : { limit: Money.USD.make(cap) }),
  }
}
