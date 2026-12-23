import { describe, expect } from "bun:test"
import { AI, type LLMRequest, Message, type StreamOptions } from "@opencode/ai/effect"
import { define } from "@opencode/plugin/effect/plugin"
import type { SessionRequestKind } from "@opencode/plugin/effect/session"
import { Document, Info } from "@opencode/schema/config"
import { Money } from "@opencode/schema/money"
import { Agent } from "@opencode/core/agent"
import { Config } from "@opencode/core/config"
import { ConfigPolicyPlugin } from "@opencode/core/config/plugin/policy"
import { Credential } from "@opencode/core/credential"
import { Generate } from "@opencode/core/generate"
import { Integration } from "@opencode/core/integration"
import { Location } from "@opencode/core/location"
import { Model } from "@opencode/core/model"
import { ModelResolver } from "@opencode/core/model-resolver"
import { Plugin } from "@opencode/core/plugin"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { PluginHost } from "@opencode/core/plugin/host"
import { GithubCopilotPlugin } from "@opencode/core/plugin/provider/github-copilot"
import { OpenAIPlugin } from "@opencode/core/plugin/provider/openai"
import { Project } from "@opencode/core/project"
import { Provider } from "@opencode/core/provider"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionModelRequest } from "@opencode/core/session/model-request"
import { SessionModelTransport } from "@opencode/core/session/model-transport"
import { SessionRunnerRetry } from "@opencode/core/session/runner/retry"
import { HOSTED_JSON_RESULT_KEY } from "@opencode/core/session/runner/to-llm-message"
import { toSessionError } from "@opencode/core/session/to-session-error"
import { AIError } from "@opencode/ai/effect"
import { Context, DateTime, Effect, Layer, Schema } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { advance, drain } from "./lib/clock"
import { testEffect } from "./lib/effect"
import { PluginTestLayer } from "./plugin/fixture"

const it = testEffect(PluginTestLayer)

const team = Provider.ID.make("team")
const vendor = Provider.ID.make("vendor")
const writer = Model.ID.make("writer")
const build = Agent.ID.make("build")

const session = Session.Info.make({
  id: Session.ID.make("ses_provider_override"),
  projectID: Project.ID.global,
  cost: Money.USD.zero,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: DateTime.makeUnsafe(0), updated: DateTime.makeUnsafe(0) },
  location: Location.Ref.make({ directory: AbsolutePath.make("/project") }),
})

const transport = SessionModelTransport.Service.of({
  context: () => Context.empty(),
  close: () => Effect.void,
  closeAll: Effect.void,
})

function required<T>(value: T | undefined): T {
  if (value === undefined) throw new Error("Expected value")
  return value
}

const connect = Effect.fn(function* (integrationID: string, value: Credential.Value) {
  return yield* (yield* Credential.Service).create({ integrationID: Integration.ID.make(integrationID), value })
})

const key = (value: string) => Credential.Key.make({ type: "key", key: value })

/** `team` lists the `writer` model; both providers have their own endpoint, header and timeout. */
const addProviders = Effect.fn(function* () {
  const providers = yield* Provider.Service
  yield* (yield* Integration.Service).transform((editor) => {
    for (const id of [team, vendor]) editor.update(Integration.ID.make(id), () => {})
  })
  yield* providers.transform((editor) => {
    for (const id of [team, vendor])
      editor.add({
        info: {
          ...Provider.Info.empty(id),
          integrationID: Integration.ID.make(id),
          package: "@opencode/ai/providers/openai-compatible",
          settings: { baseURL: `https://${id}.example/v1`, chunkTimeout: 5_000, headerTimeout: 6_000 },
          headers: { [`x-${id}`]: "yes" },
        },
        models: [Model.Info.default(id, id === team ? writer : Model.ID.make("base"))],
      })
  })
})

type ProviderOverride = NonNullable<NonNullable<Model.Info["experimental"]>["providerOverride"]>

/** Sets the override as a plugin does. */
const override = Effect.fn(function* (value: ProviderOverride) {
  const host = yield* PluginHost.make(yield* Plugin.Service, "test-override")
  yield* define({
    id: "test-override",
    effect: (ctx) =>
      ctx.model.transform((models) =>
        models.update(team, writer, (model) => {
          model.experimental = { ...model.experimental, providerOverride: { ...value } }
        }),
      ),
  }).effect(host)
  return host
})

