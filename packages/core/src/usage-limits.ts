export * as UsageLimits from "./usage-limits.js"

import { Model } from "@opencode/schema/model"
import { Money } from "@opencode/schema/money"
import { Provider } from "@opencode/schema/provider"
import { UsageLimits } from "@opencode/schema/usage-limits"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { httpClient } from "@opencode/util/effect/app-node-platform"
import { Clock, Context, Duration, Effect, Exit, Layer, Option, Schema } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { App } from "./app.js"
import { ConsoleAccess } from "./console-access.js"
import type { Credential } from "./credential.js"
import { Integration } from "./integration.js"
import {
  googleAIPlanIntegrationID,
  googleAIPlanModels,
  googleAIPlanUserAgent,
} from "./plugin/provider/google-ai-plan.js"

export const Info = UsageLimits.Info
export type Info = UsageLimits.Info

const GOOGLE_USAGE_URL = "https://generativelanguage.googleapis.com/v1alpha:getUsagePerUserQuota"
const GOOGLE_CACHE_TTL_MS = 60_000

export class UnavailableError extends Schema.TaggedError<UnavailableError>()("UsageLimits.UnavailableError", {
  message: Schema.String,
}) {}

export interface Interface {
  /** The usage limits of the connected plans and OpenCode Console workspace for this location, if any. */
  readonly get: () => Effect.Effect<Info | undefined, UnavailableError>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/UsageLimits") {}

export const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const integrations = yield* Integration.Service
    const http = yield* HttpClient.HttpClient
    const app = yield* Effect.serviceOption(App.Service)
    const userAgent = googleAIPlanUserAgent(Option.isSome(app) ? app.value.version : "0.0.0")
    let googleCache: { readonly key: string; readonly value: UsageLimits.Google; readonly expiresAt: number } | undefined

    const readConsole = Effect.fn("UsageLimits.readConsole")(function* () {
      const connection = yield* integrations.connection.active(Integration.ID.make("opencode"))
      if (!connection) return undefined
      const credential = yield* integrations.connection
        .resolve(connection)
        .pipe(Effect.mapError((error) => new UnavailableError({ message: error.message })))
      if (!credential || credential.type === "external") return undefined
      const workspaceID = credential.metadata?.orgID
      if (typeof workspaceID !== "string") return undefined
      const server = ConsoleAccess.server(credential)
      const [budgets, go] = yield* Effect.all(
        [readBudgets(http, server, credential), readGo(http, server, credential, workspaceID)],
        { concurrency: 2 },
      ).pipe(
        Effect.timeoutOrElse({
          duration: Duration.seconds(15),
          orElse: () => Effect.fail(new UnavailableError({ message: "OpenCode Console usage limits timed out" })),
        }),
      )
      return {
        workspace: {
          id: workspaceID,
          ...(typeof credential.metadata?.orgName === "string" ? { name: credential.metadata.orgName } : {}),
          usageURL: `${server}/${workspaceID}/activity/overview`,
        },
        ...(go === undefined ? {} : { go }),
        budgets,
      }
    })

    const readGooglePlan = Effect.fn("UsageLimits.readGoogle")(function* () {
      const connection = yield* integrations.connection.active(googleAIPlanIntegrationID)
      if (!connection) {
        googleCache = undefined
        return undefined
      }
      const credential = yield* integrations.connection
        .resolve(connection)
        .pipe(Effect.orElseSucceed(() => undefined))
      if (!credential || credential.type !== "oauth") return { status: "unavailable" as const }
      const now = yield* Clock.currentTimeMillis
      const key = `${connection.type === "credential" ? connection.id : connection.name}:${credential.access}`
      if (googleCache && googleCache.key === key && now < googleCache.expiresAt) return googleCache.value
      const value = yield* readGoogle(http, credential.access, userAgent)
      if (value.status === "available") googleCache = { key, value, expiresAt: now + GOOGLE_CACHE_TTL_MS }
      return value
    })

