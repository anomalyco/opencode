import { define } from "@opencode/plugin/effect/plugin"
import { Form } from "@opencode/schema/form"
import { Money } from "@opencode/schema/money"
import { Effect, Option, Schema, Stream } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { App } from "../../app.js"
import { Config } from "../../config.js"
import { Flag } from "../../flag.js"
import { Integration } from "../../integration.js"
import { IntegrationConnection } from "../../integration/connection.js"
import { Model } from "../../model.js"
import { Provider } from "../../provider.js"
import { SharedCache } from "../../shared-cache.js"
import { Variant } from "../../variant.js"
import type { PluginInternal } from "../internal.js"
import { foldSettings } from "./configured.js"
import { activeCredential } from "./credential-settings.js"
import { ProviderRefresh } from "./refresh.js"

const providerID = Provider.ID.make("litellm")
const integrationID = Integration.ID.make("litellm")
const modelPackage = "@opencode/ai/providers/openai-compatible"
// LiteLLM's dashboard documents LITELLM_API_KEY; its own CLI and SDK read the LITELLM_PROXY_* names.
const keyEnv = ["LITELLM_API_KEY", "LITELLM_PROXY_API_KEY"]
const baseURLEnv = ["LITELLM_BASE_URL", "LITELLM_PROXY_URL"]
// LiteLLM omits `mode` for deployments it has no metadata for, which are usually custom chat models, and serves
// chat completions for "responses" models through its Responses API bridge.
const chatModes = new Set(["chat", "responses"])

const Count = Schema.optional(Schema.NullOr(Schema.Number))
const Supports = Schema.optional(Schema.NullOr(Schema.Boolean))
const Deployment = Schema.Struct({
  model_name: Schema.NonEmptyString,
  litellm_params: Schema.optional(
    Schema.NullOr(Schema.Struct({ model: Schema.optional(Schema.NullOr(Schema.String)) })),
  ),
  model_info: Schema.optional(
    Schema.NullOr(
      Schema.Struct({
        mode: Schema.optional(Schema.NullOr(Schema.String)),
        max_input_tokens: Count,
        max_output_tokens: Count,
        supports_function_calling: Supports,
        supports_vision: Supports,
        supports_pdf_input: Supports,
        supports_reasoning: Supports,
        input_cost_per_token: Count,
        output_cost_per_token: Count,
        cache_read_input_token_cost: Count,
        cache_creation_input_token_cost: Count,
      }),
    ),
  ),
})
type Deployment = typeof Deployment.Type
const decodeDeployment = Schema.decodeUnknownOption(Deployment)
const decodeListed = Schema.decodeUnknownOption(
  Schema.Struct({
    id: Schema.NonEmptyString,
    mode: Schema.optional(Schema.NullOr(Schema.String)),
    max_input_tokens: Count,
    max_output_tokens: Count,
  }),
)
const List = Schema.Struct({ data: Schema.Array(Schema.Unknown) })

type Discovered = {
  readonly id: string
  readonly claude: boolean
  readonly context: number | undefined
  readonly output: number | undefined
  readonly tools: boolean
  readonly vision: boolean
  readonly pdf: boolean
  readonly reasoning: boolean
  readonly cost?: Model.Info["cost"][number]
}

const baseURLField = Form.StringField.make({
  type: "string",
  key: "baseURL",
  title: "LiteLLM proxy URL",
  placeholder: "e.g. http://localhost:4000",
  pattern: "^https?://\\S+$",
  required: true,
})