const resolve = (modelID: Model.ID = writer) =>
  Effect.gen(function* () {
    return required(yield* (yield* ModelResolver.Service).resolve(Model.Ref.make({ providerID: team, id: modelID })))
  }).pipe(Effect.provide(ModelResolver.layer))

const prepare = Effect.fn(
  function* (
    model: ModelResolver.Resolved,
    kind: SessionRequestKind = "primary",
    messages: Parameters<SessionModelRequest.Interface["primary"]>[0]["messages"] = [Message.user("Hello")],
  ) {
    const requests = yield* SessionModelRequest.Service
    return yield* requests[kind]({
      session,
      agent: build,
      model,
      system: [],
      messages,
    })
  },
  Effect.provide(SessionModelRequest.layer),
  Effect.provideService(SessionModelTransport.Service, transport),
)

/** What the request sends, answered by a fake endpoint. */
const send = Effect.fn(function* (input: { readonly request: LLMRequest; readonly options: StreamOptions }) {
  const sent: Request[] = []
  const http = HttpClient.make((request) =>
    HttpClientRequest.toWeb(request).pipe(
      Effect.orDie,
      Effect.map((web) => {
        sent.push(web)
        return HttpClientResponse.fromWeb(request, new Response("{}", { status: 400 }))
      }),
    ),
  )
  yield* Effect.gen(function* () {
    return yield* (yield* AI.Service).generate(input.request, input.options)
  }).pipe(
    Effect.provide(Layer.fresh(AI.layer).pipe(Layer.provide(Layer.succeed(HttpClient.HttpClient, http)))),
    Effect.exit,
  )
  const request = required(sent[0])
  const bytes = new Uint8Array(yield* Effect.promise(() => request.arrayBuffer()))
  const body = request.headers.get("content-encoding") === "zstd" ? Bun.zstdDecompressSync(bytes) : bytes
  return { url: request.url, headers: request.headers, body: JSON.parse(new TextDecoder().decode(body)) }
})

