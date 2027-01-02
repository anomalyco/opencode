import type { Context } from "@opencode/plugin/effect/plugin"
import type { ProviderEditor } from "@opencode/plugin/effect/provider"
import { Money } from "@opencode/schema/money"
import { Effect, Option, Schema, Stream } from "effect"
import { HttpClientResponse } from "effect/http"
import { Bus } from "../../bus.js"
import { Config } from "../../config.js"
import { Credential } from "../../credential.js"
import { Identity } from "../../identity.js"
import { Model } from "../../model.js"
import { Provider } from "../../provider.js"
import { SharedCache } from "../../shared-cache.js"
import { Variant } from "../../variant.js"
import { configuredAPIKey, foldProvider } from "./configured.js"

// models.dev's IDs for the provider names gateways put before a model ID, where they differ.
const catalogAliases: Record<string, string> = {
  bedrock: "amazon-bedrock",
  fireworks: "fireworks-ai",
  gemini: "google",
  "opencode-zen": "opencode",
  vertex: "google-vertex",
}
// When the catalog a model ID names doesn't know it, its maker's entry has the limits and capabilities.
const makers = ["openai", "anthropic", "google", "xai", "mistral", "deepseek"]
const openaiCompatible = "@opencode/ai/providers/openai-compatible"

/** A secret's fingerprint for a cache or change key, or an empty string without one. */
export function fingerprint(secret: string | undefined) {
  return secret ? SharedCache.fingerprint(secret) : ""
}

/** A provider's folded config and the auth its chat and model-list requests share. */
export function configuration(
  config: Option.Option<Config.Interface>,
  providers: Provider.Interface,
  providerID: Provider.ID,
) {
  const read = Effect.fnUntraced(function* (existing?: Parameters<typeof foldProvider>[0]) {
    const entries = existing ?? (Option.isSome(config) ? yield* config.value.entries() : [])
    return foldProvider(entries, providerID)
  })
  const auth = Effect.fnUntraced(function* (configured: ReturnType<typeof foldProvider>) {
    const provider = yield* providers.get(providerID)
    return {
      identity: provider?.experimental?.identity ?? configured.identity,
      headers: provider?.headers ?? configured.headers ?? {},
      apiKey:
        configured.env.map((name) => process.env[name]).find(Boolean) ??
        configuredAPIKey(provider?.settings) ??
        configuredAPIKey(configured.settings),
    }
  })
  return { read, auth }
}

/** Follows config, provider, integration and identity changes that can change a gateway's model list. */
export function watch<A extends object>(
  ctx: Context,
  input: {
    readonly configured: A
    readonly read: Effect.Effect<A>
    readonly auth: Effect.Effect<{ readonly identity: string | undefined }>
    readonly inputs: Effect.Effect<string>
    readonly models?: (configured: A) => string
    readonly modelsFirst?: boolean
    readonly refresh: Effect.Effect<void>
  },
) {
  return Effect.gen(function* () {
    const bus = yield* Bus.Service
    const watched = { inputs: yield* input.inputs, models: input.models?.(input.configured) }
    const reloadModels = () =>
      Effect.gen(function* () {
        if (!input.models) return
        const models = input.models(input.configured)
        if (models === watched.models) return
        watched.models = models
        yield* ctx.provider.reload()
      })
    // Config's own plugin applies the provider's headers, key and env variables after this one starts, and again after
    // each config change, so discovery follows the catalog as well as the config.
    yield* ctx.event.subscribe({ types: ["config.updated", "provider.updated", "integration.updated"] }).pipe(
      Stream.runForEach(() =>
        Effect.gen(function* () {
          Object.assign(input.configured, yield* input.read)
          if (input.modelsFirst) yield* reloadModels()
          const next = yield* input.inputs
          if (!input.modelsFirst) yield* reloadModels()
          if (next === watched.inputs) return
          watched.inputs = next
          yield* ctx.integration.reload()
          yield* input.refresh
        }),
      ),
      Effect.forkScoped({ startImmediately: true }),
    )
    // An identity keeps its sign-in under its own integration, so signing in or out of it switches no gateway credential.
    yield* bus.subscribe(Credential.Event.Switched).pipe(
      Stream.filterEffect((event) =>
        input.auth.pipe(
          Effect.map(
            (request) =>
              request.identity !== undefined && event.data.integrationID === Identity.integrationID(request.identity),
          ),
        ),
      ),
      Stream.runForEach(() => input.refresh),
      Effect.forkScoped({ startImmediately: true }),
    )
  })
}

/**
 * What a chat request to a provider authenticates with, for the gateway's other requests such as its model list. A
 * provider that names an identity sends what `Identity.requestHeaders` gives chat, and never a key. Otherwise the active connection's key or sign-in (unless `allowOAuth` is false), else `apiKey`, goes in `Authorization: Bearer` unless `bearer` is false.
 * `{identity:<id>}` in header values is filled in either way. `secret` stands for the credential in cache keys: an
 * identity's token changes on every renewal, but the person it names stays the same.
 */