export const LiteLLMPlugin = define({
  id: "opencode.provider.litellm",
  effect: Effect.fn(function* (ctx) {
    if (!(yield* Flag.enabled("litellm"))) return
    const config = yield* Effect.serviceOption(Config.Service)
    const providers = yield* Provider.Service
    const cache = yield* SharedCache.Service
    const http = HttpClient.filterStatusOk(yield* HttpClient.HttpClient)
    const readSettings = Effect.fnUntraced(function* () {
      return foldSettings(Option.isSome(config) ? yield* config.value.entries() : [], providerID, undefined)
    })
    const configured = { settings: yield* readSettings() }
    // Chat requests send the catalog provider's headers and fall back to its `settings.apiKey` without a connection, as
    // config and other plugins leave them, so discovery reads the same.
    const requestAuth = Effect.fnUntraced(function* () {
      const provider = yield* providers.get(providerID)
      return { headers: provider?.headers ?? {}, apiKey: configuredAPIKey(provider?.settings) }
    })

    const discovered = yield* ProviderRefresh.start({
      integrationID,
      initial: undefined as
        | { readonly key: string; readonly baseURL: string; readonly models: readonly Discovered[] }
        | undefined,
      active: ctx.integration.connection.active(integrationID),
      reload: ctx.provider.reload(),
      load: Effect.fn("LiteLLMPlugin.load")(function* (current, options) {
        // The connection is the one requests use: a saved key first, then the integration's env variables, which
        // include a configured provider's `env` list.
        const { connection, credential } = yield* activeCredential(ctx, integrationID)
        const request = yield* requestAuth()
        // Config overlays the provider's settings after this plugin, so it also wins for discovery.
        const root = resolveRoot(
          configured.settings?.baseURL ??
            credential?.metadata?.baseURL ??
            baseURLEnv.map((name) => process.env[name]).find(Boolean),
        )
        if (!root) return { connection, value: undefined, poll: false }
        const apiKey = credential?.type === "key" ? credential.key : request.apiKey
        const key = `litellm:${IntegrationConnection.key(connection) ?? "settings"}:${fingerprint(apiKey)}:${fingerprint(JSON.stringify(request.headers))}:${root}`
        const previous = current?.key === key ? current : undefined
        const models = yield* cache
          .get({ key, ...options, load: fetchModels(http, root, { apiKey, headers: request.headers }, ctx.app) })
          .pipe(Effect.orElseSucceed(() => previous?.models))
        if (!models) return { connection, value: previous, poll: true }
        return { connection, value: { key, baseURL: `${root}/v1`, models }, poll: true }
      }),
    })

    const inputs = Effect.fnUntraced(function* () {
      const request = yield* requestAuth()
      const connection = yield* ctx.integration.connection.active(integrationID)
      return [
        resolveRoot(configured.settings?.baseURL),
        IntegrationConnection.key(connection),
        fingerprint(request.apiKey),
        fingerprint(JSON.stringify(request.headers)),
      ].join(":")
    })
    const watched = { inputs: yield* inputs() }
    // Config's own plugin applies the provider's headers, key and env variables after this one starts, and again after
    // each config change, so discovery follows the catalog as well as the config.
    yield* ctx.event.subscribe({ types: ["config.updated", "provider.updated", "integration.updated"] }).pipe(
      Stream.runForEach(() =>
        Effect.gen(function* () {
          configured.settings = yield* readSettings()
          const next = yield* inputs()
          if (next === watched.inputs) return
          watched.inputs = next
          yield* ctx.integration.reload()
          yield* discovered.refresh
        }),
      ),
      Effect.forkScoped({ startImmediately: true }),
    )

    yield* ctx.integration.transform((editor) => {
      const preset =
        resolveRoot(configured.settings?.baseURL) ??
        resolveRoot(baseURLEnv.map((name) => process.env[name]).find(Boolean))
      editor.update(integrationID, (integration) => {
        integration.name = "LiteLLM"
      })
      editor.method.update({
        integrationID,
        method: {
          type: "key",
          label: "LiteLLM API key",
          // A URL from config or the environment is used instead, so the form would only collect an ignored value.
          form: preset ? undefined : Form.Fields.make([baseURLField]),
        },
      })
      editor.method.update({ integrationID, method: { type: "env", names: keyEnv } })
    })

    yield* ctx.provider.transform((providers) => {
      const state = discovered.current
      if (!state || state.models.length === 0) return
      providers.update(providerID, (provider) => {
        provider.name = "LiteLLM"
        provider.integrationID = integrationID
        provider.package = modelPackage
        // Discovery succeeded, so the provider works without a stored key too, as a proxy without a master key does.
        provider.activation = "enabled"
        provider.settings = { ...provider.settings, baseURL: state.baseURL, provider: providerID }
      })
      for (const item of state.models) {
        providers.models.update(providerID, item.id, (model) => {
          model.modelID = Model.ID.make(item.id)
          model.name = item.id
          // Tools and media stay off unless LiteLLM reports them, so a text-only model never receives an image.
          model.capabilities = {
            tools: item.tools,
            input: ["text", ...(item.vision ? ["image"] : []), ...(item.pdf ? ["pdf"] : [])],
            output: ["text"],
          }
          if (item.context) model.limit.context = item.context
          if (item.output) model.limit.output = item.output
          if (item.cost) model.cost = [item.cost]
          // LiteLLM forwards Claude's `cache_control` breakpoints to Anthropic, Bedrock and Vertex.
          if (item.claude) model.compatibility = { cacheFormat: "anthropic", ...model.compatibility }
          if (item.reasoning) model.variants = [...Variant.resolve({ ...model, package: modelPackage })]
        })
      }
    })
  }),
} satisfies PluginInternal.InternalPlugin)

