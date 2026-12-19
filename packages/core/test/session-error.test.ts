import { describe, expect, test } from "bun:test"
import { AIError, ProviderID, ToolFailure, HttpContext } from "@opencode/ai/effect"
import { Permission } from "@opencode/core/permission"
import { ID } from "@opencode/core/model"
import { ModelResolver } from "@opencode/core/model-resolver"
import { Provider } from "@opencode/core/provider"
import { Tool } from "@opencode/schema/tool"
import { toSessionError } from "@opencode/core/session/to-session-error"
import { Effect } from "effect"
import { httpFailure } from "./fixture/provider-failure"

const llm = (reason: AIError["reason"]) => new AIError({ reason })

describe("toSessionError", () => {
  test("maps every AI error reason to the open wire type", () => {
    expect(toSessionError(llm(new AIError.RateLimit({ message: "rate", retryAfterMs: 123 })))).toEqual({
      type: "provider.rate-limit",
      message: "rate",
      retryAfterMs: 123,
    })
    expect(toSessionError(llm(new AIError.Authentication({ message: "auth" }))).type).toBe("provider.auth")
    expect(toSessionError(llm(new AIError.QuotaExceeded({ message: "quota", retryAfterMs: 456 })))).toEqual({
      type: "provider.quota",
      message: "quota",
      retryAfterMs: 456,
    })
    expect(toSessionError(llm(new AIError.ContentFilter({ message: "blocked" }))).type).toBe("provider.content-filter")
    expect(
      toSessionError(llm(new AIError.Network({ message: "transport", transport: "http", operation: "request" }))).type,
    ).toBe("provider.transport")
    expect(
      toSessionError(llm(new AIError.Provider({ problem: "internal", message: "internal", retryAfterMs: 789 }))),
    ).toEqual({
      type: "provider.internal",
      message: "internal",
      retryAfterMs: 789,
    })
    expect(toSessionError(llm(new AIError.InvalidOutput({ message: "output" }))).type).toBe("provider.invalid-output")
    expect(toSessionError(llm(new AIError.InvalidRequest({ message: "request" }))).type).toBe(
      "provider.invalid-request",
    )
    expect(
      toSessionError(
        llm(
          new AIError.Unsupported({
            message: "no compact endpoint",
            operation: "compact",
            provider: ProviderID.make("provider"),
            route: "route",
          }),
        ),
      ),
    ).toEqual({ type: "provider.unsupported-operation", message: "no compact endpoint" })
    expect(toSessionError(llm(new AIError.Provider({ problem: "unknown", message: "unknown" }))).type).toBe(
      "provider.unknown",
    )
  })

  test("points a certificate failure at the background service trust store", () => {
    const selfSigned = llm(
      new AIError.Network({
        message: "DEPTH_ZERO_SELF_SIGNED_CERT: self signed certificate",
        transport: "http",
        operation: "request",
        code: "DEPTH_ZERO_SELF_SIGNED_CERT",
      }),
    )
    expect(toSessionError(selfSigned).message).toContain("NODE_EXTRA_CA_CERTS")
    expect(toSessionError(selfSigned).message).toContain("opencode service restart")
    expect(
      toSessionError(
        llm(
          new AIError.Network({
            message: "self signed certificate in certificate chain",
            transport: "http",
            operation: "request",
          }),
        ),
      ).message,
    ).toContain("opencode service restart")
    expect(
      toSessionError(
        llm(
          new AIError.Network({
            message: "ECONNRESET",
            transport: "http",
            operation: "request",
            code: "ECONNRESET",
          }),
        ),
      ).message,
    ).not.toContain("opencode service restart")
  })

  test("separates the free and Go usage limits from paid rate limits, credit limits, and other providers' 429s", async () => {
    const fail = (baseURL: string, body: unknown, headers?: Record<string, string>) =>
      Effect.runPromise(httpFailure({ baseURL, status: 429, headers, body: JSON.stringify(body) }))

    const freeBody = {
      type: "error",
      error: { type: "FreeUsageLimitError", message: "Rate limit exceeded. Please try again later." },
    }
    const free = await fail("https://opencode.ai/inference/openai/v1", freeBody, { "retry-after": "3600" })
    expect(free.isRetryable).toBe(false)
    expect(toSessionError(free)).toEqual({
      type: "provider.free-limit",
      message:
        "Free usage limit reached. Connect a provider or subscribe to OpenCode Go to keep going, or switch models.",
      status: 429,
      response: { body: JSON.stringify(freeBody) },
      retryAfterMs: 3_600_000,
    })

    const goActiveBody = {
      type: "error",
      error: {
        type: "FreeLimitGoActiveError",
        message:
          "Free usage limit reached. This workspace has OpenCode Go: switch to an OpenCode Go model to keep going.",
      },
      metadata: { workspace: "wrk_go_active", reason: "go_active" },
    }
    // A sampled retry hint never makes a Go-active refusal retryable: switching models is the fix.
    const goActive = await fail("https://opencode.ai/inference/openai/v1", goActiveBody, {
      "retry-after": "3600",
      "x-should-retry": "true",
    })
    expect(goActive.isRetryable).toBe(false)
    expect(toSessionError(goActive)).toEqual({
      type: "provider.go-active",
      message: "Free usage limit reached. OpenCode Go is active — switch to an OpenCode Go model to keep going.",
      status: 429,
      response: { body: JSON.stringify(goActiveBody) },
      retryAfterMs: 3_600_000,
    })

    const paid = await fail(
      "https://opencode.ai/inference/openai/v1",
      { error: { type: "server_error", message: "Upstream request failed: Rate limit exceeded." } },
      { "retry-after": "45" },
    )
    expect(paid.isRetryable).toBe(true)
    expect(toSessionError(paid)).toMatchObject({ type: "provider.rate-limit", retryAfterMs: 45_000 })

    const goBody = {
      type: "error",
      error: { type: "GoUsageLimitError", message: "Go usage limit exceeded" },
      metadata: { workspace: "wrk_go_limit", limitName: "5 hour" },
    }
    const go = await fail("https://opencode.ai/inference/go/openai/v1", goBody, { "retry-after": "120" })
    expect(go.isRetryable).toBe(false)
    expect(toSessionError(go)).toEqual({
      type: "provider.go-limit",
      message:
        "OpenCode Go 5 hour usage limit reached. Switch to a free model, or turn on Extra Usage on the Go page in OpenCode Console to keep going.",
      status: 429,
      response: { body: JSON.stringify(goBody) },
      retryAfterMs: 120_000,
    })

    const credit = await Effect.runPromise(
      httpFailure({
        baseURL: "https://opencode.ai/inference/openai/v1",
        status: 402,
        body: JSON.stringify({
          type: "error",
          error: { type: "CreditLimitExceeded", message: "Credit limit exceeded." },
        }),
      }),
    )
    expect(toSessionError(credit)).toMatchObject({ type: "provider.quota" })

    const other = await fail(
      "https://api.openai.com/v1",
      { error: { type: "rate_limit_error", message: "Too many requests" } },
      { "retry-after": "10" },
    )
    expect(other.isRetryable).toBe(true)
    expect(toSessionError(other)).toMatchObject({ type: "provider.rate-limit", retryAfterMs: 10_000 })
  })

  test("types OpenCode Go's refusals for its subscription's standing apart from bad credentials", async () => {
    const refuse = async (body: unknown) =>
      toSessionError(
        await Effect.runPromise(
          httpFailure({ baseURL: "https://opencode.ai/zen/go/v1", status: 403, body: JSON.stringify(body) }),
        ),
      )
    const metadata = {
      workspace: "wrk_go",
      reason: "ended",
      action: { kind: "renew", url: "https://opencode.ai/console/wrk_go/go?comeback=1" },
    }
    const message = "An active OpenCode Go subscription is required to use OpenCode Go models."
    const openai = { error: { type: "permission_error", message }, metadata }
    expect(await refuse(openai)).toEqual({
      type: "provider.go-access",
      message,
      status: 403,
      response: { body: JSON.stringify(openai) },
    })
    expect((await refuse({ type: "error", error: { type: "permission_error", message }, metadata })).type).toBe(
      "provider.go-access",
    )
    expect((await refuse({ error: { code: 403, status: "UNKNOWN", message }, metadata })).type).toBe(
      "provider.go-access",
    )
    // A Go Teams caller mismatch carries no standing, and any other 403 stays a credential problem.
    expect((await refuse({ error: { type: "permission_error", message } })).type).toBe("provider.auth")
    expect(
      (await refuse({ error: { type: "permission_error", message }, metadata: { workspace: "wrk_go" } })).type,
    ).toBe("provider.auth")
    // A generic third-party 403 with metadata.reason but no Console workspace ID stays an auth error.
    expect((await refuse({ error: { type: "permission_error", message }, metadata: { reason: "ended" } })).type).toBe(
      "provider.auth",
    )
  })

  test("tells a budget on the requested model from one pausing all model use", async () => {
    const refuse = (body: unknown) =>
      Effect.runPromise(
        httpFailure({ baseURL: "https://opencode.ai/inference/openai/v1", status: 429, body: JSON.stringify(body) }),
      )
    const modelBody = {
      type: "error",
      error: { type: "BudgetLimitError", message: "A budget policy for this model has been reached." },
      metadata: { coverage: "models", resetsAt: "2026-11-01T00:00:00.000Z" },
    }
    const model = await refuse(modelBody)
    expect(model.isRetryable).toBe(false)
    expect(toSessionError(model)).toEqual({
      type: "provider.model-budget-limit",
      message: "You've reached the spend limit for this model. Switch models to keep going.",
      status: 429,
      response: { body: JSON.stringify(modelBody) },
    })

    // Google clients get Google's envelope, with the same metadata in its ErrorInfo.
    const all = await refuse({
      error: {
        code: 429,
        status: "RESOURCE_EXHAUSTED",
        message: "Policy budget exceeded",
        details: [
          {
            "@type": "type.googleapis.com/google.rpc.ErrorInfo",
            reason: "BudgetLimitError",
            domain: "opencode.ai",
            metadata: { coverage: "all", resetsAt: "2026-11-01T00:00:00.000Z" },
          },
        ],
      },
    })
    expect(all.isRetryable).toBe(false)
    expect(toSessionError(all)).toMatchObject({
      type: "provider.budget-limit",
      message: "Workspace usage limit reached. Model use is paused until the limit resets.",
    })
  })

  test("types the ChatGPT usage limit whichever way the failure arrives", () => {
    const body = JSON.stringify({ error: { code: "subscription_sharing_usage_limit_exceeded", message: "Limit" } })
    for (const reason of [
      new AIError.RateLimit({ message: "Too many requests", body }),
      new AIError.Provider({ problem: "unknown", message: "Request failed", body }),
    ])
      expect(toSessionError(llm(reason))).toEqual({
        type: "provider.chatgpt-limit",
        message: "ChatGPT usage limit reached. Check ChatGPT Settings → Usage for details.",
        response: { body },
      })
  })

  test("types the ChatGPT workspace usage limit", () => {
    const body = JSON.stringify({
      error: { code: "subscription_sharing_workplace_individual_usage_limit_exceeded", message: "Limit" },
    })
    expect(toSessionError(llm(new AIError.RateLimit({ message: "Too many requests", body })))).toMatchObject({
      type: "provider.chatgpt-workspace-limit",
      message: expect.stringContaining("workspace admin"),
    })
  })

  test("preserves the permission rejection type without exposing internal fields", () => {
    const blocked = new Permission.BlockedError({ rules: [], permission: "external_directory", resources: [] })
    expect(toSessionError(blocked)).toEqual({
      type: "permission.rejected",
      message: "Permission denied: external_directory",
    })
    expect(toSessionError(new ToolFailure({ message: blocked.message, error: blocked }))).toEqual({
      type: "permission.rejected",
      message: "Permission denied: external_directory",
    })
    expect(toSessionError(new Tool.Error({ message: "failed" }))).toEqual({
      type: "tool.execution",
      message: "failed",
    })
  })

  test("preserves provider HTTP status without exposing runtime diagnostics", () => {
    const http = new HttpContext({
      url: "https://example.com",
      status: 413,
      headers: { "x-request-id": "request-1" },
    })
    expect(
      toSessionError(
        llm(
          new AIError.ContextOverflow({
            message: "too large",
            body: '{"error":"context limit"}',
            http,
            cause: new Error("request failed"),
          }),
        ),
      ),
    ).toEqual({
      type: "provider.invalid-request",
      message: "too large",
      status: 413,
      response: { body: '{"error":"context limit"}' },
    })
    expect(
      toSessionError(
        llm(
          new AIError.Provider({
            problem: "internal",
            message: "bad gateway",
            http: new HttpContext({ url: "https://example.com", status: 502, headers: {} }),
          }),
        ),
      ),
    ).toEqual({
      type: "provider.internal",
      message: "bad gateway",
      status: 502,
    })
  })

  test("preserves provider response body without HTTP status", () => {
    expect(
      toSessionError(llm(new AIError.RateLimit({ message: "Slow down", body: '{"error":"rate limit"}' }))),
    ).toEqual({
      type: "provider.rate-limit",
      message: "Slow down",
      response: { body: '{"error":"rate limit"}' },
    })
  })

  test("maps token-sharing failures while preserving HTTP and stream bodies", () => {
    const cases = [
      ["subscription_sharing_user_not_eligible", "token sharing isn't available for this account"],
      ["subscription_sharing_usage_limit_exceeded", "ChatGPT usage limit reached"],
      ["subscription_sharing_workplace_individual_usage_limit_exceeded", "workspace admin"],
      ["subscription_sharing_usage_unavailable", "Try again later"],
      ["subscription_sharing_unsupported_capability", "Remove the unsupported feature"],
      ["subscription_sharing_route_not_supported", "Check the configured endpoint"],
      ["subscription_sharing_invalid_user", "Reconnect to ChatGPT"],
      ["subscription_sharing_user_unavailable", "Try again later"],
      ["chatpass_v2_scope_not_authorized", "isn't authorized for this request"],
      ["chatpass_v2_invalid_authorization_context", "isn't authorized for this request"],
    ] as const
    for (const [code, guidance] of cases) {
      for (const body of [
        JSON.stringify({ error: { code, message: "Request failed" } }),
        JSON.stringify({ type: "response.failed", response: { error: { code, message: "Request failed" } } }),
      ]) {
        const error = toSessionError(llm(new AIError.Provider({ problem: "unknown", message: "Request failed", body })))
        expect(error.message).toContain(guidance)
        expect(error.response).toEqual({ body })
      }
    }
  })

  test("preserves unresolved provider endpoint errors", () => {
    const error = new ModelResolver.UnresolvedProviderVariablesError({
      providerID: Provider.ID.make("cloudflare-workers-ai"),
      modelID: ID.make("model"),
      variables: ["CLOUDFLARE_ACCOUNT_ID"],
    })
    expect(toSessionError(error)).toEqual({
      type: "provider.no-route",
      message:
        "Cannot initialize cloudflare-workers-ai/model: CLOUDFLARE_ACCOUNT_ID is required to resolve the provider endpoint",
    })
  })

  test("preserves provider configuration and initialization errors", () => {
    const configuration = new ModelResolver.ModelConfigurationError({
      providerID: Provider.ID.make("azure"),
      modelID: ID.make("gpt-5.4-nano"),
      package: "@opencode/ai/providers/azure/responses",
      detail: "Azure requires resourceName or baseURL",
    })
    expect(toSessionError(configuration)).toEqual({
      type: "provider.no-route",
      message: "Cannot initialize azure/gpt-5.4-nano: Azure requires resourceName or baseURL",
    })
    const initialization = new ModelResolver.ModelInitializationError({
      providerID: Provider.ID.make("custom"),
      modelID: ID.make("model"),
      package: "@opencode/ai/providers/custom",
      phase: "load",
      detail: "Provider package @opencode/ai/providers/custom is broken",
    })
    expect(toSessionError(initialization)).toEqual({
      type: "provider.no-route",
      message: "Cannot initialize custom/model: Provider package @opencode/ai/providers/custom is broken",
    })
  })

  test("retries rate limits, provider-internal, transport, and unrecognized failures", () => {
    const eligible = [
      llm(new AIError.RateLimit({ message: "rate" })),
      llm(new AIError.Provider({ problem: "internal", message: "internal" })),
      llm(new AIError.Network({ message: "transport", transport: "http", operation: "request" })),
      llm(new AIError.Provider({ problem: "unknown", message: "unknown" })),
    ]
    const ineligible = [
      llm(new AIError.Authentication({ message: "auth" })),
      llm(new AIError.QuotaExceeded({ message: "quota" })),
      llm(new AIError.ContentFilter({ message: "blocked" })),
      llm(new AIError.InvalidOutput({ message: "output" })),
      llm(new AIError.InvalidRequest({ message: "request" })),
      llm(new AIError.Unsupported({ message: "unsupported", operation: "compact" })),
    ]

    expect(eligible.map((error) => error.isRetryable)).toEqual([true, true, true, true])
    expect(ineligible.map((error) => error.isRetryable)).toEqual([false, false, false, false, false, false])
  })

  test("retries accepted transport reads but not accepted writes or rejected requests", () => {
    const retryable = [
      llm(new AIError.Network({ message: "http transport", transport: "http", operation: "request" })),
      llm(
        new AIError.Network({
          message: "connect failed",
          transport: "websocket",
          operation: "request",
          delivery: "not-sent",
          phase: "connect",
        }),
      ),
      llm(
        new AIError.Network({
          message: "send uncertain",
          transport: "websocket",
          operation: "write",
          delivery: "ambiguous",
          phase: "send",
        }),
      ),
      llm(
        new AIError.Network({
          message: "response interrupted",
          transport: "websocket",
          operation: "read",
          delivery: "accepted",
          phase: "receive",
        }),
      ),
    ]
    const ineligible = [
      llm(
        new AIError.Network({
          message: "accepted write failed",
          transport: "websocket",
          operation: "write",
          delivery: "accepted",
          phase: "send",
        }),
      ),
      llm(
        new AIError.Network({
          message: "continuation rejected",
          transport: "websocket",
          operation: "read",
          delivery: "rejected",
          recovery: "retry-full",
          phase: "receive",
        }),
      ),
    ]

    expect(retryable.map((error) => error.isRetryable)).toEqual([true, true, true, true])
    expect(ineligible.map((error) => error.isRetryable)).toEqual([false, false])
  })

  test("honors provider retry header overrides", () => {
    const http = (headers: Record<string, string>) =>
      new HttpContext({
        url: "https://example.com",
        status: 500,
        headers,
      })

    expect(
      llm(
        new AIError.Provider({
          problem: "internal",
          message: "do not retry",
          http: http({ "x-should-retry": "false" }),
        }),
      ).isRetryable,
    ).toBeFalse()
    expect(
      llm(new AIError.InvalidRequest({ message: "retry", http: http({ "x-should-retry": "true" }) })).isRetryable,
    ).toBeTrue()
  })

  test("retries a stream that drops after a successful response that said not to retry", () => {
    expect(
      llm(
        new AIError.Network({
          message: "Connection lost while reading the response: ECONNRESET",
          transport: "http",
          operation: "read",
          code: "ECONNRESET",
          http: new HttpContext({ url: "https://example.com", status: 200, headers: { "x-should-retry": "false" } }),
        }),
      ).isRetryable,
    ).toBeTrue()
  })
})
