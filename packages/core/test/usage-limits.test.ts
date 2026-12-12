import { expect } from "bun:test"
import { App } from "@opencode/core/app"
import { Credential } from "@opencode/core/credential"
import { Integration } from "@opencode/core/integration"
import { UsageLimits } from "@opencode/core/usage-limits"
import { Model } from "@opencode/schema/model"
import { Money } from "@opencode/schema/money"
import { Provider } from "@opencode/schema/provider"
import { Duration, Effect, Exit, Layer } from "effect"
import { HttpClient, type HttpClientRequest, HttpClientResponse } from "effect/http"
import { TestClock } from "effect/testing"
import { testEffect } from "./lib/effect"

const it = testEffect(Layer.empty)

const unused = () => Effect.die("unused")

const signedIn = Credential.OAuth.make({
  type: "oauth",
  methodID: Integration.MethodID.make("device"),
  access: "console-access",
  refresh: "console-refresh",
  expires: 1,
  metadata: { server: "https://dev.opencode.ai/console", orgID: "wrk_anomaly", orgName: "Anomaly" },
})

const googleSignedIn = Credential.OAuth.make({
  type: "oauth",
  methodID: Integration.MethodID.make("google"),
  access: "google-access",
  refresh: "google-refresh",
  expires: 1,
  metadata: { email: "dev@example.com", sub: "sub_1" },
})

const budget = {
  policyID: "policy_engineering",
  ruleID: "rule_astra",
  limitDollars: 20,
  spentDollars: 15,
  scope: "each",
  per: "model",
  modelCount: 1,
  coverage: "models",
  models: [
    {
      providerID: "opencode",
      connectionID: "conn_managed",
      modelID: "gpt-6-astra",
      name: "GPT-6 Astra",
      spentDollars: 15,
    },
  ],
  vendors: [{ id: "openai", name: "OpenAI" }],
  inputPriceAtLeast: 3,
  picked: false,
  shared: false,
  resetsAt: "2026-11-01T00:00:00.000Z",
}

const meter = (status: string, percent: number) => ({ status, percent, resetsAt: "2026-10-24T17:00:00.000Z" })

type Connections = {
  readonly opencode?: Credential.Value
  readonly google?: Credential.Value
}

/** Builds a UsageLimits layer for a location with the given active Console and/or Google credentials. */
const layerFor = (
  connections: Connections | (() => Connections),
  respond: (url: string) => Response,
  requests: HttpClientRequest.HttpClientRequest[] = [],
) => {
  const current = () => (typeof connections === "function" ? connections() : connections)
  return UsageLimits.layer.pipe(
    Layer.provide(
      Layer.mergeAll(
        Layer.mock(Integration.Service, {
          revision: () => 0,
          get: unused,
          connection: {
            active: (id) => {
              const active = current()
              if (id === Integration.ID.make("opencode") && active.opencode)
                return Effect.succeed({
                  type: "credential" as const,
                  id: Credential.ID.make("console"),
                  label: "Anomaly",
                  method: "oauth" as const,
                })
              if (id === Integration.ID.make("google-ai-plan") && active.google)
                return Effect.succeed({
                  type: "credential" as const,
                  id: Credential.ID.make("google"),
                  label: "dev@example.com",
                  method: "oauth" as const,
                })
              return Effect.succeed(undefined)
            },
            resolve: (connection) => {
              const active = current()
              if (connection.type === "credential" && connection.id === Credential.ID.make("google"))
                return Effect.succeed(active.google)
              return Effect.succeed(active.opencode)
            },
            key: unused,
            external: unused,
            activate: unused,
            remove: unused,
            status: unused,
          },
          oauth: { connect: unused, status: unused, complete: unused, cancel: unused },
          command: { connect: unused, status: unused, cancel: unused },
        }),
        Layer.succeed(App.Service, { name: "opencode", version: "2.5.1", channel: "latest" }),
        Layer.succeed(
          HttpClient.HttpClient,
          HttpClient.make((request: HttpClientRequest.HttpClientRequest) =>
            Effect.sync(() => {
              requests.push(request)
              return HttpClientResponse.fromWeb(request, respond(request.url))
            }),
          ),
        ),
      ),
    ),
  )
}

/** Reads usage limits for a location whose active OpenCode Console connection resolves to `credential`. */
const read = (
  credential: Credential.Value | undefined,
  respond: (url: string) => Response,
  requests: HttpClientRequest.HttpClientRequest[] = [],
) =>
  Effect.flatMap(UsageLimits.Service, (limits) => limits.get()).pipe(
    Effect.provide(layerFor({ opencode: credential }, respond, requests)),
  )