    const get = Effect.fn("UsageLimits.get")(function* () {
      const [consoleExit, google] = yield* Effect.all([Effect.exit(readConsole()), readGooglePlan()], {
        concurrency: 2,
      })
      if (Exit.isFailure(consoleExit)) {
        // Keep Google usage visible when Console is down; only propagate Console's error when nothing else succeeded.
        if (google?.status === "available") return { budgets: [], google }
        return yield* consoleExit
      }
      const consoleInfo = consoleExit.value
      if (!consoleInfo && !google) return undefined
      return {
        ...(consoleInfo ?? { budgets: [] }),
        ...(google === undefined ? {} : { google }),
      }
    })

    return Service.of({ get })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Integration.node, App.node, httpClient],
})

// One budget as `GET /api/policies/current-budgets` describes it.
const ConsoleBudget = Schema.Struct({
  ruleID: Schema.String,
  limitDollars: Schema.Finite,
  spentDollars: Schema.Finite,
  scope: UsageLimits.Budget.fields.scope,
  per: UsageLimits.Budget.fields.per,
  coverage: UsageLimits.Budget.fields.coverage,
  models: Schema.Array(
    Schema.Struct({
      providerID: Schema.String,
      modelID: Schema.String,
      name: Schema.String,
      spentDollars: Schema.optional(Schema.Finite),
    }),
  ),
  vendors: Schema.Array(Schema.Struct({ id: Schema.String, name: Schema.String })),
  inputPriceAtLeast: Schema.optional(Schema.Finite),
  picked: Schema.Boolean,
  shared: Schema.Boolean,
  resetsAt: Schema.DateFromString,
})

const GoMeter = Schema.Struct({
  status: Schema.Literals(["ok", "rate-limited"]),
  percent: Schema.Finite,
  resetsAt: Schema.DateFromString,
})
const GoUsage = Schema.Struct({ usage: Schema.Struct({ rolling: GoMeter, weekly: GoMeter, monthly: GoMeter }) })

const GoogleUsage = Schema.Struct({
  remainingPercentage: Schema.optional(Schema.Finite),
  resetTime: Schema.optional(Schema.String),
  modelUsages: Schema.optional(
    Schema.Array(
      Schema.Struct({
        modelId: Schema.optional(Schema.String),
        usedPercentage: Schema.optional(Schema.Finite),
      }),
    ),
  ),
})

/** Every budget covering the member. Console refuses a service account's key with 403, and it has no budgets. */
function readBudgets(http: HttpClient.HttpClient, server: string, credential: Credential.Key | Credential.OAuth) {
  return ConsoleAccess.request(http, {
    url: `${server}/api/policies/current-budgets`,
    headers: ConsoleAccess.headers(credential),
  }).pipe(
    Effect.flatMap((response) =>
      response.status === 403
        ? Effect.succeed([])
        : HttpClientResponse.filterStatusOk(response).pipe(
            Effect.flatMap(HttpClientResponse.schemaBodyJson(Schema.Array(ConsoleBudget))),
            Effect.map((budgets) =>
              budgets.map((budget) => ({
                id: budget.ruleID,
                limit: Money.USD.make(budget.limitDollars),
                spent: Money.USD.make(budget.spentDollars),
                scope: budget.scope,
                per: budget.per,
                coverage: budget.coverage,
                models: budget.models.map((model) => ({
                  providerID: Provider.ID.make(model.providerID),
                  modelID: Model.ID.make(model.modelID),
                  name: model.name,
                  ...(model.spentDollars === undefined ? {} : { spent: Money.USD.make(model.spentDollars) }),
                })),
                vendors: budget.vendors.map((vendor) => vendor.name),
                ...(budget.inputPriceAtLeast === undefined
                  ? {}
                  : { inputPriceAtLeast: Money.USDPerMillionTokens.make(budget.inputPriceAtLeast) }),
                picked: budget.picked,
                shared: budget.shared,
                resetsAt: budget.resetsAt.getTime(),
              })),
            ),
          ),
    ),
    Effect.scoped,
    Effect.mapError(
      (error) => new UnavailableError({ message: `OpenCode Console budgets are unavailable: ${error.message}` }),
    ),
  )
}