export const chatAuth = Effect.fnUntraced(function* (
  ctx: Context,
  identities: Identity.Interface,
  input: {
    readonly integrationID: string
    readonly identity: string | undefined
    readonly headers: Readonly<Record<string, string>>
    readonly apiKey: string | undefined
    readonly connection?: Effect.Success<ReturnType<Context["integration"]["connection"]["active"]>>
    readonly bearer?: boolean
    readonly allowOAuth?: boolean
  },
): Effect.fn.Return<
  {
    readonly connection: Effect.Success<ReturnType<Context["integration"]["connection"]["active"]>>
    readonly credential: Credential.Value | undefined
    readonly headers: Record<string, string>
    readonly secret: string
  },
  Identity.Error
> {
  const named = input.identity
  if (named) {
    const token = yield* identities.token(named)
    const filled = yield* identities.headers(input.headers)
    return {
      connection: undefined,
      credential: undefined,
      headers: Identity.requestHeaders({ identity: named, token, headers: input.headers, filled }) ?? {},
      secret: `identity:${named}`,
    }
  }
  const connection =
    "connection" in input ? input.connection : yield* ctx.integration.connection.active(input.integrationID)
  const credential = connection
    ? yield* ctx.integration.connection.resolve(connection).pipe(Effect.orElseSucceed(() => undefined))
    : undefined
  const oauth = credential?.type === "oauth" && input.allowOAuth !== false
  const key = credential?.type === "key" ? credential.key : oauth ? credential.access : input.apiKey
  const headers = (yield* identities.headers(input.headers)) ?? {}
  return {
    connection,
    credential,
    headers: key && input.bearer !== false ? Identity.bearer(headers, key) : headers,
    // A sign-in's token changes on every renewal too.
    secret: oauth ? "sign-in" : fingerprint(key),
  }
})

/** The gateway refused the credential or token (HTTP 401 or 403). */
export class Rejected extends Schema.TaggedError<Rejected>()("GatewayDiscovery.Rejected", {
  status: Schema.Number,
  reason: Schema.optional(Schema.String),
  prefix: Schema.optional(Schema.String),
}) {
  override get message() {
    if (!this.prefix) return `The gateway refused to list models (HTTP ${this.status})`
    return `${this.prefix} (HTTP ${this.status})${this.reason ? `: ${this.reason}` : ""}`
  }
}

/** Applies a gateway list's status handling before decoding its successful body. */
export const filterStatus = Effect.fnUntraced(function* (
  response: HttpClientResponse.HttpClientResponse,
  prefix: string | undefined,
  reason: (body: string) => string | undefined,
) {
  if (response.status !== 401 && response.status !== 403) return yield* HttpClientResponse.filterStatusOk(response)
  const text = yield* response.text.pipe(Effect.orElseSucceed(() => ""))
  return yield* new Rejected({ status: response.status, reason: reason(text), prefix })
})

/** A model a gateway lists, with what it reports about it. Anything unset is unknown, not false. */
export interface Listed {
  readonly id: string
  /** Display name reported by the gateway, when it provides one. */
  readonly name?: string
  /** The model the gateway sends it to, when the gateway says. */
  readonly upstream?: string
  /** Other model names the gateway says its target goes by, for finding it on models.dev. */
  readonly targets?: readonly string[]
  /** From a plain list that reports no capabilities, such as LiteLLM's `/v1/models` fallback. */
  readonly plain?: boolean
  readonly chat?: boolean
  readonly context?: number
  readonly input?: number
  readonly output?: number
  readonly modalities?: readonly ("text" | "image" | "pdf")[]
  readonly tools?: boolean
  readonly reasoning?: boolean
  readonly efforts?: readonly string[]
  readonly defaultEffort?: string
  readonly cost?: Model.Info["cost"][number]
}