it.effect("reads the member's Go allowance and budgets from the Console they signed in to", () =>
  Effect.gen(function* () {
    const requests: HttpClientRequest.HttpClientRequest[] = []
    const limits = yield* read(
      signedIn,
      (url) =>
        url.endsWith("/zen/go/v1/usage")
          ? Response.json({
              usage: { rolling: meter("ok", 42), weekly: meter("ok", 18), monthly: meter("rate-limited", 100) },
            })
          : Response.json([budget]),
      requests,
    )

    expect(limits).toEqual({
      workspace: {
        id: "wrk_anomaly",
        name: "Anomaly",
        usageURL: "https://dev.opencode.ai/console/wrk_anomaly/activity/overview",
      },
      go: {
        rolling: { percent: 42, limited: false, resetsAt: Date.parse("2026-10-24T17:00:00.000Z") },
        weekly: { percent: 18, limited: false, resetsAt: Date.parse("2026-10-24T17:00:00.000Z") },
        monthly: { percent: 100, limited: true, resetsAt: Date.parse("2026-10-24T17:00:00.000Z") },
      },
      budgets: [
        {
          id: "rule_astra",
          limit: Money.USD.make(20),
          spent: Money.USD.make(15),
          scope: "each",
          per: "model",
          coverage: "models",
          models: [
            {
              providerID: Provider.ID.make("opencode"),
              modelID: Model.ID.make("gpt-6-astra"),
              name: "GPT-6 Astra",
              spent: Money.USD.make(15),
            },
          ],
          vendors: ["OpenAI"],
          inputPriceAtLeast: Money.USDPerMillionTokens.make(3),
          picked: false,
          shared: false,
          resetsAt: Date.parse("2026-11-01T00:00:00.000Z"),
        },
      ],
    })
    // Console reads the workspace from x-org-id; inference, which serves Go, from x-opencode-org-id.
    expect(
      requests
        .map((request) => ({
          url: request.url,
          authorization: request.headers.authorization,
          workspace: Object.entries(request.headers).filter(([name]) => name.endsWith("org-id")),
        }))
        .toSorted((a, b) => a.url.localeCompare(b.url)),
    ).toEqual([
      {
        url: "https://dev.opencode.ai/console/api/policies/current-budgets",
        authorization: "Bearer console-access",
        workspace: [["x-org-id", "wrk_anomaly"]],
      },
      {
        url: "https://dev.opencode.ai/zen/go/v1/usage",
        authorization: "Bearer console-access",
        workspace: [["x-opencode-org-id", "wrk_anomaly"]],
      },
    ])
  }),
)

it.effect("has no Go allowance or budgets to show where Console refuses them", () =>
  Effect.gen(function* () {
    // Go refuses a workspace without the member's subscription; Console refuses budgets to a service account's key.
    const limits = yield* read(signedIn, () => Response.json({ type: "error" }, { status: 403 }))

    expect(limits).toEqual({
      workspace: {
        id: "wrk_anomaly",
        name: "Anomaly",
        usageURL: "https://dev.opencode.ai/console/wrk_anomaly/activity/overview",
      },
      budgets: [],
    })
  }),
)

it.effect("has nothing to show for a location that isn't signed in to any plan or Console", () =>
  Effect.gen(function* () {
    expect(yield* read(undefined, () => Response.json([budget]))).toBeUndefined()
  }),
)

it.effect("reports a Console that can't answer as unavailable", () =>
  Effect.gen(function* () {
    // Go has nothing to show, so only the Console's failure can fail the read.
    const exit = yield* read(signedIn, (url) =>
      url.endsWith("/current-budgets")
        ? new Response("upstream down", { status: 502 })
        : Response.json({ type: "error" }, { status: 403 }),
    ).pipe(Effect.exit)

    expect(Exit.isFailure(exit) && Exit.findErrorOption(exit)).toMatchObject({
      value: { _tag: "UsageLimits.UnavailableError" },
    })
  }),
)

it.effect("reads the Google AI Ultra monthly allowance with Bearer auth and no DPoP header", () =>
  Effect.gen(function* () {
    const requests: HttpClientRequest.HttpClientRequest[] = []
    const limits = yield* Effect.flatMap(UsageLimits.Service, (service) => service.get()).pipe(
      Effect.provide(
        layerFor(
          { google: googleSignedIn },
          () =>
            Response.json({
              remainingPercentage: 94.9,
              resetTime: "2027-01-01T08:00:00Z",
              modelUsages: [
                { modelId: "gemini-4-hydrogen", usedPercentage: 30.0 },
                { modelId: "gemini-4-neon", usedPercentage: 70.0 },
              ],
            }),
          requests,
        ),
      ),
    )

    expect(limits).toEqual({
      budgets: [],
      google: {
        status: "available",
        usedPercent: 5.1,
        remainingPercent: 94.9,
        resetsAt: Date.parse("2027-01-01T08:00:00Z"),
        models: [
          { modelID: Model.ID.make("gemini-4-neon"), name: "Gemini 4 Neon", percent: 70 },
          { modelID: Model.ID.make("gemini-4-hydrogen"), name: "Gemini 4 Hydrogen", percent: 30 },
        ],
      },
    })
    expect(requests).toHaveLength(1)
    expect(requests[0].url).toBe("https://generativelanguage.googleapis.com/v1alpha:getUsagePerUserQuota")
    expect(requests[0].headers.authorization).toBe("Bearer google-access")
    expect(requests[0].headers["user-agent"]).toBe("opencode/2.5.1")
    expect(requests[0].headers.dpop).toBeUndefined()
  }),
)