describe("Model provider override", () => {
  it.effect("sends the serving provider's login, endpoint and headers for the selected model", () =>
    Effect.gen(function* () {
      yield* connect("team", key("team-key"))
      const login = yield* connect("vendor", key("vendor-key"))
      yield* addProviders()
      const host = yield* override({ id: vendor })

      const listed = (yield* host.model.list()).data.find((model) => model.providerID === team)
      expect(listed).toMatchObject({ id: writer, experimental: { providerOverride: { id: vendor } } })
      expect(listed?.settings?.baseURL).toBe("https://vendor.example/v1")

      const model = yield* resolve()
      expect(model.ref).toEqual(Model.Ref.make({ providerID: team, id: writer }))
      expect(model).toMatchObject({ servedBy: vendor, credentialID: login.id, model: { provider: vendor } })
      const sent = yield* send(yield* prepare(model))
      expect(sent.url).toBe("https://vendor.example/v1/chat/completions")
      expect(sent.headers.get("authorization")).toBe("Bearer vendor-key")
      expect(sent.headers.get("x-vendor")).toBe("yes")
      expect(sent.headers.has("x-team")).toBe(false)
      expect(sent.body).toMatchObject({ model: "writer" })
    }),
  )

  it.effect("replaces only the named settings, with or without another serving provider", () =>
    Effect.gen(function* () {
      yield* connect("team", key("team-key"))
      yield* connect("vendor", key("vendor-key"))
      yield* addProviders()
      const settings = { timeout: 1_000, headerTimeout: 2_000, chunkTimeout: false, transport: "websocket" } as const
      for (const [value, host] of [
        [{ settings }, "team"],
        [{ id: vendor, settings }, "vendor"],
      ] as const) {
        const model = yield* override(value).pipe(Effect.andThen(resolve()), Effect.scoped)
        expect(model).toMatchObject({ chunkTimeout: false, transport: "websocket" })
        expect(model.model.api.baseURL).toBe(`https://${host}.example/v1`)
        expect(model.model.options?.http?.timeout).toEqual({ total: 1_000, headers: 2_000, chunk: false })
      }
      const partial = yield* override({ settings: { headerTimeout: 2_000 } }).pipe(
        Effect.andThen(resolve()),
        Effect.scoped,
      )
      expect(partial.model.options?.http?.timeout).toEqual({ total: undefined, headers: 2_000, chunk: 5_000 })
    }),
  )

  it.effect("leaves a model without an override on its own provider", () =>
    Effect.gen(function* () {
      yield* connect("team", key("team-key"))
      yield* connect("vendor", key("vendor-key"))
      yield* addProviders()
      const models = yield* Model.Service
      expect(required(yield* models.get(team, writer)).experimental).toBeUndefined()
      const model = yield* resolve()
      expect(model.servedBy).toBeUndefined()
      expect(String(model.model.provider)).toBe("team")
      const sent = yield* send(yield* prepare(model))
      expect(sent.url).toBe("https://team.example/v1/chat/completions")
      expect(sent.headers.get("authorization")).toBe("Bearer team-key")
      expect(sent.headers.get("x-team")).toBe("yes")
      expect(sent.headers.has("x-vendor")).toBe(false)
    }),
  )

  it.effect("offers the model only while its serving provider is available", () =>
    Effect.gen(function* () {
      const providers = yield* Provider.Service
      const models = yield* Model.Service
      const credentials = yield* Credential.Service
      yield* connect("team", key("team-key"))
      yield* addProviders()
      const offered = Effect.gen(function* () {
        const found = (yield* models.available()).some((model) => model.providerID === team && model.id === writer)
        expect((yield* models.get(team, writer)) !== undefined).toBe(found)
        return found
      })
      expect(yield* offered).toBe(true)

      yield* Effect.scoped(override({ id: Provider.ID.make("unknown") }).pipe(Effect.andThen(offered))).pipe(
        Effect.map((found) => expect(found).toBe(false)),
      )

      yield* override({ id: vendor })
      expect(yield* offered).toBe(false)
      const login = yield* connect("vendor", key("vendor-key"))
      expect(yield* offered).toBe(true)
      yield* credentials.remove(login.id)
      expect(yield* offered).toBe(false)

      yield* connect("vendor", key("vendor-key"))
      yield* providers.transform((editor) =>
        editor.update(vendor, (provider) => {
          provider.activation = "disabled"
        }),
      )
      expect(yield* offered).toBe(false)
    }),
  )

  for (const policy of [
    { action: "provider.use", resource: "vendor" },
    { action: "integration.use", resource: "vendor" },
  ] as const)
    it.effect(`keeps a provider ${policy.action} denies out of reach`, () =>
      Effect.gen(function* () {
        yield* connect("team", key("team-key"))
        yield* connect("vendor", key("vendor-key"))
        yield* addProviders()
        const entry = new Document({
          type: "document",
          info: Schema.decodeUnknownSync(Info)({ policies: [{ ...policy, effect: "deny" }] }),
        })
        yield* ConfigPolicyPlugin.Plugin.effect(yield* PluginHost.make(yield* Plugin.Service, "test")).pipe(
          Effect.provide(Config.testLayer([entry])),
        )
        const models = yield* Model.Service
        expect(yield* models.get(team, writer)).toBeDefined()
        yield* override({ id: vendor })
        expect(yield* models.get(team, writer)).toBeUndefined()
      }),
    )

  it.effect("runs the hooks scoped to the serving provider, for every request kind", () =>
    Effect.gen(function* () {
      yield* connect("team", key("team-key"))
      yield* connect("vendor", key("vendor-key"))
      yield* addProviders()
      yield* override({ id: vendor })
      const hooks = yield* PluginHooks.Service
      const seen: string[] = []
      const names = ["context", "compaction", "generate", "title", "model.request", "http.request"] as const
      for (const name of names) {
        yield* hooks.register("session", name, () => Effect.sync(() => seen.push(`vendor ${name}`)), {
          providerID: vendor,
        })
        yield* hooks.register("session", name, () => Effect.sync(() => seen.push(`team ${name}`)), { providerID: team })
        yield* hooks.register("session", name, (event) =>
          Effect.sync(() => expect(event).toMatchObject({ model: { providerID: team, id: writer }, servedBy: vendor })),
        )
      }
      const model = yield* resolve()
      for (const kind of ["primary", "compaction", "generate", "title"] as const) {
        seen.length = 0
        yield* send(yield* prepare(model, kind))
        expect(seen).toEqual([
          `vendor ${kind === "primary" ? "context" : kind}`,
          "vendor model.request",
          "vendor http.request",
        ])
      }
    }),
  )

  it.effect("applies the retry decision of the serving provider's hook", () =>
    Effect.gen(function* () {
      yield* connect("team", key("team-key"))
      yield* connect("vendor", key("vendor-key"))
      yield* addProviders()
      yield* override({ id: vendor })
      const hooks = yield* PluginHooks.Service
      yield* hooks.register("session", "retry", () => Effect.die("not the serving provider"), { providerID: team })
      yield* hooks.register(
        "session",
        "retry",
        (event) =>
          Effect.sync(() => {
            event.decision = { retry: true, delay: 0 }
          }),
        { providerID: vendor },
      )
      const model = yield* resolve()
      const cause = new AIError({ reason: new AIError.Authentication({ message: "Rejected" }) })
      const decide = yield* SessionRunnerRetry.policy(session.id)
      expect(
        yield* decide({
          cause,
          error: toSessionError(cause),
          agent: build,
          model: model.ref,
          servedBy: model.servedBy,
          hook: (yield* prepare(model)).retry,
          retry: cause.isRetryable,
        }),
      ).toEqual({ retry: true, attempt: 2, delay: 0 })
    }),
  )

  it.effect("keeps a hosted tool's provider data from a sibling model another provider serves", () =>
    Effect.gen(function* () {
      yield* connect("team", key("team-key"))
      yield* connect("vendor", key("vendor-key"))
      yield* addProviders()
      const editor = Model.ID.make("editor")
      yield* (yield* Provider.Service).transform((providers) => {
        for (const id of [team, vendor])
          providers.update(id, (provider) => {
            provider.package = "@opencode/ai/providers/openai"
          })
        providers.models.update(team, editor, () => {})
      })
      const item = { type: "web_search_call", id: "ws_team", status: "completed", action: { type: "search" } }
      const history = (credentialID?: Credential.ID) => [
        SessionMessage.Assistant.make({
          id: SessionMessage.ID.make("msg_hosted"),
          type: "assistant",
          agent: build,
          model: Model.Ref.make({ providerID: team, id: credentialID ? writer : editor }),
          credentialID,
          content: [
            SessionMessage.AssistantTool.make({
              type: "tool",
              id: "ws_team",
              name: "web_search",
              executed: true,
              native: { itemId: "ws_team", [HOSTED_JSON_RESULT_KEY]: true },
              state: SessionMessage.ToolStateCompleted.make({
                status: "completed",
                input: {},
                content: [{ type: "text", text: JSON.stringify(item) }],
              }),
              time: { created: DateTime.makeUnsafe(0), completed: DateTime.makeUnsafe(0) },
            }),
          ],
          finish: "stop",
          time: { created: DateTime.makeUnsafe(0), completed: DateTime.makeUnsafe(0) },
        }),
      ]
      const input = Effect.fn(function* (modelID: Model.ID, credentialID?: Credential.ID) {
        const model = yield* resolve(modelID)
        const { messages } = SessionModelRequest.replay({ model, messages: history(credentialID) })
        return (yield* send(yield* prepare(model, "primary", messages))).body.input
      })

      // Both models on their own provider: the item replays as it was received.
      expect(yield* input(writer)).toContainEqual(item)

      yield* override({ id: vendor })
      const sent = yield* input(writer)
      expect(sent).not.toContainEqual(expect.objectContaining({ type: "web_search_call" }))
      // The result is still there, as readable text.
      expect(sent).toContainEqual(
        expect.objectContaining({ role: "user", content: [{ type: "input_text", text: JSON.stringify(item) }] }),
      )
      expect(yield* input(editor)).toContainEqual(item)
      // Its own earlier result, from before the override: another account made it.
      expect(yield* input(writer, Credential.ID.create())).not.toContainEqual(
        expect.objectContaining({ type: "web_search_call" }),
      )

      // Naming its own provider changes nothing.
      yield* override({ id: team })
      expect((yield* resolve()).servedBy).toBeUndefined()
      expect(yield* input(writer)).toContainEqual(item)
    }),
  )
  it.effect("sends a Copilot-served model with Copilot's login and headers", () =>
    Effect.gen(function* () {
      yield* connect("team", key("team-key"))
      yield* addProviders()
      const providers = yield* Provider.Service
      yield* providers.transform((editor) => editor.update(Provider.ID.githubCopilot, () => {}))
      yield* connect(
        "github-copilot",
        Credential.OAuth.make({
          type: "oauth",
          methodID: Integration.MethodID.make("device"),
          access: "copilot-token",
          refresh: "copilot-token",
          expires: 0,
        }),
      )
      const endpoint = "https://api.business.githubcopilot.com"
      const api = HttpClient.make((request) =>
        Effect.succeed(
          HttpClientResponse.fromWeb(
            request,
            Response.json(
              request.url.endsWith("/copilot_internal/user")
                ? { endpoints: { api: endpoint } }
                : {
                    data: [
                      {
                        model_picker_enabled: true,
                        id: "gpt-5",
                        name: "GPT-5",
                        version: "gpt-5",
                        supported_endpoints: ["/responses"],
                        capabilities: {
                          family: "gpt-5",
                          limits: { max_output_tokens: 1000, max_prompt_tokens: 8000 },
                          supports: { tool_calls: true },
                        },
                      },
                    ],
                  },
            ),
          ),
        ),
      )
      const host = yield* PluginHost.make(yield* Plugin.Service, "test")
      yield* GithubCopilotPlugin.effect(host).pipe(Effect.provideService(HttpClient.HttpClient, api))
      const models = yield* Model.Service
      yield* advance(() => Effect.runSync(models.get(Provider.ID.githubCopilot, Model.ID.make("gpt-5"))) !== undefined)
      yield* drain
      yield* copy(Provider.ID.githubCopilot, "gpt-5")

      const sent = yield* send(yield* prepare(yield* resolve()))
      expect(sent.url).toBe(`${endpoint}/responses`)
      expect(sent.headers.get("authorization")).toBe("Bearer copilot-token")
      expect(sent.headers.get("x-interaction-type")).toBe("conversation-agent")
      expect(sent.headers.get("x-github-api-version")).toBeTruthy()
      expect(sent.headers.has("x-team")).toBe(false)
      expect(sent.body).toMatchObject({ model: "gpt-5" })
    }),
  )

  it.effect("sends a ChatGPT-served model with ChatGPT's login, endpoint and headers", () =>
    Effect.gen(function* () {
      yield* connect("team", key("team-key"))
      yield* addProviders()
      const providers = yield* Provider.Service
      yield* providers.transform((editor) => {
        editor.update(Provider.ID.openai, (provider) => {
          provider.package = "@opencode/ai/providers/openai"
        })
        editor.models.update(Provider.ID.openai, Model.ID.make("gpt-6.1-sol"), () => {})
      })
      yield* connect(
        "openai",
        Credential.OAuth.make({
          type: "oauth",
          methodID: Integration.MethodID.make("chatgpt-browser"),
          access: "chatgpt-token",
          refresh: "refresh",
          expires: Number.MAX_SAFE_INTEGER,
          metadata: { accountID: "acct_123" },
        }),
      )
      yield* OpenAIPlugin.effect(yield* PluginHost.make(yield* Plugin.Service, "test"))
      yield* copy(Provider.ID.openai, "gpt-6.1-sol")

      const model = yield* resolve()
      const sent = yield* send(yield* prepare(model))
      expect(sent.url).toBe("https://chatgpt.com/backend-api/codex/responses")
      expect(sent.headers.get("authorization")).toBe("Bearer chatgpt-token")
      expect(sent.headers.get("chatgpt-account-id")).toBe("acct_123")
      expect(sent.headers.get("session-id")).toBe(session.id)
      expect(sent.headers.has("x-team")).toBe(false)
      expect(sent.body).toMatchObject({ model: "gpt-6.1-sol" })
      expect(sent.body).not.toHaveProperty("max_output_tokens")

      // Stateless generation skips the hooks, so it leaves the limit out itself.
      const stateless: LLMRequest[] = []
      yield* Effect.gen(function* () {
        yield* Generate.text(yield* AI.Service, model, {
          prompt: "Hello",
          prepare: (request) => {
            stateless.push(request)
            return Effect.die("captured")
          },
        })
      }).pipe(
        Effect.provide(
          Layer.fresh(AI.layer).pipe(
            Layer.provide(
              Layer.succeed(
                HttpClient.HttpClient,
                HttpClient.make(() => Effect.die("unexpected request")),
              ),
            ),
          ),
        ),
        Effect.exit,
      )
      expect((yield* send({ request: required(stateless[0]), options: {} })).body).not.toHaveProperty(
        "max_output_tokens",
      )
    }),
  )
})

/** Lists another provider's model as `team/writer`, served by that provider. */
const copy = Effect.fn(function* (providerID: Provider.ID, modelID: string) {
  const host = yield* PluginHost.make(yield* Plugin.Service, "test-copy")
  yield* host.model.transform((models) => {
    const source = models.get(providerID, modelID)
    if (!source) throw new Error(`Missing ${providerID}/${modelID}`)
    models.update(team, writer, (model) => {
      Object.assign(model, structuredClone(source), { experimental: { providerOverride: { id: providerID } } })
    })
  })
})
