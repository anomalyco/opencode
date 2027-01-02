import { App } from "@opencode/core/app"
import { Agent } from "@opencode/schema/agent"
import { Bus } from "@opencode/core/bus"
import { Session } from "@opencode/core/session"
import { SessionEvent } from "@opencode/core/session/event"
import { SessionMessage } from "@opencode/schema/session-message"
import { Location } from "@opencode/core/location"
import { describe, expect, test } from "bun:test"
import { Deferred, Effect, Fiber, Layer } from "effect"
import { FetchHttpClient, HttpClient, HttpClientResponse } from "effect/http"
import { TestClock } from "effect/testing"
import { Model } from "@opencode/core/model"
import { CopilotModels } from "@opencode/core/github-copilot/models"
import { ModelResolver } from "@opencode/core/model-resolver"
import { Plugin } from "@opencode/core/plugin"
import { PluginHost } from "@opencode/core/plugin/host"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import {
  copilotBaseURL,
  copilotEntitlementError,
  GithubCopilotPlugin,
  utilityTitle,
} from "@opencode/core/plugin/provider/github-copilot"
import { AI, ai, Media, Message, SystemPart } from "@opencode/ai/effect"
import { Provider } from "@opencode/core/provider"
import { Integration } from "@opencode/core/integration"
import { Credential } from "@opencode/core/credential"
import { advance, drain } from "../lib/clock"
import { withEnv } from "../fixture/env"
import type { SessionRequestKind } from "@opencode/plugin/effect/session"
import { testEffect } from "../lib/effect"
import { PluginTestLayer } from "./fixture"

const it = testEffect(PluginTestLayer)

const addPlugin = Effect.fn(function* () {
  const plugin = yield* Plugin.Service
  const host = yield* PluginHost.make(plugin, "test")
  yield* GithubCopilotPlugin.effect(host)
})

function required<T>(value: T | undefined): T {
  if (value === undefined) throw new Error("Expected value")
  return value
}

const httpRequest = Effect.fn(function* (request: Request) {
  const hooks = yield* PluginHooks.Service
  return yield* hooks.trigger("session", "http.request", {
    sessionID: Session.ID.make("ses_test"),
    agent: Agent.ID.make("build"),
    model: Model.Ref.make({ providerID: Provider.ID.githubCopilot, id: Model.ID.make("gpt-5.4") }),
    kind: "primary",
    request,
  })
})

const sessions = Effect.fn(function* () {
  const service = yield* Session.Service
  const location = yield* Location.Service
  const parent = yield* service.create({ location: { directory: location.directory } })
  const child = yield* service.create({ parentID: parent.id })
  return { parent: parent.id, child: child.id }
})

const modelRequest = Effect.fn(function* (sessionID: Session.ID, kind: SessionRequestKind, agent = "build") {
  const hooks = yield* PluginHooks.Service
  return yield* hooks.trigger("session", "model.request", {
    sessionID,
    agent: Agent.ID.make(agent),
    model: Model.Ref.make({ providerID: Provider.ID.githubCopilot, id: Model.ID.make("gpt-5.4") }),
    kind,
    headers: {},
  })
})