it.effect("omits Google per-model breakdown when overall usage is 0%", () =>
  Effect.gen(function* () {
    const limits = yield* Effect.flatMap(UsageLimits.Service, (service) => service.get()).pipe(
      Effect.provide(
        layerFor({ google: googleSignedIn }, () =>
          Response.json({
            remainingPercentage: 100.0,
            resetTime: "2027-01-01T08:00:00Z",
            modelUsages: [{ modelId: "gemini-4-neon", usedPercentage: 100 }],
          }),
        ),
      ),
    )

    expect(limits?.google).toEqual({
      status: "available",
      usedPercent: 0,
      remainingPercent: 100,
      resetsAt: Date.parse("2027-01-01T08:00:00Z"),
      models: [],
    })
  }),
)

it.effect("falls back to unavailable on empty Google responses or errors without breaking Console usage", () =>
  Effect.gen(function* () {
    const empty = yield* Effect.flatMap(UsageLimits.Service, (service) => service.get()).pipe(
      Effect.provide(
        layerFor({ opencode: signedIn, google: googleSignedIn }, (url) =>
          url.includes("getUsagePerUserQuota")
            ? Response.json({})
            : Response.json({ type: "error" }, { status: 403 }),
        ),
      ),
    )
    expect(empty).toEqual({
      workspace: {
        id: "wrk_anomaly",
        name: "Anomaly",
        usageURL: "https://dev.opencode.ai/console/wrk_anomaly/activity/overview",
      },
      budgets: [],
      google: { status: "unavailable" },
    })

    const failed = yield* Effect.flatMap(UsageLimits.Service, (service) => service.get()).pipe(
      Effect.provide(layerFor({ google: googleSignedIn }, () => new Response("boom", { status: 503 }))),
    )
    expect(failed).toEqual({ budgets: [], google: { status: "unavailable" } })

    // When both are connected and Console fails, Google usage still returns instead of failing the whole request.
    const consoleDown = yield* Effect.flatMap(UsageLimits.Service, (service) => service.get()).pipe(
      Effect.provide(
        layerFor({ opencode: signedIn, google: googleSignedIn }, (url) =>
          url.includes("getUsagePerUserQuota")
            ? Response.json({ remainingPercentage: 75 })
            : new Response("upstream down", { status: 502 }),
        ),
      ),
    )
    expect(consoleDown).toEqual({
      budgets: [],
      google: { status: "available", usedPercent: 25, remainingPercent: 75, models: [] },
    })
  }),
)

it.effect("caches successful Google usage responses for 60 seconds and retries unavailable responses", () =>
  Effect.gen(function* () {
    const requests: HttpClientRequest.HttpClientRequest[] = []
    let remaining = 80
    let fail = true
    let active: Connections = { google: googleSignedIn }

    yield* Effect.gen(function* () {
      const limits = yield* UsageLimits.Service
      // Unavailable response is not cached.
      expect((yield* limits.get())?.google).toEqual({ status: "unavailable" })
      expect(requests).toHaveLength(1)

      fail = false
      expect((yield* limits.get())?.google).toMatchObject({ status: "available", usedPercent: 20, remainingPercent: 80 })
      expect(requests).toHaveLength(2)

      // Within 60s, the cached response is reused without hitting Google again.
      remaining = 50
      yield* TestClock.adjust(Duration.seconds(30))
      expect((yield* limits.get())?.google).toMatchObject({ status: "available", usedPercent: 20, remainingPercent: 80 })
      expect(requests).toHaveLength(2)

      // Past 60s, it fetches fresh usage.
      yield* TestClock.adjust(Duration.seconds(31))
      expect((yield* limits.get())?.google).toMatchObject({ status: "available", usedPercent: 50, remainingPercent: 50 })
      expect(requests).toHaveLength(3)

      // Switching credentials bypasses the cache immediately.
      remaining = 10
      active = {
        google: Credential.OAuth.make({
          ...googleSignedIn,
          access: "google-access-2",
        }),
      }
      expect((yield* limits.get())?.google).toMatchObject({ status: "available", usedPercent: 90, remainingPercent: 10 })
      expect(requests).toHaveLength(4)
    }).pipe(
      Effect.provide(
        layerFor(
          () => active,
          () => (fail ? new Response("unavailable", { status: 503 }) : Response.json({ remainingPercentage: remaining })),
          requests,
        ),
      ),
    )
  }),
)