/** Projects gateway-reported models onto models.dev, retaining LiteLLM's distinct alias and fallback rules. */
export function applyDiscoveredModels(
  editor: ProviderEditor,
  providerID: string,
  models: readonly Listed[],
  lite?: { readonly configured: ReadonlySet<string>; readonly package: string },
) {
  const record = editor.get(providerID)
  if (!record) return
  const providerPackage = record.provider.package || openaiCompatible
  for (const item of models) {
    const candidates = lite ? [item.upstream, ...(item.targets ?? []), item.id] : [item.id]
    const known = candidates
      .filter((id): id is string => id !== undefined && id.length > 0)
      .map((id) => catalogModel(editor, id, providerID))
      .find((model) => model !== undefined)
    if (item.chat === false || (known?.type !== undefined && known.type !== "chat" && !lite?.configured.has(item.id)))
      continue
    editor.models.update(providerID, item.id, (model) => {
      model.modelID = Model.ID.make(item.id)
      model.name =
        item.name?.trim() ||
        (lite && known && item.id !== known.id && item.id !== `${known.providerID}/${known.id}`
          ? `${known.name} (${item.id})`
          : (known?.name ?? item.id))
      if (!lite || !item.plain || !lite.configured.has(item.id)) {
        const reported = item.modalities?.filter((input) => input !== "text") ?? []
        // models.dev knows the model's inputs, but an OpenAI-compatible gateway carries text and images, and PDFs
        // only when it says so.
        const inputs = item.modalities
          ? ["text", ...reported]
          : known
            ? known.capabilities.input.filter(
                (input) =>
                  !(model.package ?? lite?.package ?? providerPackage ?? openaiCompatible).endsWith(
                    "openai-compatible",
                  ) ||
                  input === "text" ||
                  input === "image" ||
                  (input === "pdf" && reported.includes("pdf")),
              )
            : ["text" as const]
        // Generic discovery defaults unknown tools on; LiteLLM defaults them off. A configured model whose plain
        // LiteLLM list reports no capabilities keeps its own above.
        model.capabilities = {
          tools: item.tools ?? known?.capabilities.tools ?? !lite,
          input: inputs,
          output: ["text"],
          ...(known?.capabilities.temperature === undefined ? {} : { temperature: known.capabilities.temperature }),
        }
      }
      if (known) {
        if (known.family) model.family = known.family
        model.limit = { ...known.limit }
        model.time = { ...known.time }
        model.status = known.status
      }
      if (item.context) model.limit.context = item.context
      if (!lite && item.input) model.limit.input = item.input
      if (item.output) model.limit.output = item.output
      // Only the gateway's own prices: it may charge more or less than the model's maker.
      if (item.cost || !lite) model.cost = item.cost ? [item.cost] : []
      if (lite && (item.upstream ?? item.id).toLowerCase().includes("claude"))
        model.compatibility = { cacheFormat: "anthropic", ...model.compatibility }
      const spelled = { ...model, package: lite?.package ?? model.package ?? providerPackage }
      const effort = item.efforts ?? (known?.variants.length ? known.variants.map((variant) => variant.id) : undefined)
      const reasoning = item.reasoning ?? effort !== undefined
      model.variants = reasoning
        ? [...Variant.resolve(spelled, effort ? Variant.supports({ supported: true, effort }) : undefined)]
        : []
      // The default only sticks when it names a variant that is offered, the generic ladder included.
      if (
        lite &&
        reasoning &&
        item.defaultEffort !== undefined &&
        model.variants.some((variant) => variant.id === item.defaultEffort)
      )
        model.settings = { ...model.settings, reasoningEffort: item.defaultEffort }
    })
  }
}

/**
 * A gateway's model ID's entry on models.dev, from the catalog a `<provider>/` prefix names, then the model makers'.
 * A Portkey-style `@<slug>/` prefix names no catalog. `self`, the gateway's own provider, is never looked in.
 */
export function catalogModel(editor: ProviderEditor, id: string, self: string) {
  const slash = id.indexOf("/")
  const prefix = slash > 0 && !id.startsWith("@") ? id.slice(0, slash) : undefined
  const bare = slash > 0 ? id.slice(slash + 1) : id
  return catalogLookup(editor, prefix, [id, bare], self)
}

/** Bifrost's bare model ID in its provider's models.dev catalog, else in its maker's. */
export function catalogBare(editor: ProviderEditor, prefix: string | undefined, bare: string) {
  return catalogLookup(editor, prefix, [bare])
}

function catalogLookup(editor: ProviderEditor, prefix: string | undefined, ids: readonly string[], self?: string) {
  const own = prefix ? (catalogAliases[prefix] ?? prefix) : undefined
  const catalogs = [...(own ? [own] : []), ...makers.filter((maker) => maker !== own)].filter((item) => item !== self)
  return ids
    .flatMap((candidate) => catalogs.map((catalog) => editor.get(Provider.ID.make(catalog))?.models.get(candidate)))
    .find((model) => model !== undefined && model.enabled)
}

export function positive(value: number | null | undefined) {
  return typeof value === "number" && value > 0 ? Math.floor(value) : undefined
}

export function perToken(value: number) {
  return Money.USDPerMillionTokens.make(Math.round(value * 1e12) / 1e6)
}

/** Gateway decimal prices per token, converted to OpenCode's price per million without float noise. */
export function pricing(
  value:
    | {
        readonly prompt?: string | null
        readonly completion?: string | null
        readonly input_cache_read?: string | null
        readonly input_cache_write?: string | null
      }
    | null
    | undefined,
): Model.Info["cost"][number] | undefined {
  const perMillion = (price: string | null | undefined) => {
    const parsed = price ? Number(price) : Number.NaN
    return Number.isFinite(parsed) && parsed >= 0 ? perToken(parsed) : undefined
  }
  const input = perMillion(value?.prompt)
  const output = perMillion(value?.completion)
  if (input === undefined || output === undefined) return undefined
  // Without a cache price, cached tokens are priced as input so a cost is never understated.
  return {
    input,
    output,
    cache: {
      read: perMillion(value?.input_cache_read) ?? input,
      write: perMillion(value?.input_cache_write) ?? input,
    },
  }
}