describe("GithubCopilotPlugin", () => {
  test("prefers the account-specific Copilot API endpoint", () => {
    expect(
      copilotBaseURL({
        enterpriseUrl: "company.ghe.com",
        apiEndpoint: "https://api.business.githubcopilot.com",
      }),
    ).toBe("https://api.business.githubcopilot.com")
  })

  test("rejects accounts without Copilot chat access", () => {
    expect(copilotEntitlementError({ chat_enabled: false, can_signup_for_limited: true })).toContain("Copilot Free")
    expect(copilotEntitlementError({ chat_enabled: false, can_signup_for_limited: false })).toContain(
      "subscription or a seat",
    )
    expect(copilotEntitlementError({ chat_enabled: false })).toContain("subscription or a seat")
  })

  test("only blocks on an explicit entitlement denial", () => {
    expect(copilotEntitlementError({ chat_enabled: true })).toBeUndefined()
    expect(copilotEntitlementError({ chat_enabled: true, can_signup_for_limited: true })).toBeUndefined()
    expect(copilotEntitlementError({})).toBeUndefined()
  })

  const copilotAPI = (requests: string[], endpoint = "https://api.business.githubcopilot.com/") =>
    HttpClient.make((request) =>
      Effect.sync(() => {
        requests.push(request.url)
        if (request.url.endsWith("/copilot_internal/user"))
          return HttpClientResponse.fromWeb(request, Response.json({ endpoints: { api: endpoint } }))
        return HttpClientResponse.fromWeb(
          request,
          Response.json({
            data: [
              {
                model_picker_enabled: true,
                id: "gpt-5",
                name: "GPT-5",
                version: "gpt-5",
                capabilities: {
                  family: "gpt-5",
                  limits: { max_output_tokens: 1, max_prompt_tokens: 1 },
                  supports: { tool_calls: true },
                },
              },
            ],
          }),
        )
      }),
    )

  const connect = Effect.fn(function* (metadata?: Record<string, string>) {
    const credentials = yield* Credential.Service
    const providers = yield* Provider.Service
    yield* providers.transform((draft) => {
      draft.update(Provider.ID.githubCopilot, () => {})
    })
    yield* credentials.create({
      integrationID: Integration.ID.make("github-copilot"),
      value: Credential.OAuth.make({
        type: "oauth",
        methodID: Integration.MethodID.make("device"),
        access: "token",
        refresh: "token",
        expires: 0,
        ...(metadata ? { metadata } : {}),
      }),
    })
  })

  it.effect("reloads providers only when a refreshed model list changes", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const requests: string[] = []
      yield* connect()
      const models = () => requests.filter((url) => url.endsWith("/models"))
      yield* addPlugin().pipe(Effect.provideService(HttpClient.HttpClient, copilotAPI(requests)))
      yield* advance(() => models().length === 1)
      yield* drain
      const folds = { count: 0 }
      yield* providers.transform(() => {
        folds.count++
      })
      const before = folds.count

      yield* TestClock.adjust("10 minutes")
      yield* advance(() => models().length === 2)
      yield* drain
      expect(folds.count).toBe(before)
    }),
  )

  it.effect("refreshes the account's API endpoint instead of keeping the one stored at login", () =>
    Effect.gen(function* () {
      const models = yield* Model.Service
      const requests: string[] = []
      yield* connect({ apiEndpoint: "https://api.individual.githubcopilot.com" })
      yield* addPlugin().pipe(Effect.provideService(HttpClient.HttpClient, copilotAPI(requests)))
      yield* advance(() => requests.some((url) => url.endsWith("/models")))
      yield* drain

      expect(requests).toEqual([
        "https://api.github.com/copilot_internal/user",
        "https://api.business.githubcopilot.com/models",
        "https://api.business.githubcopilot.com/meta",
      ])
      expect(required(yield* models.get(Provider.ID.githubCopilot, Model.ID.make("gpt-5"))).settings).toMatchObject({
        baseURL: "https://api.business.githubcopilot.com",
      })
    }),
  )

  it.effect("loads the account's model list for a COPILOT_GITHUB_TOKEN connection", () =>
    withEnv({ COPILOT_GITHUB_TOKEN: "env-token" }, () =>
      Effect.gen(function* () {
        const providers = yield* Provider.Service
        const integrations = yield* Integration.Service
        const models = yield* Model.Service
        const requests: string[] = []
        const tokens = new Set<string | undefined>()
        yield* providers.transform((editor) => {
          editor.update(Provider.ID.githubCopilot, () => {})
          // The models.dev catalog lists a model this account's list doesn't offer.
          editor.models.update(Provider.ID.githubCopilot, Model.ID.make("gpt-6-astra"), () => {})
        })
        yield* integrations.transform((editor) => {
          editor.method.update({
            integrationID: Integration.ID.make("github-copilot"),
            method: { type: "env", names: ["GITHUB_TOKEN"] },
          })
        })
        const api = copilotAPI(requests)
        const client = HttpClient.make((request) =>
          Effect.sync(() => tokens.add(request.headers.authorization)).pipe(Effect.andThen(api.execute(request))),
        )
        yield* addPlugin().pipe(Effect.provideService(HttpClient.HttpClient, client))
        yield* advance(() => requests.some((url) => url.endsWith("/models")))
        yield* drain

        expect(requests).toContain("https://api.business.githubcopilot.com/models")
        expect(Array.from(tokens)).toEqual(["Bearer env-token"])
        expect(required(yield* models.get(Provider.ID.githubCopilot, Model.ID.make("gpt-5"))).settings).toMatchObject({
          baseURL: "https://api.business.githubcopilot.com",
        })
        expect(yield* models.get(Provider.ID.githubCopilot, Model.ID.make("gpt-6-astra"))).toBeUndefined()
      }),
    ),
  )

  it.effect("keeps the stored endpoint when the account lookup fails", () =>
    Effect.gen(function* () {
      const requests: string[] = []
      yield* connect({ apiEndpoint: "https://api.individual.githubcopilot.com" })
      const failing = HttpClient.make((request) =>
        request.url.endsWith("/copilot_internal/user")
          ? Effect.sync(() => {
              requests.push(request.url)
              return HttpClientResponse.fromWeb(request, new Response("unavailable", { status: 404 }))
            })
          : copilotAPI(requests).execute(request),
      )
      yield* addPlugin().pipe(Effect.provideService(HttpClient.HttpClient, failing))
      yield* advance(() => requests.some((url) => url.endsWith("/models")))

      expect(requests).toContain("https://api.individual.githubcopilot.com/models")
    }),
  )

  const pendingRoute = Effect.fn(function* (metadata: Record<string, string>) {
    const providers = yield* Provider.Service
    const models = yield* Model.Service
    const requests: string[] = []
    yield* providers.transform((editor) => {
      editor.models.update(Provider.ID.githubCopilot, Model.ID.make("gpt-4o"), (model) => {
        model.package = "@opencode/ai/providers/openai-compatible"
      })
    })
    yield* connect(metadata)
    // The account lookup never answers, so the first refresh is still running when the model is read.
    const pending = HttpClient.make((request) =>
      Effect.sync(() => requests.push(request.url)).pipe(Effect.andThen(Effect.never)),
    )
    yield* addPlugin().pipe(Effect.provideService(HttpClient.HttpClient, pending))
    yield* advance(() => requests.length > 0)
    return {
      requests,
      baseURL: required(yield* models.get(Provider.ID.githubCopilot, Model.ID.make("gpt-4o"))).settings?.baseURL,
    }
  })

  it.effect("serves an Enterprise login from its own host until the first model list arrives", () =>
    Effect.gen(function* () {
      expect(yield* pendingRoute({ enterpriseUrl: "company.ghe.com" })).toEqual({
        requests: ["https://api.company.ghe.com/copilot_internal/user"],
        baseURL: "https://copilot-api.company.ghe.com",
      })
    }),
  )

  it.effect("serves a login from the endpoint saved with it until the first model list arrives", () =>
    Effect.gen(function* () {
      expect(
        (yield* pendingRoute({ enterpriseUrl: "company.ghe.com", apiEndpoint: "https://api.tenant.ghe.com" })).baseURL,
      ).toBe("https://api.tenant.ghe.com")
    }),
  )

  it.effect("removes the generic key method and reads COPILOT_GITHUB_TOKEN instead of GITHUB_TOKEN", () =>
    Effect.gen(function* () {
      const integrations = yield* Integration.Service
      yield* integrations.transform((editor) => {
        editor.method.update({
          integrationID: Integration.ID.make("github-copilot"),
          method: { type: "key" },
        })
        editor.method.update({
          integrationID: Integration.ID.make("github-copilot"),
          method: { type: "env", names: ["GITHUB_TOKEN"] },
        })
      })
      yield* addPlugin()
      expect((yield* integrations.get(Integration.ID.make("github-copilot")))?.methods).toEqual([
        { type: "env", names: ["COPILOT_GITHUB_TOKEN"] },
        {
          id: Integration.MethodID.make("device"),
          type: "oauth",
          label: "Login with GitHub Copilot",
          form: expect.any(Array),
        },
      ])
    }),
  )

  it.effect("adds Copilot authentication and request metadata headers to OpenAI requests", () =>
    Effect.gen(function* () {
      yield* addPlugin()
      const event = yield* httpRequest(
        new Request("https://api.githubcopilot.com/chat/completions", {
          method: "POST",
          headers: { "Content-Type": "application/json", authorization: "Bearer token" },
          body: JSON.stringify({
            messages: [{ role: "user", content: [{ type: "image_url", image_url: { url: "data:image/png" } }] }],
          }),
        }),
      )
      expect(event.request.headers.get("authorization")).toBe("Bearer token")
      expect(event.request.headers.get("x-initiator")).toBe("user")
      expect(event.request.headers.get("copilot-vision-request")).toBe("true")
      expect(event.request.headers.get("x-github-api-version")).toBe("2026-08-01")
      expect(event.request.headers.get("openai-intent")).toBe("conversation-edits")
      expect(event.request.headers.has("anthropic-beta")).toBe(false)
    }),
  )

  it.effect("adds Copilot authentication to native Anthropic requests", () =>
    Effect.gen(function* () {
      yield* addPlugin()
      const hooks = yield* PluginHooks.Service
      const event = yield* hooks.trigger("session", "http.request", {
        sessionID: Session.ID.make("ses_test"),
        agent: Agent.ID.make("build"),
        model: Model.Ref.make({ providerID: Provider.ID.githubCopilot, id: Model.ID.make("claude-sonnet-4.5") }),
        kind: "primary",
        request: new Request("https://api.githubcopilot.com/v1/messages", {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            "x-api-key": "token",
            "anthropic-beta": "interleaved-thinking-2025-05-14,thinking-binding-controls-2026-08-01",
          },
          body: JSON.stringify({ messages: [{ role: "user", content: [{ type: "text", text: "hello" }] }] }),
        }),
      })
      expect(event.request.headers.get("authorization")).toBe("Bearer token")
      expect(event.request.headers.has("x-api-key")).toBe(false)
      expect(event.request.headers.get("x-initiator")).toBe("user")
      expect(event.request.headers.get("anthropic-beta")).toBe(
        "interleaved-thinking-2025-05-14,thinking-binding-controls-2026-08-01",
      )
      expect(event.request.headers.get("x-github-api-version")).toBe("2026-08-01")
    }),
  )

  it.effect("classifies main-loop steps as agent interactions", () =>
    Effect.gen(function* () {
      yield* addPlugin()
      const event = yield* modelRequest((yield* sessions()).parent, "primary")
      expect(event.headers).toEqual({ "X-Interaction-Type": "conversation-agent", "X-Interaction-Id": event.sessionID })
    }),
  )

  it.effect("classifies child-session steps as subagent interactions", () =>
    Effect.gen(function* () {
      yield* addPlugin()
      const ids = yield* sessions()
      const event = yield* modelRequest(ids.child, "primary")
      expect(event.headers).toEqual({
        "X-Interaction-Type": "conversation-subagent",
        "X-Interaction-Id": ids.parent,
        "x-initiator": "agent",
      })
    }),
  )

  it.effect("classifies title generation as a background interaction", () =>
    Effect.gen(function* () {
      yield* addPlugin()
      const event = yield* modelRequest((yield* sessions()).parent, "title")
      expect(event.headers).toEqual({
        "X-Interaction-Type": "conversation-background",
        "X-Interaction-Id": event.sessionID,
        "x-initiator": "agent",
      })
    }),
  )

  it.effect("classifies compaction requests by kind rather than agent", () =>
    Effect.gen(function* () {
      yield* addPlugin()
      const ids = yield* sessions()
      const event = yield* modelRequest(ids.child, "compaction", "build")
      expect(event.headers).toEqual({
        "X-Interaction-Type": "conversation-compaction",
        "X-Interaction-Id": ids.parent,
        "x-initiator": "agent",
      })
    }),
  )

  it.effect("does not classify by agent name", () =>
    Effect.gen(function* () {
      yield* addPlugin()
      const event = yield* modelRequest((yield* sessions()).parent, "primary", "compaction")
      expect(event.headers).toEqual({ "X-Interaction-Type": "conversation-agent", "X-Interaction-Id": event.sessionID })
    }),
  )

  it.effect("ignores other providers' model requests", () =>
    Effect.gen(function* () {
      yield* addPlugin()
      const hooks = yield* PluginHooks.Service
      const event = yield* hooks.trigger("session", "model.request", {
        sessionID: (yield* sessions()).parent,
        agent: Agent.ID.make("build"),
        model: Model.Ref.make({ providerID: Provider.ID.make("openai"), id: Model.ID.make("gpt-5.4") }),
        kind: "primary",
        headers: {},
      })
      expect(event.headers).toEqual({})
    }),
  )

  const titleRequest = {
    sessionID: Session.ID.make("ses_title"),
    system: [SystemPart.make("You are a title generator.")],
    messages: [Message.user("how do I make my python script faster")],
    options: { maxTokens: 32 },
  }
  const utilityInput = (send: (init?: RequestInit) => Response | Promise<Response>) => ({
    baseURL: "https://api.individual.githubcopilot.com",
    token: "token",
    model: "gpt-4o-mini",
    app: App.make({ name: "test", version: "1.2.3", channel: "beta" }),
    fetch: async (_input: Parameters<typeof fetch>[0], init?: RequestInit) => send(init),
  })

  it.live("names sessions with the utility model as a free background request", () =>
    Effect.gen(function* () {
      const seen: Array<{ url?: string; init?: RequestInit }> = []
      const title = yield* utilityTitle(
        {
          ...utilityInput(() => Response.json({ choices: [{ message: { content: "  Speed Up Python Script\n" } }] })),
          fetch: async (input: Parameters<typeof fetch>[0], init?: RequestInit) => {
            seen.push({ url: String(input), init })
            return Response.json({ choices: [{ message: { content: "  Speed Up Python Script\n" } }] })
          },
        },
        titleRequest,
      )
      expect(title).toBe("Speed Up Python Script")
      expect(seen[0]?.url).toBe("https://api.individual.githubcopilot.com/chat/completions")
      const headers = new Headers(seen[0]?.init?.headers)
      expect(headers.get("authorization")).toBe("Bearer token")
      expect(headers.get("x-interaction-type")).toBe("agent-session-name-generation")
      expect(headers.get("x-interaction-id")).toBe("ses_title")
      expect(headers.get("x-initiator")).toBe("agent")
      expect(headers.get("x-github-api-version")).toBe("2026-08-01")
      expect(JSON.parse(String(seen[0]?.init?.body))).toEqual({
        model: "gpt-4o-mini",
        stream: false,
        max_tokens: 32,
        messages: [
          { role: "system", content: "You are a title generator." },
          { role: "user", content: "how do I make my python script faster" },
        ],
      })
    }),
  )

  it.effect("sends the utility title request through the host's fetch", () =>
    Effect.gen(function* () {
      const credentials = yield* Credential.Service
      const providers = yield* Provider.Service
      const hooks = yield* PluginHooks.Service
      const requests: string[] = []
      const http = HttpClient.make((request) =>
        Effect.sync(() => {
          requests.push(request.url)
          return HttpClientResponse.fromWeb(
            request,
            Response.json({
              data: [
                {
                  model_picker_enabled: true,
                  id: "gpt-4o-mini",
                  name: "GPT-4o mini",
                  version: "gpt-4o-mini",
                  capabilities: {
                    family: "gpt-4o-mini",
                    limits: { max_output_tokens: 1, max_prompt_tokens: 1 },
                    supports: { tool_calls: true },
                  },
                },
              ],
            }),
          )
        }),
      )
      const sent: string[] = []
      const outbound = Object.assign(
        async (input: Parameters<typeof fetch>[0]) => {
          sent.push(String(input))
          return Response.json({ choices: [{ message: { content: "Faster Python" } }] })
        },
        { preconnect: fetch.preconnect },
      )
      yield* providers.transform((draft) => {
        draft.update(Provider.ID.githubCopilot, () => {})
      })
      yield* credentials.create({
        integrationID: Integration.ID.make("github-copilot"),
        value: Credential.OAuth.make({
          type: "oauth",
          methodID: Integration.MethodID.make("device"),
          access: "token",
          refresh: "token",
          expires: 0,
        }),
      })
      yield* addPlugin().pipe(
        Effect.provideService(HttpClient.HttpClient, http),
        Effect.provideService(FetchHttpClient.Fetch, outbound),
      )
      yield* advance(() => requests.some((url) => url.endsWith("/models")))
      yield* drain

      const event = yield* hooks.trigger("session", "title", {
        ...titleRequest,
        model: Model.Ref.make({ providerID: Provider.ID.githubCopilot, id: Model.ID.make("gpt-5") }),
      })
      expect(event.result).toBe("Faster Python")
      expect(sent).toEqual(["https://api.githubcopilot.com/chat/completions"])
    }),
  )

  it.live("fails the utility title on rate limits so the billable path can run", () =>
    Effect.gen(function* () {
      const error = yield* utilityTitle(
        utilityInput(() => new Response("slow down", { status: 429 })),
        titleRequest,
      ).pipe(Effect.flip)
      expect(String(error)).toContain("429")
    }),
  )

  it.live("fails the utility title on an empty completion", () =>
    Effect.gen(function* () {
      const error = yield* utilityTitle(
        utilityInput(() => Response.json({ choices: [{ message: { content: null } }] })),
        titleRequest,
      ).pipe(Effect.flip)
      expect(String(error)).toContain("empty")
    }),
  )

  it.effect("flags images returned by tools in Responses requests", () =>
    Effect.gen(function* () {
      yield* addPlugin()
      const event = yield* httpRequest(
        new Request("https://api.githubcopilot.com/responses", {
          method: "POST",
          headers: { authorization: "Bearer token" },
          body: JSON.stringify({
            input: [
              { role: "user", content: [{ type: "input_text", text: "Take a screenshot." }] },
              { type: "function_call", call_id: "call_1", name: "screenshot", arguments: "{}" },
              {
                type: "function_call_output",
                call_id: "call_1",
                output: [{ type: "input_image", image_url: "data:image/png;base64,AAAA" }],
              },
            ],
          }),
        }),
      )
      expect(event.request.headers.get("copilot-vision-request")).toBe("true")
      expect(event.request.headers.get("x-initiator")).toBe("agent")
    }),
  )

  it.effect("treats tool images moved into a Chat Completions user message as agent-initiated", () =>
    Effect.gen(function* () {
      yield* addPlugin()
      const event = yield* httpRequest(
        new Request("https://api.githubcopilot.com/chat/completions", {
          method: "POST",
          headers: { authorization: "Bearer token" },
          body: JSON.stringify({
            messages: [
              { role: "user", content: "Take a screenshot." },
              {
                role: "assistant",
                content: null,
                tool_calls: [{ id: "call_1", type: "function", function: { name: "screenshot", arguments: "{}" } }],
              },
              { role: "tool", tool_call_id: "call_1", content: "" },
              { role: "user", content: [{ type: "image_url", image_url: { url: "data:image/png;base64,AAAA" } }] },
            ],
          }),
        }),
      )
      expect(event.request.headers.get("x-initiator")).toBe("agent")
      expect(event.request.headers.get("copilot-vision-request")).toBe("true")
    }),
  )

  it.effect("keeps a declared agent initiator when the body looks user-initiated", () =>
    Effect.gen(function* () {
      yield* addPlugin()
      const event = yield* httpRequest(
        new Request("https://api.githubcopilot.com/responses", {
          method: "POST",
          headers: { authorization: "Bearer token", "x-initiator": "agent" },
          body: JSON.stringify({ input: [{ role: "user", content: [{ type: "input_text", text: "summarize" }] }] }),
        }),
      )
      expect(event.request.headers.get("x-initiator")).toBe("agent")
    }),
  )

  it.effect("routes models.dev fallback models to native Copilot APIs", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      const fallback = {
        "claude-sonnet-4.5": "@opencode/ai/providers/anthropic",
        "gpt-4.1": "@opencode/ai/providers/openai",
        "gpt-5": "@opencode/ai/providers/openai-compatible",
        "gpt-5.1-codex": "@opencode/ai/providers/openai-compatible",
        "gpt-5-mini": "@opencode/ai/providers/openai-compatible",
        "gpt-4o": "@opencode/ai/providers/openai-compatible",
        "grok-4.5": "@opencode/ai/providers/openai-compatible",
        "mai-code-1.1-flash": "@opencode/ai/providers/openai-compatible",
        "gemini-3.8-flash": "@opencode/ai/providers/openai-compatible",
      }
      yield* providers.transform((editor) => {
        editor.update(Provider.ID.githubCopilot, (provider) => {
          provider.activation = "enabled"
        })
        for (const [id, pkg] of Object.entries(fallback))
          editor.models.update(Provider.ID.githubCopilot, Model.ID.make(id), (model) => {
            model.package = pkg
            model.capabilities.input = ["text", "image", "pdf"]
          })
        editor.models.update(Provider.ID.githubCopilot, Model.ID.make("small"), (model) => {
          model.modelID = Model.ID.make("gpt-5-mini")
          model.package = "@opencode/ai/providers/openai-compatible"
        })
        // models.dev marks effort updates on Copilot's Responses API for this model.
        editor.models.update(Provider.ID.githubCopilot, Model.ID.make("gpt-6-luna"), (model) => {
          model.package = "@opencode/ai/providers/openai/responses"
          model.compatibility = { supportsEffortUpdates: true }
        })
        editor.models.update(Provider.ID.githubCopilot, Model.ID.make("gpt-image-2.5-flare"), (model) => {
          model.type = "image"
          model.package = "@opencode/ai/providers/openai-compatible/images"
          model.capabilities = { tools: false, input: ["text", "image"], output: ["image"] }
        })
      })
      yield* addPlugin()
      const route = Effect.fn(function* (id: string) {
        const model = required(yield* models.get(Provider.ID.githubCopilot, Model.ID.make(id)))
        return { package: model.package, baseURL: model.settings?.baseURL }
      })
      const messages = { package: "@opencode/ai/providers/anthropic", baseURL: "https://api.githubcopilot.com/v1" }
      const responses = {
        package: "@opencode/ai/providers/openai-compatible-responses",
        baseURL: "https://api.githubcopilot.com",
      }
      const chat = { package: "@opencode/ai/providers/openai-compatible", baseURL: "https://api.githubcopilot.com" }
      expect(yield* route("claude-sonnet-4.5")).toEqual(messages)
      expect(yield* route("gpt-4.1")).toEqual(responses)
      expect(yield* route("gpt-5")).toEqual(responses)
      expect(yield* route("gpt-5.1-codex")).toEqual(responses)
      expect(yield* route("grok-4.5")).toEqual(responses)
      expect(yield* route("mai-code-1.1-flash")).toEqual(responses)
      expect(yield* route("gpt-5-mini")).toEqual(chat)
      expect(yield* route("small")).toEqual(chat)
      expect(yield* route("gpt-4o")).toEqual(chat)
      expect(yield* route("gemini-3.8-flash")).toEqual(chat)
      // Copilot's /chat/completions rejects PDF parts, so models.dev's PDF input only survives on the other APIs.
      const input = Effect.fn(function* (id: string) {
        return required(yield* models.get(Provider.ID.githubCopilot, Model.ID.make(id))).capabilities.input
      })
      expect(yield* input("gemini-3.8-flash")).toEqual(["text", "image"])
      expect(yield* input("claude-sonnet-4.5")).toEqual(["text", "image", "pdf"])
      expect(yield* input("gpt-5")).toEqual(["text", "image", "pdf"])

      const resolved = yield* ModelResolver.fromCatalogModel(
        required(yield* models.get(Provider.ID.githubCopilot, Model.ID.make("gemini-3.8-flash"))),
      )
      expect(resolved.api.name).toBe("chat-completions")

      const luna = yield* ModelResolver.fromCatalogModel(
        required(yield* models.get(Provider.ID.githubCopilot, Model.ID.make("gpt-6-luna"))),
      )
      expect(luna.api.name).toBe("responses")
      expect(luna.capabilities?.reasoning?.updates).toBe(true)

      const app = yield* App.Service
      expect(yield* models.get(Provider.ID.githubCopilot, Model.ID.make("gpt-image-2.5-flare"))).toBeUndefined()
      const image = required(
        (yield* models.available(["image"])).find(
          (model) =>
            model.providerID === Provider.ID.githubCopilot && model.id === Model.ID.make("gpt-image-2.5-flare"),
        ),
      )
      expect({ package: image.package, baseURL: image.settings?.baseURL }).toEqual({
        package: "@opencode/ai/providers/openai-compatible/images",
        baseURL: "https://api.githubcopilot.com/v1",
      })
      expect(image.headers).toEqual({
        "User-Agent": App.useragent(app),
        "X-GitHub-Api-Version": "2026-08-01",
      })
    }),
  )

  it.effect("routes Auto through Copilot's router and keeps the pick until compaction", () =>
    Effect.gen(function* () {
      const picks: unknown[] = []
      const state = { pick: "routed", available: true, listed: false, auth: "" }
      const remote = (id: string, extra: Record<string, unknown> = {}) => ({
        model_picker_enabled: false,
        id,
        name: id,
        version: id,
        supported_endpoints: ["/chat/completions"],
        capabilities: {
          family: id,
          limits: { max_prompt_tokens: 128_000, max_output_tokens: 64_000 },
          supports: { tool_calls: true },
        },
        ...extra,
      })
      const api = HttpClient.make((request) =>
        Effect.gen(function* () {
          if (request.url.endsWith("/copilot_internal/user"))
            return HttpClientResponse.fromWeb(request, new Response(null, { status: 404 }))
          if (request.url.endsWith("/meta")) return HttpClientResponse.fromWeb(request, Response.json({}))
          if (request.url.endsWith("/models")) {
            state.listed = true
            return HttpClientResponse.fromWeb(
              request,
              Response.json({
                data: [
                  remote("routed", { billing: { auto_discount: 0.1 } }),
                  remote("other", { billing: { auto_discount: 0.1 } }),
                  remote("fallback", { is_chat_fallback: true }),
                ],
              }),
            )
          }
          state.auth = request.headers.authorization
          picks.push(
            request.body._tag === "Uint8Array" ? JSON.parse(new TextDecoder().decode(request.body.body)) : null,
          )
          if (!state.available) return HttpClientResponse.fromWeb(request, new Response(null, { status: 503 }))
          return HttpClientResponse.fromWeb(
            request,
            Response.json({
              session_token: `token-${state.pick}`,
              expires_at: 4_000_000_000,
              selected_model: { id: state.pick },
            }),
          )
        }),
      )
      yield* connect({ apiEndpoint: "https://copilot.test" })
      yield* addPlugin().pipe(Effect.provideService(HttpClient.HttpClient, api))
      const models = yield* Model.Service
      yield* advance(() => state.listed)
      yield* drain
      // Free plans hide every model from the picker; Auto is the one they can select.
      expect(
        (yield* models.available()).filter((model) => model.providerID === Provider.ID.githubCopilot).map((m) => m.id),
      ).toEqual([Model.ID.make("auto")])

      const hooks = yield* PluginHooks.Service
      const ids = yield* sessions()
      const resolve = (kind: SessionRequestKind, sessionID = ids.parent) =>
        hooks
          .trigger("session", "experimental.model.resolve", {
            sessionID,
            agent: Agent.ID.make("build"),
            kind,
            model: Model.Ref.make({ providerID: Provider.ID.githubCopilot, id: Model.ID.make("auto") }),
          })
          .pipe(Effect.map((event) => (event.model.id === "auto" ? undefined : String(event.model.id))))
      const token = (model: string) =>
        hooks
          .trigger("session", "model.request", {
            sessionID: ids.parent,
            agent: Agent.ID.make("build"),
            model: Model.Ref.make({ providerID: Provider.ID.githubCopilot, id: Model.ID.make(model) }),
            kind: "primary",
            headers: {},
          })
          .pipe(Effect.map((event) => event.headers["Copilot-Session-Token"]))

      expect(yield* resolve("title")).toBeUndefined()
      expect(picks).toEqual([])
      expect(yield* resolve("primary")).toBe("routed")
      expect(yield* resolve("primary")).toBe("routed")
      expect(yield* resolve("generate")).toBe("routed")
      expect(picks).toEqual([{ prompt: "" }])
      expect(yield* token("routed")).toBe("token-routed")
      // Copilot rejects the token for any model but the one it was issued for.
      expect(yield* token("other")).toBeUndefined()

      state.pick = "other"
      yield* hooks.trigger("session", "compaction", {
        sessionID: ids.parent,
        agent: Agent.ID.make("compaction"),
        model: Model.Ref.make({ providerID: Provider.ID.githubCopilot, id: Model.ID.make("routed") }),
        system: [],
        messages: [],
        options: {},
        tools: {},
      })
      // The compaction request itself keeps the pick's token; the request after it routes again.
      expect(yield* token("routed")).toBe("token-routed")
      expect(yield* resolve("primary")).toBe("other")
      expect(yield* token("other")).toBe("token-other")
      expect(picks).toHaveLength(2)

      expect(state.auth).toBe("Bearer token")

      // A pick belongs to the account that made it.
      state.pick = "routed"
      state.listed = false
      const credentials = yield* Credential.Service
      yield* credentials.create({
        integrationID: Integration.ID.make("github-copilot"),
        value: Credential.OAuth.make({
          type: "oauth",
          methodID: Integration.MethodID.make("device"),
          access: "second",
          refresh: "second",
          expires: 0,
          metadata: { apiEndpoint: "https://copilot.test" },
        }),
      })
      yield* advance(() => state.listed)
      yield* drain
      expect(yield* resolve("primary")).toBe("routed")
      expect(state.auth).toBe("Bearer second")

      state.available = false
      expect(yield* resolve("primary", ids.child)).toBe("fallback")
    }),
  )

  const startup = Effect.fn(function* (models: () => Response, options?: { readonly meta?: Effect.Effect<Response> }) {
    const release = yield* Deferred.make<void>()
    const api = HttpClient.make((request) =>
      Effect.gen(function* () {
        if (request.url.endsWith("/models")) {
          yield* Deferred.await(release)
          return HttpClientResponse.fromWeb(request, models())
        }
        if (request.url.endsWith("/meta") && options?.meta)
          return HttpClientResponse.fromWeb(request, yield* options.meta)
        if (request.url.endsWith("/auto"))
          return HttpClientResponse.fromWeb(
            request,
            Response.json({ session_token: "token", expires_at: 4_000_000_000, selected_model: { id: "routed" } }),
          )
        return HttpClientResponse.fromWeb(request, new Response(null, { status: 404 }))
      }),
    )
    const catalog = yield* Model.Service
    const hooks = yield* PluginHooks.Service
    const ids = yield* sessions()
    yield* connect({ apiEndpoint: "https://copilot.test" })
    yield* addPlugin().pipe(Effect.provideService(HttpClient.HttpClient, api))
    return {
      release: Deferred.succeed(release, undefined),
      auto: catalog
        .available()
        .pipe(
          Effect.map((models) =>
            models.find((model) => model.providerID === Provider.ID.githubCopilot && model.id === "auto"),
          ),
        ),
      resolve: (kind: SessionRequestKind = "primary") =>
        hooks
          .trigger("session", "experimental.model.resolve", {
            sessionID: ids.parent,
            agent: Agent.ID.make("build"),
            kind,
            model: Model.Ref.make({ providerID: Provider.ID.githubCopilot, id: CopilotModels.auto }),
          })
          .pipe(Effect.map((event) => String(event.model.id))),
    }
  })
  const listed = (auto: boolean) =>
    Response.json({
      data: [
        {
          model_picker_enabled: true,
          auto,
          is_chat_fallback: true,
          id: "routed",
          name: "routed",
          version: "routed",
          capabilities: {
            family: "routed",
            limits: { max_prompt_tokens: 64_000, max_output_tokens: 8_000 },
            supports: { tool_calls: true },
          },
        },
      ],
    })

  it.effect("offers Auto before the model list loads and waits for the list to pick a model", () =>
    Effect.gen(function* () {
      const copilot = yield* startup(() => listed(true))
      // Resolve before yielding so the wait is tested against the initial unstarted refresh fiber.
      const picked = yield* copilot.resolve().pipe(Effect.forkChild({ startImmediately: true }))
      const title = yield* copilot.resolve("title").pipe(Effect.forkChild({ startImmediately: true }))
      expect((yield* copilot.auto)?.variants.map((variant) => variant.id)).toEqual(
        CopilotModels.standardTiers.map((tier) => Model.VariantID.make(tier)),
      )
      yield* drain
      expect(picked.pollUnsafe()).toBeUndefined()
      expect(title.pollUnsafe()).toBeUndefined()
      yield* copilot.release
      yield* Fiber.join(title)
      expect(yield* Fiber.join(picked)).toBe("routed")
      expect((yield* copilot.auto)?.limit).toEqual({ context: 64_000, input: 64_000, output: 8_000 })
    }),
  )

  it.effect("keeps waiting when the account switches during the initial model load", () =>
    Effect.gen(function* () {
      const copilot = yield* startup(() => listed(true))
      const picked = yield* copilot.resolve().pipe(Effect.forkChild({ startImmediately: true }))
      yield* drain
      const credentials = yield* Credential.Service
      yield* credentials.create({
        integrationID: Integration.ID.make("github-copilot"),
        value: Credential.OAuth.make({
          type: "oauth",
          methodID: Integration.MethodID.make("device"),
          access: "second",
          refresh: "second",
          expires: 0,
          metadata: { apiEndpoint: "https://copilot.test" },
        }),
      })
      yield* drain
      expect(picked.pollUnsafe()).toBeUndefined()
      yield* copilot.release
      expect(yield* Fiber.join(picked)).toBe("routed")
    }),
  )

  it.effect("removes Auto once the list shows the account has none", () =>
    Effect.gen(function* () {
      const copilot = yield* startup(() => listed(false))
      expect(yield* copilot.auto).toBeDefined()
      const picked = yield* copilot.resolve().pipe(Effect.exit, Effect.forkChild({ startImmediately: true }))
      yield* copilot.release
      expect(String(yield* Fiber.join(picked))).toContain("Copilot Auto is not available for this account")
      expect(yield* copilot.auto).toBeUndefined()
    }),
  )

  it.effect("removes Auto when the initial model list fails to load", () =>
    Effect.gen(function* () {
      const copilot = yield* startup(() => new Response(null, { status: 403 }))
      expect(yield* copilot.auto).toBeDefined()
      const picked = yield* copilot.resolve().pipe(Effect.exit, Effect.forkChild({ startImmediately: true }))
      yield* copilot.release
      expect(String(yield* Fiber.join(picked))).toContain("could not load the account's model list")
      expect(yield* copilot.auto).toBeUndefined()
    }),
  )

  it.effect("routes Auto without waiting past the timeout on a stalled /meta request", () =>
    Effect.gen(function* () {
      const copilot = yield* startup(() => listed(true), { meta: Effect.never })
      const picked = yield* copilot.resolve().pipe(Effect.forkChild({ startImmediately: true }))
      yield* copilot.release
      yield* advance(() => picked.pollUnsafe() !== undefined)
      expect(yield* Fiber.join(picked)).toBe("routed")
    }),
  )

  it.effect("stops waiting for a model list that never arrives", () =>
    Effect.gen(function* () {
      const copilot = yield* startup(() => listed(true))
      const picked = yield* copilot.resolve().pipe(Effect.exit, Effect.forkChild({ startImmediately: true }))
      yield* advance(() => picked.pollUnsafe() !== undefined)
      expect(String(yield* Fiber.join(picked))).toContain("could not load the account's model list")
    }),
  )

  it.effect("offers Auto at startup for a COPILOT_GITHUB_TOKEN connection", () =>
    withEnv({ COPILOT_GITHUB_TOKEN: "env-token" }, () =>
      Effect.gen(function* () {
        const providers = yield* Provider.Service
        const models = yield* Model.Service
        yield* providers.transform((editor) => editor.update(Provider.ID.githubCopilot, () => {}))
        yield* addPlugin().pipe(
          Effect.provideService(
            HttpClient.HttpClient,
            HttpClient.make(() => Effect.never),
          ),
        )
        yield* drain
        expect((yield* models.available()).map((m) => String(m.id))).toContain("auto")
      }),
    ),
  )

  it.effect("does not offer Auto or reload providers without a connection", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      const folds = { count: 0 }
      yield* providers.transform((editor) => {
        folds.count++
        editor.update(Provider.ID.githubCopilot, (provider) => {
          provider.activation = "enabled"
        })
      })
      yield* addPlugin()
      const before = folds.count
      yield* drain
      expect(folds.count).toBe(before)
      expect(yield* models.get(Provider.ID.githubCopilot, CopilotModels.auto)).toBeUndefined()
    }),
  )

  it.effect("offers account-enabled Auto tiers and routes again when the selected tier changes", () =>
    Effect.gen(function* () {
      const picks: unknown[] = []
      const state = { listed: false, available: true, metadata: true }
      const api = HttpClient.make((request) =>
        Effect.sync(() => {
          if (request.url.endsWith("/copilot_internal/user"))
            return HttpClientResponse.fromWeb(request, new Response(null, { status: 404 }))
          if (request.url.endsWith("/meta")) {
            state.listed = true
            if (!state.metadata) return HttpClientResponse.fromWeb(request, new Response(null, { status: 403 }))
            return HttpClientResponse.fromWeb(
              request,
              Response.json({
                auto: {
                  tiers: [
                    { id: "efficiency", type: "auto", status: { enabled: true } },
                    { id: "balance", type: "auto", status: { enabled: false } },
                    { id: "intelligence", type: "auto", status: { enabled: true } },
                    { id: "manual", type: "manual", status: { enabled: true } },
                  ],
                },
              }),
            )
          }
          if (request.url.endsWith("/models"))
            return HttpClientResponse.fromWeb(
              request,
              Response.json({
                data: [
                  {
                    id: "routed",
                    name: "Routed",
                    version: "routed",
                    model_picker_enabled: false,
                    auto: true,
                    billing: { restricted_to: ["free"] },
                    capabilities: {
                      family: "routed",
                      limits: { max_prompt_tokens: 128_000, max_output_tokens: 64_000 },
                      supports: { tool_calls: true, reasoning_effort: ["low", "high"] },
                    },
                  },
                ],
              }),
            )
          picks.push(
            request.body._tag === "Uint8Array" ? JSON.parse(new TextDecoder().decode(request.body.body)) : null,
          )
          return HttpClientResponse.fromWeb(
            request,
            state.available
              ? Response.json({
                  selected_model: { id: "routed" },
                  session_token: "tier-token",
                  expires_at: 4_000_000_000,
                })
              : new Response(null, { status: 503 }),
          )
        }),
      )
      yield* connect({ apiEndpoint: "https://copilot.test" })
      yield* addPlugin().pipe(Effect.provideService(HttpClient.HttpClient, api))
      yield* advance(() => state.listed)
      yield* drain
      const models = yield* Model.Service
      expect(
        (yield* models.available()).filter((model) => model.providerID === Provider.ID.githubCopilot).map((m) => m.id),
      ).toEqual([Model.ID.make("auto")])
      expect(
        required(yield* models.get(Provider.ID.githubCopilot, Model.ID.make("auto"))).variants.map((v) => v.id),
      ).toEqual([Model.VariantID.make("efficiency"), Model.VariantID.make("intelligence")])
      const hooks = yield* PluginHooks.Service
      const ids = yield* sessions()
      const resolve = (tier?: string, sessionID = ids.parent) =>
        hooks.trigger("session", "experimental.model.resolve", {
          sessionID,
          agent: Agent.ID.make("build"),
          kind: "primary",
          model: Model.Ref.make({
            providerID: Provider.ID.githubCopilot,
            id: Model.ID.make("auto"),
            ...(tier ? { variant: Model.VariantID.make(tier) } : {}),
          }),
        })
      expect((yield* resolve("efficiency")).model).toEqual({
        providerID: Provider.ID.githubCopilot,
        id: Model.ID.make("routed"),
      })
      yield* resolve("efficiency")
      expect(picks).toEqual([{ prompt: "", tier: "efficiency" }])
      yield* resolve("intelligence")
      expect(picks).toHaveLength(2)
      expect(picks.at(-1)).toMatchObject({ tier: "intelligence" })
      const untiered = yield* resolve()
      expect(untiered.model.id).toBe(Model.ID.make("routed"))
      const request = yield* hooks.trigger("session", "model.request", {
        sessionID: ids.parent,
        agent: Agent.ID.make("build"),
        model: untiered.model,
        kind: "primary",
        headers: {},
      })
      expect(request.headers["Copilot-Session-Token"]).toBe("tier-token")
      expect(picks.at(-1)).toEqual({ prompt: "" })
      yield* resolve("default")
      expect(picks).toHaveLength(3)
      const rejected = yield* resolve("balance").pipe(Effect.exit)
      expect(String(rejected)).toContain("not enabled for this account")
      expect(picks).toHaveLength(3)
      yield* resolve("intelligence")
      expect(picks).toHaveLength(4)
      // After compaction, a failed route keeps the last pick while its token is valid and the next request tries again.
      yield* hooks.trigger("session", "compaction", {
        sessionID: ids.parent,
        agent: Agent.ID.make("compaction"),
        model: Model.Ref.make({ providerID: Provider.ID.githubCopilot, id: Model.ID.make("routed") }),
        system: [],
        messages: [],
        options: {},
        tools: {},
      })
      state.available = false
      expect((yield* resolve("intelligence")).model.id).toBe(Model.ID.make("routed"))
      yield* resolve("intelligence")
      expect(picks).toHaveLength(6)
      const failed = yield* resolve("intelligence", ids.child).pipe(Effect.exit)
      expect(String(failed)).toContain("could not select tier 'intelligence'")
      const untieredFailure = yield* resolve(undefined, ids.child).pipe(Effect.exit)
      expect(String(untieredFailure)).toContain("Copilot Auto could not select a model")
      expect(picks).toHaveLength(8)
      // Until the account's tiers are known, the standard ones are offered and left to the router.
      state.available = true
      state.metadata = false
      state.listed = false
      yield* connect({ apiEndpoint: "https://copilot-unavailable.test" })
      yield* advance(() => state.listed)
      yield* drain
      expect(
        required(yield* models.get(Provider.ID.githubCopilot, Model.ID.make("auto"))).variants.map((v) => v.id),
      ).toEqual(["efficiency", "balance", "intelligence"].map((tier) => Model.VariantID.make(tier)))
      expect((yield* resolve("balance", ids.child)).model.id).toBe(Model.ID.make("routed"))
      expect(picks.at(-1)).toEqual({ prompt: "", tier: "balance" })
    }),
  )

  it.effect("routes Auto from goal, automation, and compacted prompts while ignoring background notices", () =>
    Effect.gen(function* () {
      const picks: Array<{ prompt?: string; has_image?: boolean; tier?: string }> = []
      const state = { listed: false }
      const api = HttpClient.make((request) =>
        Effect.sync(() => {
          if (request.url.endsWith("/copilot_internal/user"))
            return HttpClientResponse.fromWeb(request, new Response(null, { status: 404 }))
          if (request.url.endsWith("/meta")) {
            state.listed = true
            return HttpClientResponse.fromWeb(
              request,
              Response.json({
                auto: {
                  tiers: [
                    { id: "efficiency", type: "auto", status: { enabled: true } },
                    { id: "intelligence", type: "auto", status: { enabled: true } },
                  ],
                },
              }),
            )
          }
          if (request.url.endsWith("/models"))
            return HttpClientResponse.fromWeb(
              request,
              Response.json({
                data: [
                  {
                    id: "routed",
                    name: "Routed",
                    version: "routed",
                    model_picker_enabled: false,
                    auto: true,
                    capabilities: {
                      family: "routed",
                      limits: { max_prompt_tokens: 128_000, max_output_tokens: 64_000 },
                      supports: { tool_calls: true },
                    },
                  },
                ],
              }),
            )
          const body =
            request.body._tag === "Uint8Array"
              ? (JSON.parse(new TextDecoder().decode(request.body.body)) as {
                  prompt?: string
                  has_image?: boolean
                  tier?: string
                })
              : {}
          picks.push(body)
          // Copilot's /auto router returns 400 when given an empty prompt.
          if (!body.prompt) return HttpClientResponse.fromWeb(request, new Response("prompt required", { status: 400 }))
          return HttpClientResponse.fromWeb(
            request,
            Response.json({
              selected_model: { id: "routed" },
              session_token: "token-routed",
              expires_at: 4_000_000_000,
            }),
          )
        }),
      )

      yield* connect({ apiEndpoint: "https://copilot.test" })
      yield* addPlugin().pipe(Effect.provideService(HttpClient.HttpClient, api))
      yield* advance(() => state.listed)
      yield* drain

      const bus = yield* Bus.Service
      const service = yield* Session.Service
      const location = yield* Location.Service
      const hooks = yield* PluginHooks.Service
      const createSession = () => service.create({ location: { directory: location.directory } })
      const deliverUser = (
        sessionID: Session.ID,
        text: string,
        files?: Array<{ data: string; mime: string; source: { type: "inline" } }>,
      ) =>
        Effect.gen(function* () {
          const inboxID = SessionMessage.ID.create()
          yield* bus.publish(SessionEvent.InboxEnqueued, {
            sessionID,
            inboxID,
            item: { type: "user", payload: { text, ...(files ? { files } : {}) }, delivery: "steer" },
          })
          yield* bus.publish(SessionEvent.InboxDelivered, { sessionID, inboxID })
        })
      const deliverSynthetic = (
        sessionID: Session.ID,
        text: string,
        metadata?: Record<string, unknown>,
        description?: string,
      ) =>
        Effect.gen(function* () {
          const inboxID = SessionMessage.ID.create()
          yield* bus.publish(SessionEvent.InboxEnqueued, {
            sessionID,
            inboxID,
            item: {
              type: "synthetic",
              payload: { text, ...(description ? { description } : {}), ...(metadata ? { metadata } : {}) },
              delivery: "steer",
            },
          })
          yield* bus.publish(SessionEvent.InboxDelivered, { sessionID, inboxID })
        })
      const resolve = (sessionID: Session.ID, tier?: string) =>
        hooks.trigger("session", "experimental.model.resolve", {
          sessionID,
          agent: Agent.ID.make("build"),
          kind: "primary",
          model: Model.Ref.make({
            providerID: Provider.ID.githubCopilot,
            id: Model.ID.make("auto"),
            ...(tier ? { variant: Model.VariantID.make(tier) } : {}),
          }),
        })

      // 1. Fresh /goal session (only synthetic goal kickoff, no user message).
      const goalSession = yield* createSession()
      const goalKickoff = "Goal kickoff: Sort the catalogue."
      yield* deliverSynthetic(goalSession.id, goalKickoff, { source: "goal", goalID: "goal_1" }, "Goal: Sort")
      expect((yield* resolve(goalSession.id, "intelligence")).model.id).toBe(Model.ID.make("routed"))
      expect(picks.at(-1)).toEqual({ prompt: goalKickoff, tier: "intelligence" })

      // 2. A subagent completion notice does not displace the goal prompt on re-route.
      yield* deliverSynthetic(goalSession.id, "<background-result kind=\"subagent\">done</background-result>", {
        source: "subagent",
      })
      expect((yield* resolve(goalSession.id, "efficiency")).model.id).toBe(Model.ID.make("routed"))
      expect(picks.at(-1)).toEqual({ prompt: goalKickoff, tier: "efficiency" })

      // 3. A newer user message with an image takes precedence over an earlier goal message.
      yield* deliverUser(goalSession.id, "Inspect this screenshot", [
        { data: "AAAA", mime: "image/png", source: { type: "inline" } },
      ])
      expect((yield* resolve(goalSession.id, "intelligence")).model.id).toBe(Model.ID.make("routed"))
      expect(picks.at(-1)).toEqual({ prompt: "Inspect this screenshot", has_image: true, tier: "intelligence" })

      // 4. A newer goal synthetic message takes precedence over an earlier user message.
      const goalContinuation = "Continue working toward the active goal."
      yield* deliverSynthetic(goalSession.id, goalContinuation, { source: "goal", goalID: "goal_1" })
      expect((yield* resolve(goalSession.id, "efficiency")).model.id).toBe(Model.ID.make("routed"))
      expect(picks.at(-1)).toEqual({ prompt: goalContinuation, tier: "efficiency" })

      // 5. A session with only a subagent report does not forward that notice to /auto.
      const noticeSession = yield* createSession()
      yield* deliverSynthetic(
        noticeSession.id,
        "<background-result kind=\"subagent\">internal report</background-result>",
        { source: "subagent" },
        "Subagent finished",
      )
      const noticeFailure = yield* resolve(noticeSession.id, "intelligence").pipe(Effect.exit)
      expect(String(noticeFailure)).toContain("could not select tier 'intelligence'")
      expect(picks.at(-1)).toEqual({ prompt: "", tier: "intelligence" })

      // 6. An automation synthetic prompt routes without a user message.
      const automationSession = yield* createSession()
      const automationPrompt = "Check open issues and summarize blockers."
      yield* deliverSynthetic(
        automationSession.id,
        automationPrompt,
        { source: "automation" },
        "Scheduled automation",
      )
      expect((yield* resolve(automationSession.id)).model.id).toBe(Model.ID.make("routed"))
      expect(picks.at(-1)).toEqual({ prompt: automationPrompt })

      // 7. After compaction with no retained user/goal/automation message, routing falls back to the summary.
      const compactedSession = yield* createSession()
      const summary = "## Objective\n- Finish the catalogue migration"
      yield* bus.publish(SessionEvent.Compaction.Started, { sessionID: compactedSession.id, reason: "manual" })
      yield* bus.publish(SessionEvent.Compaction.Ended, {
        sessionID: compactedSession.id,
        reason: "manual",
        text: summary,
      })
      expect((yield* resolve(compactedSession.id, "intelligence")).model.id).toBe(Model.ID.make("routed"))
      expect(picks.at(-1)).toEqual({ prompt: summary, tier: "intelligence" })
    }),
  )

  it.effect("disables gpt-5-chat-latest before Copilot language selection", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      yield* providers.transform((editor) => {
        editor.update(Provider.ID.githubCopilot, (provider) => {
          provider.activation = "enabled"
        })
        editor.models.update(Provider.ID.githubCopilot, Model.ID.make("gpt-5-chat-latest"), () => {})
      })
      yield* addPlugin()
      expect(required(yield* models.get(Provider.ID.githubCopilot, Model.ID.make("gpt-5-chat-latest"))).enabled).toBe(
        false,
      )
    }),
  )

  it.effect("does not disable gpt-5-chat-latest for non-Copilot providers", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      yield* providers.transform((editor) => {
        editor.update(Provider.ID.make("custom-copilot"), () => {})
        editor.models.update(Provider.ID.make("custom-copilot"), Model.ID.make("gpt-5-chat-latest"), () => {})
      })
      yield* addPlugin()
      expect(
        required(yield* models.get(Provider.ID.make("custom-copilot"), Model.ID.make("gpt-5-chat-latest"))).enabled,
      ).toBe(true)
    }),
  )

  it.effect(
    "exposes discovered Copilot image models, sends /v1 image requests with Copilot headers, and keeps Auto on chat",
    () =>
      Effect.gen(function* () {
        const app = yield* App.Service
        const providers = yield* Provider.Service
        const models = yield* Model.Service
        const resolver = yield* ModelResolver.Service
        const hooks = yield* PluginHooks.Service
        const state = { listed: false }
        const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg=="
        const api = HttpClient.make((request) =>
          Effect.sync(() => {
            if (request.url.endsWith("/copilot_internal/user"))
              return HttpClientResponse.fromWeb(
                request,
                Response.json({ endpoints: { api: "https://api.business.githubcopilot.com/" } }),
              )
            if (request.url.endsWith("/meta")) return HttpClientResponse.fromWeb(request, Response.json({}))
            if (request.url.endsWith("/models")) {
              state.listed = true
              return HttpClientResponse.fromWeb(
                request,
                Response.json({
                  data: [
                    {
                      model_picker_enabled: false,
                      auto: true,
                      id: "gpt-image-2.5-flare",
                      name: "GPT Image 2.5 Flare",
                      version: "gpt-image-2.5-flare",
                      supported_endpoints: ["/v1/images/generations", "/v1/images/edits"],
                      billing: { auto_discount: 0.1 },
                      capabilities: {
                        type: "image",
                        family: "gpt-image-2.5-flare",
                        limits: { max_prompt_tokens: 32_000 },
                        supports: {},
                      },
                    },
                    {
                      model_picker_enabled: true,
                      auto: true,
                      is_chat_fallback: true,
                      id: "gpt-5",
                      name: "GPT-5",
                      version: "gpt-5",
                      supported_endpoints: ["/responses"],
                      capabilities: {
                        type: "chat",
                        family: "gpt-5",
                        limits: { max_output_tokens: 1000, max_prompt_tokens: 8000 },
                        supports: { tool_calls: true },
                      },
                    },
                  ],
                }),
              )
            }
            // Even if the Auto router returns an image model ID, Auto must fall back to a chat model.
            return HttpClientResponse.fromWeb(
              request,
              Response.json({
                session_token: "token-img",
                expires_at: 4_000_000_000,
                selected_model: { id: "gpt-image-2.5-flare" },
              }),
            )
          }),
        )

        yield* connect()
        yield* providers.transform((editor) => {
          editor.models.update(Provider.ID.githubCopilot, Model.ID.make("gpt-image-2.5-flare"), (model) => {
            model.type = "image"
            model.headers = { "X-GitHub-Api-Version": "2026-09-01" }
          })
        })
        yield* addPlugin().pipe(Effect.provideService(HttpClient.HttpClient, api))
        yield* advance(() => state.listed)
        yield* drain

        const ref = Model.Ref.make({ providerID: Provider.ID.githubCopilot, id: Model.ID.make("gpt-image-2.5-flare") })
        expect(yield* models.get(ref.providerID, ref.id)).toBeUndefined()
        expect((yield* models.available()).some((model) => model.id === ref.id)).toBe(false)
        expect((yield* models.available(["image"])).map((model) => model.id)).toContain(ref.id)

        const resolved = required(yield* resolver.resolveImage(ref))
        const captured: Array<{ url: string; headers: Record<string, string>; bodyTag: string }> = []
        const capture = HttpClient.make((request) =>
          Effect.sync(() => {
            captured.push({ url: request.url, headers: { ...request.headers }, bodyTag: request.body._tag })
            return HttpClientResponse.fromWeb(request, Response.json({ data: [{ b64_json: png }] }))
          }),
        )
        const runtime = Layer.fresh(AI.layer).pipe(Layer.provide(Layer.succeed(HttpClient.HttpClient, capture)))

        const generated = yield* ai.image.generate({ model: resolved, prompt: "red dot" }).pipe(Effect.provide(runtime))
        expect(generated.images).toHaveLength(1)
        expect(captured[0]).toMatchObject({
          url: "https://api.business.githubcopilot.com/v1/images/generations",
          bodyTag: "Uint8Array",
          headers: {
            authorization: "Bearer token",
            "user-agent": App.useragent(app),
            "x-github-api-version": "2026-09-01",
          },
        })

        yield* ai.image
          .generate({ model: resolved, prompt: "make it blue", images: [Media.base64(png, "image/png")] })
          .pipe(Effect.provide(runtime))
        expect(captured[1]).toMatchObject({
          url: "https://api.business.githubcopilot.com/v1/images/edits",
          bodyTag: "FormData",
          headers: {
            authorization: "Bearer token",
            "user-agent": App.useragent(app),
            "x-github-api-version": "2026-09-01",
          },
        })

        const resolvedAuto = yield* hooks.trigger("session", "experimental.model.resolve", {
          sessionID: Session.ID.make("ses_auto"),
          agent: Agent.ID.make("build"),
          kind: "primary",
          model: Model.Ref.make({ providerID: Provider.ID.githubCopilot, id: Model.ID.make("auto") }),
        })
        expect(resolvedAuto.model.id).toBe(Model.ID.make("gpt-5"))
      }).pipe(Effect.provide(ModelResolver.layer)),
  )
})