/**
 * The Go allowance, from the inference API that shares the Console's origin. Go refuses (403) a workspace the member
 * doesn't subscribe to Go in, which has no allowance to show.
 */
function readGo(
  http: HttpClient.HttpClient,
  server: string,
  credential: Credential.Key | Credential.OAuth,
  workspaceID: string,
) {
  return HttpClient.withScope(http)
    .execute(
      HttpClientRequest.get(`${new URL(server).origin}/zen/go/v1/usage`).pipe(
        HttpClientRequest.acceptJson,
        HttpClientRequest.bearerToken(credential.type === "oauth" ? credential.access : credential.key),
        HttpClientRequest.setHeader("x-opencode-org-id", workspaceID),
      ),
    )
    .pipe(
      Effect.flatMap((response) =>
        response.status === 403
          ? Effect.succeed(undefined)
          : HttpClientResponse.filterStatusOk(response).pipe(
              Effect.flatMap(HttpClientResponse.schemaBodyJson(GoUsage)),
              Effect.map((body) => ({
                rolling: meter(body.usage.rolling),
                weekly: meter(body.usage.weekly),
                monthly: meter(body.usage.monthly),
              })),
            ),
      ),
      Effect.scoped,
      Effect.mapError(
        (error) => new UnavailableError({ message: `OpenCode Go usage is unavailable: ${error.message}` }),
      ),
    )
}

/**
 * Account-level Google AI Ultra pooled monthly allowance. Uses the OAuth Bearer token with no DPoP header, and falls
 * back to `unavailable` on empty bodies or failures so it never renders 0%/100% or disrupts other usage data.
 */
function readGoogle(http: HttpClient.HttpClient, accessToken: string, userAgent: string) {
  return HttpClient.withScope(http)
    .execute(
      HttpClientRequest.get(GOOGLE_USAGE_URL).pipe(
        HttpClientRequest.acceptJson,
        HttpClientRequest.bearerToken(accessToken),
        HttpClientRequest.setHeader("user-agent", userAgent),
      ),
    )
    .pipe(
      Effect.flatMap(HttpClientResponse.filterStatusOk),
      Effect.flatMap(HttpClientResponse.schemaBodyJson(GoogleUsage)),
      Effect.map((body): UsageLimits.Google => {
        if (body.remainingPercentage === undefined) return { status: "unavailable" }
        const remainingPercent = roundPercent(body.remainingPercentage)
        const usedPercent = roundPercent(100 - remainingPercent)
        const parsedReset = body.resetTime ? Date.parse(body.resetTime) : Number.NaN
        const resetsAt = Number.isNaN(parsedReset) ? undefined : parsedReset
        const models =
          usedPercent > 0
            ? (body.modelUsages ?? [])
                .flatMap((item) => {
                  if (!item.modelId || item.usedPercentage === undefined) return []
                  return [
                    {
                      modelID: Model.ID.make(item.modelId),
                      name: googleAIPlanModels[item.modelId] ?? item.modelId,
                      percent: roundPercent(item.usedPercentage),
                    },
                  ]
                })
                .toSorted((a, b) => b.percent - a.percent)
            : []
        return {
          status: "available",
          usedPercent,
          remainingPercent,
          ...(resetsAt === undefined ? {} : { resetsAt }),
          models,
        }
      }),
      Effect.scoped,
      Effect.timeout(Duration.seconds(5)),
      Effect.orElseSucceed((): UsageLimits.Google => ({ status: "unavailable" })),
    )
}

function roundPercent(value: number) {
  return Math.min(100, Math.max(0, Math.round(value * 10) / 10))
}

function meter(value: typeof GoMeter.Type) {
  return { percent: value.percent, limited: value.status === "rate-limited", resetsAt: value.resetsAt.getTime() }
}