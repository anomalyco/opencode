import { Agent } from "@opencode/core/agent"
import { Bus } from "@opencode/core/bus"
import { Config } from "@opencode/core/config"
import { ConfigIdentityPlugin } from "@opencode/core/config/plugin/identity"
import { ConfigProviderPlugin } from "@opencode/core/config/plugin/provider"
import { Credential } from "@opencode/core/credential"
import { Identity } from "@opencode/core/identity"
import { Integration } from "@opencode/core/integration"
import { Model } from "@opencode/core/model"
import { Plugin } from "@opencode/core/plugin"
import { PluginHooks } from "@opencode/core/plugin/hooks"
import { PluginHost } from "@opencode/core/plugin/host"
import { ProviderPlugins } from "@opencode/core/plugin/provider"
import { BifrostPlugin } from "@opencode/core/plugin/provider/bifrost"
import { Provider } from "@opencode/core/provider"
import { Session } from "@opencode/core/session"
import { Document, Event, Info } from "@opencode/schema/config"
import { Money } from "@opencode/schema/money"
import { describe, expect } from "bun:test"
import { Effect, Schema } from "effect"
import { TestClock } from "effect/testing"
import { withEnv } from "../fixture/env"
import { advance, drain } from "../lib/clock"
import { eventually } from "../lib/eventually"
import { testEffect } from "../lib/effect"
import { chatHeaders, identityHeaders, pick } from "./chat-request"
import { PluginTestLayer } from "./fixture"

const it = testEffect(PluginTestLayer)
const providerID = Provider.ID.make("bifrost")
const integrationID = Integration.ID.make("bifrost")
const decode = Schema.decodeUnknownSync(Info)
const unset = { BIFROST_API_KEY: undefined, BIFROST_BASE_URL: undefined }

// What Bifrost's `GET /v1/models` answers: the upstreams' models by `<provider>/<model>`, with the limits and per-token
// prices from Bifrost's own catalog where it has them.
const listed = [
  {
    id: "openai/gpt-4o",
    normalized_name: "Gpt 4O",
    context_length: 128_000,
    max_input_tokens: 111_616,
    max_output_tokens: 16_384,
    pricing: { prompt: "0.0000025000", completion: "0.0000100000", input_cache_read: "0.0000012500" },
  },
  { id: "openai/o3", context_length: 200_000, max_output_tokens: 100_000 },
  {
    id: "anthropic/claude-sonnet-4-5",
    context_length: 200_000,
    max_output_tokens: 64_000,
    pricing: {
      prompt: "0.0000030000",
      completion: "0.0000150000",
      input_cache_read: "0.0000003000",
      input_cache_write: "0.0000037500",
    },
  },
  { id: "gemini/gemini-2.5-pro", context_length: 1_048_576, max_output_tokens: 65_536 },
  { id: "openai/text-embedding-3-small", context_length: 8_191 },
  { id: "vllm/qwen-coder", architecture: { input_modalities: ["text", "image"], output_modalities: ["text"] } },
  { id: "vllm/bge-embed" },
  { id: "openai/sora-2", architecture: { output_modalities: ["video"] } },
  { object: "model" },
]

type Reply = { readonly status: number; readonly body: unknown }

const gateway = Effect.acquireRelease(
  Effect.sync(() => {
    const state = {
      // Replaces the paged list when set.
      reply: undefined as Reply | undefined,
      headers: [] as Headers[],
      urls: [] as URL[],
    }
    const server = Bun.serve({
      port: 0,
      fetch: (request) => {
        const url = new URL(request.url)
        state.urls.push(url)
        state.headers.push(request.headers)
        if (url.pathname !== "/v1/models") return new Response(null, { status: 404 })
        if (state.reply) return Response.json(state.reply.body, { status: state.reply.status })
        // Four to a page, so discovery has to follow `next_page_token`.
        const offset = Number(url.searchParams.get("page_token") ?? 0)
        const next = offset + 4 < listed.length ? String(offset + 4) : undefined
        return Response.json({ data: listed.slice(offset, offset + 4), ...(next ? { next_page_token: next } : {}) })
      },
    })
    return { state, origin: server.url.origin, server }
  }),
  ({ server }) => Effect.promise(() => server.stop(true)),
)