function fetchModels(
  http: HttpClient.HttpClient,
  root: string,
  auth: { readonly apiKey: string | undefined; readonly headers: Readonly<Record<string, string>> },
  app: App.Info,
) {
  const get = (path: string) =>
    http
      .execute(
        HttpClientRequest.get(`${root}${path}`).pipe(
          HttpClientRequest.acceptJson,
          HttpClientRequest.setHeader("User-Agent", App.useragent(app)),
          // Like a chat request: the provider's headers, then the key's Authorization over them.
          HttpClientRequest.setHeaders(auth.headers),
          (request) => (auth.apiKey ? HttpClientRequest.bearerToken(request, auth.apiKey) : request),
        ),
      )
      .pipe(Effect.flatMap(HttpClientResponse.schemaBodyJson(List)), Effect.timeout("15 seconds"))
  return get("/v1/model/info").pipe(
    Effect.map((response) => response.data.flatMap((raw) => Option.toArray(decodeDeployment(raw)))),
    // A key limited to inference routes can't read model info, but its model list still names what it can call. An
    // unreachable proxy fails both, so it is left to the shared cache's retries.
    Effect.catchIf(
      (error) => !SharedCache.transient(error),
      () =>
        get("/v1/models").pipe(
          Effect.map((response) =>
            response.data.flatMap((raw) =>
              Option.toArray(decodeListed(raw)).map(
                (item): Deployment => ({
                  model_name: item.id,
                  model_info: {
                    mode: item.mode,
                    max_input_tokens: item.max_input_tokens,
                    max_output_tokens: item.max_output_tokens,
                  },
                }),
              ),
            ),
          ),
        ),
    ),
    Effect.map(group),
  )
}

// One model name can be several deployments that LiteLLM balances between, so a request may reach any of them: the
// model gets the smallest limits and only the capabilities all of them report.
function group(deployments: readonly Deployment[]): readonly Discovered[] {
  return Array.from(Map.groupBy(deployments, (deployment) => deployment.model_name)).flatMap(([id, items]) => {
    const infos = items.map((item) => item.model_info ?? {})
    if (!infos.every((info) => !info.mode || chatModes.has(info.mode))) return []
    const first = infos[0]
    const all = (supports: (info: (typeof infos)[number]) => boolean | null | undefined) =>
      infos.every((info) => supports(info) === true)
    return [
      {
        id,
        claude: (items[0]?.litellm_params?.model ?? id).toLowerCase().includes("claude"),
        context: least(infos.map((info) => info.max_input_tokens)),
        output: least(infos.map((info) => info.max_output_tokens)),
        tools: all((info) => info.supports_function_calling),
        vision: all((info) => info.supports_vision),
        pdf: all((info) => info.supports_pdf_input),
        reasoning: all((info) => info.supports_reasoning),
        ...(typeof first?.input_cost_per_token === "number" && typeof first.output_cost_per_token === "number"
          ? {
              cost: {
                input: price(first.input_cost_per_token),
                output: price(first.output_cost_per_token),
                cache: {
                  read: price(first.cache_read_input_token_cost ?? 0),
                  write: price(first.cache_creation_input_token_cost ?? 0),
                },
              },
            }
          : {}),
      },
    ]
  })
}

function least(values: readonly (number | null | undefined)[]) {
  const known = values.filter((value): value is number => typeof value === "number" && value > 0)
  return known.length === 0 ? undefined : Math.floor(Math.min(...known))
}

// LiteLLM prices per token; OpenCode per million. Rounding drops the float noise of the conversion.
function price(perToken: number) {
  return Money.USDPerMillionTokens.make(Math.round(perToken * 1e12) / 1e6)
}

// LiteLLM serves its OpenAI routes with and without `/v1`, so both spellings of the URL name the same proxy.
function resolveRoot(input: unknown) {
  if (typeof input !== "string") return undefined
  const url = URL.parse(input.trim())
  if (!url || (url.protocol !== "http:" && url.protocol !== "https:")) return undefined
  return `${url.origin}${url.pathname}`.replace(/\/+$/, "").replace(/\/v1$/, "")
}

function configuredAPIKey(settings: Provider.Settings | undefined) {
  return typeof settings?.apiKey === "string" && settings.apiKey !== "" ? settings.apiKey : undefined
}

function fingerprint(secret: string | undefined) {
  return secret ? SharedCache.fingerprint(secret) : ""
}
