import { expect } from "bun:test"
import { ConsoleAccess } from "@opencode/core/console-access"
import { Credential } from "@opencode/core/credential"
import { Integration } from "@opencode/core/integration"
import { ProviderRefresh } from "@opencode/core/plugin/provider/refresh"
import { UsageLimits } from "@opencode/core/usage-limits"
import { Model } from "@opencode/schema/model"
import { Money } from "@opencode/schema/money"
import { Provider } from "@opencode/schema/provider"
import { Deferred, Effect, Exit, Layer } from "effect"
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

const goUsage = {
  usage: { rolling: meter("ok", 42), weekly: meter("ok", 18), monthly: meter("rate-limited", 100) },
}

/** Usage limits for a location whose active OpenCode Console connection resolves to `credential`. */
const withLimits = <A, E>(
  credential: Credential.Value | undefined,
  respond: (url: string) => Response | Effect.Effect<Response>,
  input: {
    /** Every Console and inference request the limits made. */
    readonly requests?: HttpClientRequest.HttpClientRequest[]
    /** Every provider config reload the limits asked for. */
    readonly refreshes?: string[]
    readonly resolve?: () => Effect.Effect<Credential.Value | undefined, Integration.AuthorizationError>
  },
  body: (limits: UsageLimits.Interface) => Effect.Effect<A, E>,
) => {
  const requests = input.requests ?? []
  const refreshes = input.refreshes ?? []
  return Effect.flatMap(UsageLimits.Service, body).pipe(
    Effect.provide(
      UsageLimits.layer.pipe(
        Layer.provide(
          Layer.merge(
            Layer.mock(Integration.Service, {
              revision: () => 0,
              get: unused,
              connection: {
                active: () =>
                  Effect.succeed(
                    credential && {
                      type: "credential" as const,
                      id: Credential.ID.make("console"),
                      label: "Anomaly",
                      method: "oauth" as const,
                    },
                  ),
                resolve: input.resolve ?? (() => Effect.succeed(credential)),
                key: unused,
                external: unused,
                activate: unused,
                remove: unused,
                status: unused,
              },
              oauth: { connect: unused, status: unused, complete: unused, cancel: unused },
              command: { connect: unused, status: unused, cancel: unused },
            }),
            Layer.merge(
              Layer.succeed(
                HttpClient.HttpClient,
                HttpClient.make((request: HttpClientRequest.HttpClientRequest) =>
                  Effect.gen(function* () {
                    requests.push(request)
                    const response = respond(request.url)
                    return HttpClientResponse.fromWeb(
                      request,
                      response instanceof Response ? response : yield* response,
                    )
                  }),
                ),
              ),
              Layer.mock(ProviderRefresh.Service, {
                register: () => Effect.void,
                request: (integrationID) =>
                  Effect.sync(() => {
                    refreshes.push(integrationID)
                  }),
              }),
            ),
          ),
        ),
      ),
    ),
  )
}

/** Reads usage limits once. */
const read = (
  credential: Credential.Value | undefined,
  respond: (url: string) => Response,
  requests: HttpClientRequest.HttpClientRequest[] = [],
  refreshes: string[] = [],
) => withLimits(credential, respond, { requests, refreshes }, (limits) => limits.get())