const price = (value: number) => Money.USDPerMillionTokens.make(value)

// A slice of models.dev.
const catalog = Effect.fn(function* () {
  const plugin = yield* Plugin.Service
  const host = yield* PluginHost.make(plugin, "test")
  const model = (provider: string, id: string, patch: Partial<Model.Info>): Model.Info => ({
    ...Model.Info.default(Provider.ID.make(provider), Model.ID.make(id)),
    ...patch,
  })
  yield* host.provider.transform((editor) => {
    editor.add({
      info: { ...Provider.Info.empty(Provider.ID.make("openai")), package: "@opencode/ai/providers/openai" },
      models: [
        model("openai", "gpt-4o", {
          name: "GPT-4o",
          family: Model.Family.make("gpt"),
          capabilities: { tools: true, input: ["text", "image"], output: ["text"], temperature: true },
          limit: { context: 64_000, output: 4_096 },
          cost: [{ input: price(5), output: price(20), cache: { read: price(2.5), write: price(0) } }],
          time: { released: 1_715_558_400_000 },
        }),
        model("openai", "o3", {
          name: "o3",
          capabilities: { tools: true, input: ["text", "image"], output: ["text"] },
          limit: { context: 1, output: 1 },
          cost: [{ input: price(2), output: price(8), cache: { read: price(0.5), write: price(0) } }],
          variants: [{ id: Model.VariantID.make("high") }],
        }),
        model("openai", "text-embedding-3-small", { name: "Embedding", type: "embedding" }),
      ],
    })
    editor.add({
      info: { ...Provider.Info.empty(Provider.ID.make("anthropic")), package: "@opencode/ai/providers/anthropic" },
      models: [
        model("anthropic", "claude-sonnet-4-5", {
          name: "Claude Sonnet 4.5",
          capabilities: { tools: true, input: ["text", "image", "pdf"], output: ["text"] },
          variants: [{ id: Model.VariantID.make("high") }],
        }),
      ],
    })
    editor.add({
      info: { ...Provider.Info.empty(Provider.ID.make("google")), package: "@opencode/ai/providers/google" },
      models: [
        model("google", "gemini-2.5-pro", {
          name: "Gemini 2.5 Pro",
          capabilities: { tools: true, input: ["text", "image", "pdf"], output: ["text"] },
        }),
      ],
    })
  })
})

// The flag is off outside local and dev builds, so each test turns it on the way a user would.
const configure = Effect.fn(function* (providers?: unknown, flag = true) {
  const config = yield* Config.Test
  yield* config.setEntries([
    new Document({
      type: "document",
      info: decode({ experimental: { bifrost: flag }, ...(providers ? { providers } : {}) }),
    }),
  ])
})

// A command identity whose token stands in for an IdP token Bifrost Enterprise validates.
const commandIdentity = {
  type: "command",
  name: "Corp SSO",
  command: [process.execPath, "-e", "process.stdout.write('corp-jwt')"],
}

const configureIdentity = Effect.fn(function* (bifrost: Record<string, unknown>, identity: unknown = commandIdentity) {
  const config = yield* Config.Test
  yield* config.setEntries([
    new Document({
      type: "document",
      info: decode({
        experimental: { bifrost: true },
        identities: { corp: identity },
        providers: { bifrost },
      }),
    }),
  ])
})

const install = Effect.fn(function* () {
  const plugin = yield* Plugin.Service
  yield* BifrostPlugin.effect(yield* PluginHost.make(plugin, "test"))
})

const connect = Effect.fn(function* (key: string, baseURL: string) {
  const credentials = yield* Credential.Service
  yield* credentials.create({
    integrationID,
    value: Credential.Key.make({ type: "key", key, metadata: { baseURL } }),
  })
})

const modelIDs = Effect.gen(function* () {
  const models = yield* Model.Service
  return (yield* models.all())
    .filter((model) => model.providerID === providerID)
    .map((model): string => model.id)
    .toSorted()
})

const discoveredModel = (id: string) =>
  Effect.gen(function* () {
    const models = yield* Model.Service
    return yield* eventually(models.get(providerID, Model.ID.make(id)), (model) => model !== undefined)
  })