it.effect("reads the member's Go allowance and budgets from the Console they signed in to", () =>
  Effect.gen(function* () {
    const requests: HttpClientRequest.HttpClientRequest[] = []
    const refreshes: string[] = []
    const limits = yield* read(
      signedIn,
      (url) => (url.endsWith("/zen/go/v1/usage") ? Response.json(goUsage) : Response.json([budget])),
      requests,
      refreshes,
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
    // A Go allowance is what the provider config may still lack, so the read asks for a reload.
    expect(refreshes).toEqual(["opencode"])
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

it.effect("asks for a config reload once a minute while Console reports Go", () =>
  Effect.gen(function* () {
    const refreshes: string[] = []
    yield* withLimits(
      signedIn,
      (url) => (url.endsWith("/current-budgets") ? Response.json([]) : Response.json(goUsage)),
      { refreshes },
      (limits) =>
        Effect.gen(function* () {
          yield* limits.get()
          yield* TestClock.adjust("30 seconds")
          yield* limits.get()
          expect(refreshes).toEqual(["opencode"])
          yield* TestClock.adjust("31 seconds")
          yield* limits.get()
        }),
    )

    expect(refreshes).toEqual(["opencode", "opencode"])
  }),
)

it.effect("has no Go allowance or budgets to show where Console refuses them", () =>
  Effect.gen(function* () {
    // Go refuses a workspace without the member's subscription; Console refuses budgets to a service account's key.
    const requests: HttpClientRequest.HttpClientRequest[] = []
    const refreshes: string[] = []
    const limits = yield* read(
      signedIn,
      () => Response.json({ type: "error" }, { status: 403 }),
      requests,
      refreshes,
    )

    expect(limits).toEqual({
      workspace: {
        id: "wrk_anomaly",
        name: "Anomaly",
        usageURL: "https://dev.opencode.ai/console/wrk_anomaly/activity/overview",
      },
      budgets: [],
    })
    // Without Go there is no subscription for the cached config to have missed.
    expect(refreshes).toEqual([])
  }),
)

it.effect("has nothing to show for a location that isn't signed in to OpenCode Console", () =>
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

it.effect("treats a signed-out Console refresh failure as signed out", () =>
  Effect.gen(function* () {
    const requests: HttpClientRequest.HttpClientRequest[] = []
    const limits = yield* withLimits(
      signedIn,
      () => Response.json([budget]),
      {
        requests,
        resolve: () => Effect.fail(new Integration.AuthorizationError({ cause: new ConsoleAccess.SignedOutError() })),
      },
      (limits) => limits.get(),
    )

    expect(limits).toBeUndefined()
    expect(requests).toEqual([])
  }),
)

it.effect("treats a 401 Unauthorized Console budget response as signed out even when Go succeeds or fails first", () =>
  Effect.forEach(
    [
      () => Response.json(goUsage),
      () => Response.json({ type: "error" }, { status: 403 }),
      () => Response.json({ _tag: "Unauthorized" }, { status: 401 }),
      () => new Response("upstream down", { status: 502 }),
    ],
    (goResponse) =>
      Effect.gen(function* () {
        const goAnswered = yield* Deferred.make<void>()
        const refreshes: string[] = []
        const limits = yield* withLimits(
          signedIn,
          (url) =>
            url.endsWith("/zen/go/v1/usage")
              ? Deferred.succeed(goAnswered, undefined).pipe(Effect.as(goResponse()))
              : Deferred.await(goAnswered).pipe(
                  Effect.andThen(Effect.yieldNow),
                  Effect.as(
                    Response.json({ _tag: "Unauthorized", message: "Invalid or expired session" }, { status: 401 }),
                  ),
                ),
          { refreshes },
          (limits) => limits.get(),
        )

        expect(limits).toBeUndefined()
        expect(refreshes).toEqual([])
      }),
    { discard: true },
  ),
)

it.effect("interrupts a stalled Go request when Console budgets return 401 Unauthorized or fail", () =>
  Effect.gen(function* () {
    const signedOutStarted = yield* Deferred.make<void>()
    const signedOutInterrupted = { value: false }
    const limits = yield* withLimits(
      signedIn,
      (url) =>
        url.endsWith("/zen/go/v1/usage")
          ? Deferred.succeed(signedOutStarted, undefined).pipe(
              Effect.andThen(Effect.never),
              Effect.onInterrupt(() =>
                Effect.sync(() => {
                  signedOutInterrupted.value = true
                }),
              ),
            )
          : Deferred.await(signedOutStarted).pipe(
              Effect.as(
                Response.json({ _tag: "Unauthorized", message: "Invalid or expired session" }, { status: 401 }),
              ),
            ),
      {},
      (limits) => limits.get(),
    )
    expect(limits).toBeUndefined()
    expect(signedOutInterrupted.value).toBe(true)

    const failedStarted = yield* Deferred.make<void>()
    const failedInterrupted = { value: false }
    const exit = yield* withLimits(
      signedIn,
      (url) =>
        url.endsWith("/zen/go/v1/usage")
          ? Deferred.succeed(failedStarted, undefined).pipe(
              Effect.andThen(Effect.never),
              Effect.onInterrupt(() =>
                Effect.sync(() => {
                  failedInterrupted.value = true
                }),
              ),
            )
          : Deferred.await(failedStarted).pipe(Effect.as(new Response("upstream down", { status: 502 }))),
      {},
      (limits) => limits.get(),
    ).pipe(Effect.exit)
    expect(Exit.isFailure(exit) && Exit.findErrorOption(exit)).toMatchObject({
      value: { _tag: "UsageLimits.UnavailableError" },
    })
    expect(failedInterrupted.value).toBe(true)
  }),
)

it.effect("keeps unrelated authorization failures, non-Unauthorized 401s, and Go-only 401s as unavailable", () =>
  Effect.gen(function* () {
    const resolveExit = yield* withLimits(
      signedIn,
      () => Response.json([budget]),
      {
        resolve: () => Effect.fail(new Integration.AuthorizationError({ cause: new Error("refresh unreachable") })),
      },
      (limits) => limits.get(),
    ).pipe(Effect.exit)
    expect(Exit.isFailure(resolveExit) && Exit.findErrorOption(resolveExit)).toMatchObject({
      value: { _tag: "UsageLimits.UnavailableError", message: "refresh unreachable" },
    })

    yield* Effect.forEach(
      [
        (url: string) =>
          url.endsWith("/current-budgets")
            ? Response.json({ _tag: "Forbidden" }, { status: 401 })
            : Response.json({ type: "error" }, { status: 403 }),
        (url: string) =>
          url.endsWith("/current-budgets")
            ? new Response("unauthorized", { status: 401 })
            : Response.json({ type: "error" }, { status: 403 }),
        (url: string) =>
          url.endsWith("/current-budgets")
            ? Response.json({ type: "error" }, { status: 403 })
            : Response.json({ _tag: "Unauthorized" }, { status: 401 }),
        (url: string) =>
          url.endsWith("/current-budgets")
            ? new Response("upstream down", { status: 502 })
            : Response.json({ _tag: "Unauthorized" }, { status: 401 }),
      ],
      (respond) =>
        Effect.gen(function* () {
          const exit = yield* read(signedIn, respond).pipe(Effect.exit)
          expect(Exit.isFailure(exit) && Exit.findErrorOption(exit)).toMatchObject({
            value: { _tag: "UsageLimits.UnavailableError" },
          })
        }),
      { discard: true },
    )
  }),
)