const chatHooks = Effect.gen(function* () {
  const hooks = yield* PluginHooks.Service
  return {
    request: (headers: Record<string, string>) =>
      hooks
        .trigger("session", "http.request", {
          sessionID: Session.ID.make("ses_bifrost"),
          agent: Agent.ID.make("build"),
          model: Model.Ref.make({ providerID, id: Model.ID.make("openai/gpt-4o") }),
          kind: "primary" as const,
          request: new Request("http://bifrost.test/v1/chat/completions", { method: "POST", headers }),
        })
        .pipe(Effect.map((event) => Object.fromEntries(event.request.headers))),
    response: (status: number, body: unknown) =>
      hooks
        .trigger("session", "http.response", {
          sessionID: Session.ID.make("ses_bifrost"),
          agent: Agent.ID.make("build"),
          model: Model.Ref.make({ providerID, id: Model.ID.make("openai/gpt-4o") }),
          kind: "primary" as const,
          request: new Request("http://bifrost.test/v1/chat/completions", { method: "POST" }),
          response: Response.json(body, { status }),
        })
        .pipe(Effect.flatMap((event) => Effect.promise(() => event.response.json()))),
  }
})

describe("BifrostPlugin", () => {
  // Discovery can't reach the gateway, as for one that is down or a proxy before its sign-in, so the provider has no
  // name of its own yet.
  it.effect("names the provider config lists after its integration before discovery succeeds", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const providers = yield* Provider.Service
        yield* configure({ bifrost: { settings: { baseURL: "http://127.0.0.1:9" } } })
        yield* install()
        yield* ConfigProviderPlugin.Plugin.effect(yield* PluginHost.make(yield* Plugin.Service, "test"))
        expect((yield* providers.available()).find((provider) => provider.id === providerID)?.name).toBe("Bifrost")
      }),
    ),
  )

  it.effect("is registered", () =>
    Effect.sync(() => expect(ProviderPlugins.map((item) => item.id)).toContain("opencode.provider.bifrost")),
  )

  it.effect("offers a virtual key method that asks for the gateway URL", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const integrations = yield* Integration.Service
        yield* configure()
        yield* install()

        expect(yield* integrations.get(integrationID)).toMatchObject({
          name: "Bifrost",
          methods: [
            {
              type: "key",
              label: "Bifrost virtual key",
              form: [{ type: "string", key: "baseURL", required: true }],
            },
            { type: "env", names: ["BIFROST_API_KEY"] },
          ],
        })
      }),
    ),
  )

  it.effect("discovers the key's chat models with Bifrost's limits and prices and models.dev's capabilities", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const bifrost = yield* gateway
        const providers = yield* Provider.Service
        yield* configure()
        yield* catalog()
        // Entered in /connect with `/v1` and a trailing slash.
        yield* connect("sk-bf-team", `${bifrost.origin}/v1/`)
        yield* install()

        const gpt = yield* discoveredModel("openai/gpt-4o")
        expect(bifrost.state.urls.map((url) => `${url.pathname}${url.search}`)).toEqual([
          "/v1/models",
          "/v1/models?page_token=4",
          "/v1/models?page_token=8",
        ])
        expect(bifrost.state.headers[0]?.get("x-bf-vk")).toBe("sk-bf-team")
        expect(bifrost.state.headers[0]?.has("authorization")).toBe(false)
        expect(yield* providers.get(providerID)).toMatchObject({
          name: "Bifrost",
          integrationID,
          package: "@opencode/ai/providers/openai-compatible",
          activation: "enabled",
          settings: { baseURL: `${bifrost.origin}/v1`, provider: "bifrost" },
        })
        expect(gpt).toMatchObject({
          modelID: "openai/gpt-4o",
          name: "GPT-4o (openai)",
          family: "gpt",
          capabilities: { tools: true, input: ["text", "image"], output: ["text"], temperature: true },
          // models.dev has no input limit for it, so Bifrost's applies.
          limit: { context: 128_000, input: 111_616, output: 16_384 },
          // Bifrost's prices, which its budgets use; no cache write price, so it is the input price.
          cost: [{ input: 2.5, output: 10, cache: { read: 1.25, write: 2.5 } }],
          time: { released: 1_715_558_400_000 },
          variants: [],
        })
        // Without prices from Bifrost, models.dev's stay.
        const o3 = yield* discoveredModel("openai/o3")
        expect(o3).toMatchObject({ limit: { context: 200_000, output: 100_000 }, cost: [{ input: 2, output: 8 }] })
        expect(o3?.variants.map((variant): string => variant.id)).toEqual(["low", "medium", "high"])
        expect(yield* discoveredModel("anthropic/claude-sonnet-4-5")).toMatchObject({
          name: "Claude Sonnet 4.5 (anthropic)",
          capabilities: { input: ["text", "image", "pdf"] },
          cost: [{ input: 3, output: 15, cache: { read: 0.3, write: 3.75 } }],
          compatibility: { cacheFormat: "anthropic" },
        })
        // Bifrost's `gemini` provider is models.dev's `google`.
        expect(yield* discoveredModel("gemini/gemini-2.5-pro")).toMatchObject({ name: "Gemini 2.5 Pro (gemini)" })
        // models.dev doesn't know it, so tools stay on and the inputs are the ones Bifrost reports.
        expect(yield* discoveredModel("vllm/qwen-coder")).toMatchObject({
          name: "vllm/qwen-coder",
          capabilities: { tools: true, input: ["text", "image"], output: ["text"] },
          cost: [],
        })
        expect(yield* modelIDs).toEqual([
          "anthropic/claude-sonnet-4-5",
          "gemini/gemini-2.5-pro",
          "openai/gpt-4o",
          "openai/o3",
          "vllm/qwen-coder",
        ])
      }),
    ),
  )

  it.effect("sends a key OpenCode knows in x-bf-vk and leaves other bearer tokens alone", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const bifrost = yield* gateway
        yield* configure()
        yield* connect("vk-legacy-without-prefix", bifrost.origin)
        yield* install()
        const hooks = yield* chatHooks

        expect(yield* hooks.request({ authorization: "Bearer vk-legacy-without-prefix" })).toEqual({
          "x-bf-vk": "vk-legacy-without-prefix",
        })
        // Such as an identity provider's token, which Bifrost Enterprise reads from the bearer token.
        expect(yield* hooks.request({ authorization: "Bearer corp-jwt" })).toEqual({ authorization: "Bearer corp-jwt" })
      }),
    ),
  )

  it.effect("explains Bifrost's refusals in OpenCode's terms", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        yield* configure()
        yield* install()
        const hooks = yield* chatHooks
        const refusal = (type: string, message: string) => ({ type, is_bifrost_error: false, error: { message } })

        expect(
          yield* hooks.response(
            401,
            refusal("virtual_key_required", "virtual key is required. Provide a virtual key via the x-bf-vk header."),
          ),
        ).toEqual({
          type: "virtual_key_required",
          error: {
            message:
              "Bifrost requires a virtual key. Add one in /connect, set BIFROST_API_KEY, or set the provider's identity.",
          },
        })
        expect(
          yield* hooks.response(
            401,
            refusal(
              "access_not_found",
              "access not found. The provided credential does not exist or has been revoked.",
            ),
          ),
        ).toMatchObject({
          error: {
            message:
              "Bifrost refused the request: access not found. The provided credential does not exist or has been revoked. Check the virtual key in /connect, or the header or token set in the provider's headers.",
          },
        })
        expect(
          yield* hooks.response(403, refusal("model_blocked", "Model 'o3' is not allowed for virtual key 'mini-only'")),
        ).toMatchObject({
          error: { message: "Bifrost denied the request: Model 'o3' is not allowed for virtual key 'mini-only'." },
        })
        // Budgets and rate limits already say what happened, and keep their status for retries.
        const budget = refusal("budget_exceeded", "Budget exceeded: 1.0000 >= 1.0000 dollars")
        expect(yield* hooks.response(402, budget)).toEqual(budget)
        // Not Bifrost's own refusal, such as an upstream's.
        expect(yield* hooks.response(401, { error: { message: "Incorrect API key provided" } })).toEqual({
          error: { message: "Incorrect API key provided" },
        })
      }),
    ),
  )

  it.effect("asks for a new key when Bifrost rejects it", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const bifrost = yield* gateway
        const integrations = yield* Integration.Service
        bifrost.state.reply = {
          status: 401,
          body: {
            type: "access_not_found",
            error: { message: "access not found. The provided credential does not exist or has been revoked." },
          },
        }
        yield* configure()
        yield* connect("sk-bf-revoked", bifrost.origin)
        yield* install()

        const integration = yield* eventually(integrations.get(integrationID), (value) =>
          Boolean(value?.connections.some((connection) => "status" in connection && connection.status !== undefined)),
        )
        expect(integration?.connections[0]).toMatchObject({
          status: {
            status: "needs_auth",
            message:
              "Bifrost rejected the virtual key (HTTP 401): access not found. The provided credential does not exist or has been revoked.",
          },
        })
        expect(yield* modelIDs).toEqual([])

        bifrost.state.reply = undefined
        yield* connect("sk-bf-new", bifrost.origin)
        yield* discoveredModel("openai/gpt-4o")
      }),
    ),
  )

  it.effect("serves configured models through Bifrost when it refuses the key, so their requests show why", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const bifrost = yield* gateway
        const providers = yield* Provider.Service
        bifrost.state.reply = {
          status: 401,
          body: { type: "access_not_found", error: { message: "access not found" } },
        }
        yield* configure({
          bifrost: {
            settings: { baseURL: `${bifrost.origin}/v1`, apiKey: "sk-bf-revoked" },
            models: { "openai/o3": {} },
          },
        })
        yield* install()
        const plugin = yield* Plugin.Service
        yield* ConfigProviderPlugin.Plugin.effect(yield* PluginHost.make(plugin, "test"))

        yield* eventually(
          Effect.sync(() => bifrost.state.urls.length),
          (count) => count > 0,
        )
        yield* drain
        expect(yield* modelIDs).toEqual(["openai/o3"])
        expect(yield* providers.get(providerID)).toMatchObject({
          package: "@opencode/ai/providers/openai-compatible",
          settings: { baseURL: `${bifrost.origin}/v1` },
        })
      }),
    ),
  )

  it.effect("discovers without a key from a gateway that doesn't enforce one", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const bifrost = yield* gateway
        yield* configure({ bifrost: { settings: { baseURL: bifrost.origin }, headers: { "x-bf-dim-team": "core" } } })
        yield* install()

        yield* discoveredModel("openai/gpt-4o")
        const sent = bifrost.state.headers[0]
        expect(sent?.has("x-bf-vk")).toBe(false)
        expect(sent?.has("authorization")).toBe(false)
        expect(sent?.get("x-bf-dim-team")).toBe("core")
      }),
    ),
  )

  it.effect("authenticates the first discovery from config, before config's plugin applies it", () =>
    withEnv({ ...unset, CORP_BIFROST_KEY: "sk-bf-env-list" }, () =>
      Effect.gen(function* () {
        const bifrost = yield* gateway
        yield* configure({ bifrost: { env: ["CORP_BIFROST_KEY"], settings: { baseURL: `${bifrost.origin}/v1` } } })
        yield* install()

        yield* discoveredModel("openai/gpt-4o")
        expect(bifrost.state.headers[0]?.get("x-bf-vk")).toBe("sk-bf-env-list")
      }),
    ),
  )

  it.live("authenticates discovery with the identity the provider names, as chat does", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const bifrost = yield* gateway
        const credentials = yield* Credential.Service
        yield* configureIdentity({
          identity: "corp",
          settings: { baseURL: bifrost.origin },
          headers: { "x-bf-dim-team": "core" },
        })
        // Chat ignores a saved key once the provider names an identity, so discovery must too.
        yield* credentials.create({ integrationID, value: Credential.Key.make({ type: "key", key: "sk-bf-saved" }) })
        yield* install()

        yield* discoveredModel("openai/gpt-4o")
        const sent = bifrost.state.headers[0]
        expect(sent?.get("authorization")).toBe("Bearer corp-jwt")
        expect(sent?.has("x-bf-vk")).toBe(false)
        expect(sent?.get("x-bf-dim-team")).toBe("core")
      }),
    ),
  )

  it.live("fills an identity's token into a header that names it instead of the bearer token", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const bifrost = yield* gateway
        yield* configureIdentity({
          identity: "corp",
          settings: { baseURL: bifrost.origin },
          headers: { "x-corp-token": "{identity:corp}" },
        })
        yield* install()

        yield* discoveredModel("openai/gpt-4o")
        expect(bifrost.state.headers[0]?.get("x-corp-token")).toBe("corp-jwt")
        expect(bifrost.state.headers[0]?.has("authorization")).toBe(false)
      }),
    ),
  )

  for (const headers of identityHeaders("corp-jwt"))
    it.live(`sends chat's identity headers in discovery with ${Object.keys(headers.configured)[0]}`, () =>
      withEnv(unset, () =>
        Effect.gen(function* () {
          const bifrost = yield* gateway
          const plugin = yield* Plugin.Service
          yield* configureIdentity({
            identity: "corp",
            settings: { baseURL: bifrost.origin },
            headers: headers.configured,
          })
          yield* install()
          yield* ConfigProviderPlugin.Plugin.effect(yield* PluginHost.make(plugin, "test"))
          yield* discoveredModel("openai/gpt-4o")

          const names = ["authorization", "x-corp-token", "x-bf-vk"]
          const chat = pick(yield* chatHeaders(providerID, "openai/gpt-4o"), names)
          expect(chat).toEqual(headers.sent)
          expect(pick(bifrost.state.headers[0], names)).toEqual(chat)
        }),
      ),
    )

  it.live(
    "offers only the identity's sign-in and drops the models while it is signed out, keeping configured ones",
    () =>
      withEnv(unset, () =>
        Effect.gen(function* () {
          const bifrost = yield* gateway
          const credentials = yield* Credential.Service
          const integrations = yield* Integration.Service
          const plugin = yield* Plugin.Service
          const identity = { issuer: "https://sso.corp.test", client_id: "opencode" }
          yield* configureIdentity(
            {
              identity: "corp",
              settings: { baseURL: bifrost.origin },
              models: { "team-model": { name: "Team model" } },
            },
            { type: "oidc", name: "Corp SSO", ...identity },
          )
          const signedIn = credentials.create({
            integrationID: Identity.integrationID("corp"),
            value: Credential.OAuth.make({
              type: "oauth",
              methodID: Identity.METHOD,
              access: "corp-jwt",
              refresh: "corp-refresh",
              expires: Date.now() + 3_600_000,
              metadata: identity,
            }),
          })
          const stored = yield* signedIn
          yield* ConfigIdentityPlugin.Plugin.effect(yield* PluginHost.make(plugin, "test"))
          yield* install()
          yield* ConfigProviderPlugin.Plugin.effect(yield* PluginHost.make(plugin, "test"))

          expect((yield* integrations.get(integrationID))?.methods).toEqual([
            { id: Integration.MethodID.make("identity:corp"), type: "oauth", label: "Sign in with Corp SSO" },
          ])
          yield* discoveredModel("openai/gpt-4o")
          expect(bifrost.state.headers.at(-1)?.get("authorization")).toBe("Bearer corp-jwt")

          yield* integrations.connection.remove(stored.id)
          expect(yield* eventually(modelIDs, (ids) => ids.length === 1)).toEqual(["team-model"])

          yield* signedIn
          yield* discoveredModel("openai/gpt-4o")
        }),
      ),
  )

  it.effect("keeps configured models over discovered ones and rediscovers when the config changes", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const bifrost = yield* gateway
        const bus = yield* Bus.Service
        const models = yield* Model.Service
        const settings = (apiKey: string) => ({
          bifrost: {
            settings: { baseURL: bifrost.origin, apiKey },
            models: { "openai/gpt-4o": { name: "Pinned", limit: { input: 100_000, output: 1_000 } }, "hand-listed": {} },
          },
        })
        yield* configure(settings("sk-bf-config"))
        yield* catalog()
        yield* install()
        const plugin = yield* Plugin.Service
        yield* ConfigProviderPlugin.Plugin.effect(yield* PluginHost.make(plugin, "test"))

        yield* discoveredModel("openai/o3")
        expect(bifrost.state.headers[0]?.get("x-bf-vk")).toBe("sk-bf-config")
        expect(yield* models.get(providerID, Model.ID.make("openai/gpt-4o"))).toMatchObject({
          name: "Pinned",
          limit: { context: 128_000, input: 100_000, output: 1_000 },
        })
        expect(yield* modelIDs).toContain("hand-listed")

        bifrost.state.reply = { status: 200, body: { data: [listed[0]] } }
        yield* configure(settings("sk-bf-rotated"))
        yield* bus.publish(Event.Updated, {})
        yield* eventually(modelIDs, (ids) => !ids.includes("openai/o3"))
        expect(bifrost.state.headers.at(-1)?.get("x-bf-vk")).toBe("sk-bf-rotated")
        expect(yield* modelIDs).toEqual(["hand-listed", "openai/gpt-4o"])
      }),
    ),
  )

  it.effect("keeps the last model list while the gateway is unavailable", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const bifrost = yield* gateway
        yield* configure()
        yield* connect("sk-bf-team", bifrost.origin)
        yield* install()
        yield* discoveredModel("openai/gpt-4o")
        const before = yield* modelIDs

        bifrost.state.reply = { status: 503, body: { error: { message: "unavailable" } } }
        const sent = bifrost.state.urls.length
        yield* TestClock.adjust("10 minutes")
        // The shared cache retries a 503 three times before keeping its last good value.
        yield* advance(() => bifrost.state.urls.length - sent >= 4)
        yield* drain
        expect(yield* modelIDs).toEqual(before)
      }),
    ),
  )

  it.effect("asks for a new key when Bifrost revokes one that worked", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const bifrost = yield* gateway
        const integrations = yield* Integration.Service
        yield* configure()
        yield* connect("sk-bf-team", bifrost.origin)
        yield* install()
        yield* discoveredModel("openai/gpt-4o")

        bifrost.state.reply = { status: 401, body: { type: "access_not_found", error: { message: "access not found" } } }
        yield* TestClock.adjust("10 minutes")
        const integration = yield* eventually(integrations.get(integrationID), (value) =>
          Boolean(value?.connections.some((connection) => "status" in connection && connection.status !== undefined)),
        )
        expect(integration?.connections[0]).toMatchObject({
          status: { status: "needs_auth", message: "Bifrost rejected the virtual key (HTTP 401): access not found" },
        })
        expect(yield* eventually(modelIDs, (ids) => ids.length === 0)).toEqual([])

        bifrost.state.reply = undefined
        yield* connect("sk-bf-new", bifrost.origin)
        yield* discoveredModel("openai/gpt-4o")
      }),
    ),
  )

  it.effect("connects from Bifrost's environment variables", () =>
    Effect.gen(function* () {
      const bifrost = yield* gateway
      yield* withEnv({ BIFROST_BASE_URL: bifrost.origin, BIFROST_API_KEY: "sk-bf-env" }, () =>
        Effect.gen(function* () {
          const integrations = yield* Integration.Service
          yield* configure()
          yield* install()

          yield* discoveredModel("openai/gpt-4o")
          expect(bifrost.state.headers[0]?.get("x-bf-vk")).toBe("sk-bf-env")
          expect((yield* integrations.get(integrationID))?.methods[0]).toEqual({
            type: "key",
            label: "Bifrost virtual key",
          })
        }),
      )
    }),
  )

  it.effect("stays idle without a gateway URL", () =>
    withEnv({ ...unset, BIFROST_API_KEY: "sk-bf-env" }, () =>
      Effect.gen(function* () {
        const providers = yield* Provider.Service
        yield* configure()
        yield* install()
        yield* drain

        expect(yield* providers.get(providerID)).toBeUndefined()
      }),
    ),
  )

  it.effect("does nothing while its flag is off", () =>
    withEnv(unset, () =>
      Effect.gen(function* () {
        const bifrost = yield* gateway
        const integrations = yield* Integration.Service
        const hooks = yield* PluginHooks.Service
        yield* configure({ bifrost: { settings: { baseURL: bifrost.origin, apiKey: "sk-bf-config" } } }, false)
        yield* install()
        yield* drain

        expect(yield* integrations.get(integrationID)).toBeUndefined()
        expect(yield* hooks.has("session", "http.request", providerID)).toBe(false)
        expect(bifrost.state.urls).toEqual([])
      }),
    ),
  )
})
