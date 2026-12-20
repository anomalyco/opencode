import { AI } from "@opencode/ai/effect"
import { define } from "@opencode/plugin/effect/plugin"
import type { ProviderEditor } from "@opencode/plugin/effect/provider"
import type { ConfigProvider } from "@opencode/schema/config/provider"
import { Money } from "@opencode/schema/money"
import { Effect, FiberHandle, Option, Result, Schema, Stream } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { isDeepStrictEqual } from "node:util"
import { App } from "../../app.js"
import { Bus } from "../../bus.js"
import { Config } from "../../config.js"
import { Credential } from "../../credential.js"
import { AIHttpClient } from "../../effect/app-node-platform.js"
import { Identity } from "../../identity.js"
import { IntegrationConnection } from "../../integration/connection.js"
import { Model } from "../../model.js"
import { Provider } from "../../provider.js"
import { SharedCache } from "../../shared-cache.js"
import { Variant } from "../../variant.js"
import type { PluginInternal } from "../internal.js"
import { configuredAPIKey, foldProvider } from "./configured.js"
import { catalogModel, chatAuth, fingerprint } from "./gateway.js"

export { catalogModel }

// These discover their models in their own plugins.
const owned = new Set(["bifrost", "kong", "litellm", "portkey"])
const openaiCompatible = "@opencode/ai/providers/openai-compatible"
// LiteLLM omits `mode` for deployments it has no metadata for, and serves "responses" models through chat completions.
const chatModes = new Set(["chat", "responses"])
const maxPages = 50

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

type Target = {
  readonly providerID: Provider.ID
  readonly integrationID: string
  readonly source: ConfigProvider.Discovery
  readonly baseURL: URL
  /** Where the list is, always on the base URL's host. */
  readonly url: string
  readonly identity: string | undefined
  readonly headers: Readonly<Record<string, string>>
  readonly apiKey: string | undefined
  readonly tls: Provider.Settings["tls"]
}

type State = { readonly key: string; readonly models: readonly Listed[] }

/** The gateway refused the credential or token (HTTP 401 or 403). */
export class Rejected extends Schema.TaggedError<Rejected>()("GatewayDiscovery.Rejected", {
  status: Schema.Number,
  reason: Schema.optional(Schema.String),
}) {
  override get message() {
    return `The gateway refused to list models (HTTP ${this.status})`
  }
}

const Count = Schema.optional(Schema.NullOr(Schema.Number))
const Supports = Schema.optional(Schema.NullOr(Schema.Boolean))
const Price = Schema.optional(Schema.NullOr(Schema.String))
const decodeRejection = Schema.decodeUnknownOption(
  Schema.fromJsonString(Schema.Struct({ error: Schema.Struct({ message: Schema.String }) })),
)
const decodeID = Schema.decodeUnknownOption(Schema.Struct({ id: Schema.NonEmptyString }))
const OpenAIPage = Schema.Struct({
  data: Schema.Array(Schema.Unknown),
  has_more: Schema.optional(Schema.NullOr(Schema.Boolean)),
  last_id: Schema.optional(Schema.NullOr(Schema.String)),
})
const OpenRouterPage = Schema.Struct({
  data: Schema.Array(Schema.Unknown),
  next_page_token: Schema.optional(Schema.NullOr(Schema.String)),
})
const OpenRouterModel = Schema.Struct({
  id: Schema.NonEmptyString,
  context_length: Count,
  max_input_tokens: Count,
  max_output_tokens: Count,
  top_provider: Schema.optional(Schema.NullOr(Schema.Struct({ max_completion_tokens: Count }))),
  architecture: Schema.optional(
    Schema.NullOr(
      Schema.Struct({
        input_modalities: Schema.optional(Schema.NullOr(Schema.Array(Schema.String))),
        output_modalities: Schema.optional(Schema.NullOr(Schema.Array(Schema.String))),
      }),
    ),
  ),
  supported_parameters: Schema.optional(Schema.NullOr(Schema.Array(Schema.String))),
  reasoning: Schema.optional(
    Schema.Struct({ supported_efforts: Schema.Array(Schema.NonEmptyString) }).pipe(
      Schema.catchDecoding(() => Effect.succeedNone),
    ),
  ),
  pricing: Schema.optional(
    Schema.NullOr(
      Schema.Struct({ prompt: Price, completion: Price, input_cache_read: Price, input_cache_write: Price }),
    ),
  ),
})
const decodeOpenRouter = Schema.decodeUnknownOption(OpenRouterModel)
const LiteLLMList = Schema.Struct({ data: Schema.Array(Schema.Unknown) })
const Deployment = Schema.Struct({
  model_name: Schema.NonEmptyString,
  model: Schema.optional(Schema.NullOr(Schema.String)),
  base_model: Schema.optional(Schema.NullOr(Schema.String)),
  litellm_params: Schema.optional(
    Schema.NullOr(
      Schema.Struct({
        model: Schema.optional(Schema.NullOr(Schema.String)),
        base_model: Schema.optional(Schema.NullOr(Schema.String)),
      }),
    ),
  ),
  model_info: Schema.optional(
    Schema.NullOr(
      Schema.Struct({
        base_model: Schema.optional(Schema.NullOr(Schema.String)),
        display_name: Schema.optional(Schema.NullOr(Schema.String)),
        mode: Schema.optional(Schema.NullOr(Schema.String)),
        max_input_tokens: Count,
        max_output_tokens: Count,
        supports_function_calling: Supports,
        supports_vision: Supports,
        supports_pdf_input: Supports,
        supports_reasoning: Supports,
        reasoning_effort_levels: Schema.optional(Schema.NullOr(Schema.Array(Schema.String))),
        default_reasoning_effort: Schema.optional(Schema.NullOr(Schema.String)),
        input_cost_per_token: Count,
        output_cost_per_token: Count,
        cache_read_input_token_cost: Count,
        cache_creation_input_token_cost: Count,
      }),
    ),
  ),
})
const decodeDeployment = Schema.decodeUnknownOption(Deployment)
const decodeLiteLLMListed = Schema.decodeUnknownOption(
  Schema.Struct({
    id: Schema.NonEmptyString,
    model: Schema.optional(Schema.NullOr(Schema.String)),
    base_model: Schema.optional(Schema.NullOr(Schema.String)),
    display_name: Schema.optional(Schema.NullOr(Schema.String)),
    mode: Schema.optional(Schema.NullOr(Schema.String)),
    max_input_tokens: Count,
    max_output_tokens: Count,
  }),
)

export const GatewayDiscoveryPlugin = define({
  id: "opencode.provider.discovery",
  effect: Effect.fn(function* (ctx) {
    const config = yield* Config.Service
    const bus = yield* Bus.Service
    const providers = yield* Provider.Service
    const identities = yield* Identity.Service
    const cache = yield* SharedCache.Service
    const http = yield* HttpClient.HttpClient
    const ai = yield* AIHttpClient
    const states = { current: new Map<string, State>() }

    const targets = Effect.fnUntraced(function* () {
      const entries = yield* config.entries()
      // A later document's `discovery` replaces an earlier one's, as for other provider fields.
      const sources = new Map(
        entries.flatMap((entry) =>
          entry.type === "document"
            ? Object.entries(entry.info.providers ?? {}).flatMap(([id, item]) =>
                item.discovery ? [[id, item.discovery] as const] : [],
              )
            : [],
        ),
      )
      const found = yield* Effect.forEach(
        Array.from(sources),
        Effect.fnUntraced(function* ([id, source]): Effect.fn.Return<Target | undefined> {
          if (owned.has(id)) return undefined
          const folded = foldProvider(entries, id)
          const provider = yield* providers.get(Provider.ID.make(id))
          // Named LiteLLM gateways discover their models in LiteLLM's plugin, like the built-in provider.
          if ((folded.canonical ?? provider?.canonical) === "litellm") return undefined
          const configured = folded.settings?.baseURL ?? provider?.settings?.baseURL
          const baseURL = typeof configured === "string" ? URL.parse(configured.trim()) : null
          if (!baseURL || (baseURL.protocol !== "http:" && baseURL.protocol !== "https:")) return undefined
          const url = listURL(source, baseURL)
          if (!url) return undefined
          return {
            url,
            providerID: Provider.ID.make(id),
            integrationID: provider?.integrationID ?? id,
            source,
            baseURL,
            identity: provider?.experimental?.identity ?? folded.identity,
            headers: provider?.headers ?? folded.headers ?? {},
            tls: Provider.tls(folded.settings ?? provider?.settings ?? {}),
            apiKey:
              folded.env.map((name) => process.env[name]).find(Boolean) ??
              configuredAPIKey(provider?.settings) ??
              configuredAPIKey(folded.settings),
          }
        }),
      )
      return found.filter((target) => target !== undefined)
    })

    const refresh = Effect.fn("GatewayDiscovery.refresh")(function* () {
      const prepared = yield* Effect.forEach(
        yield* targets(),
        Effect.fnUntraced(function* (target) {
          // An identity's connection changes on sign-in, but stays the same across token renewals.
          const signIn = target.identity
            ? yield* ctx.integration.connection.active(Identity.integrationID(target.identity))
            : undefined
          const auth = yield* chatAuth(ctx, identities, target).pipe(Effect.result)
          // Without a sign-in for the identity, chat asks for one, so the discovered models go until it signs in again.
          // Any other failure fails chat too, so the list stays as it was.
          if (Result.isFailure(auth))
            return {
              target,
              keep:
                !(auth.failure instanceof Identity.SignInRequiredError) &&
                !(auth.failure instanceof Identity.NotFoundError),
              key: undefined,
              auth: undefined,
            }
          const key = [
            "gateway-discovery",
            target.providerID,
            IntegrationConnection.key(signIn ?? auth.success.connection) ?? "settings",
            auth.success.secret,
            fingerprint(JSON.stringify(target.headers)),
            fingerprint(JSON.stringify(target.tls)),
            target.source.format,
            target.url,
          ].join(":")
          return { target, keep: false, key, auth: auth.success }
        }),
      )
      // A different endpoint or account never shows the previous one's models, even while its own list loads.
      const current = new Map(
        prepared.flatMap((item) => {
          const state = states.current.get(item.target.providerID)
          return state && (item.keep || state.key === item.key) ? [[item.target.providerID, state] as const] : []
        }),
      )
      const removed = current.size !== states.current.size
      states.current = current
      if (removed) yield* ctx.provider.reload()

      yield* Effect.forEach(
        prepared,
        Effect.fnUntraced(function* (item) {
          const auth = item.auth
          if (!item.key || !auth) return
          // A refused key isn't hidden behind its last list. An identity's token can't be renewed on demand yet, so its
          // refusal keeps the list, as any other failure does.
          const named = Boolean(item.target.identity)
          const tls = item.target.tls
          const result = yield* cache
            .get({
              key: item.key,
              load: fetchModels(tls ? ai : http, item.target, auth.headers, ctx.app).pipe(
                Effect.provideService(AI.CurrentTls, tls),
              ),
              keep: (error) => named || !(error instanceof Rejected),
            })
            .pipe(Effect.result)
          const refused = Result.isFailure(result) && result.failure instanceof Rejected ? result.failure : undefined
          // A refused key asks for a new one in /connect; an unreachable gateway leaves the connection as it was.
          if (auth.connection && (Result.isSuccess(result) || refused))
            yield* ctx.integration.connection.status({
              integrationID: item.target.integrationID,
              connection: auth.connection,
              status: refused ? { status: "needs_auth", message: refused.message } : undefined,
            })
          // Publish into this refresh's map only. Shared loads can outlive a change of endpoint or account.
          if (current !== states.current) return
          const id = item.target.providerID
          if (Result.isSuccess(result)) {
            const next = { key: item.key, models: result.success }
            if (isDeepStrictEqual(current.get(id), next)) return
            current.set(id, next)
            return yield* ctx.provider.reload()
          }
          // A refused key's models go until a new one works.
          if (refused && !named && current.delete(id)) yield* ctx.provider.reload()
        }),
        { concurrency: "unbounded", discard: true },
      )
    })

    // What decides each provider's list, without secrets, to tell a change that needs a new load from any other event.
    const inputs = Effect.fnUntraced(function* () {
      return JSON.stringify(
        yield* Effect.forEach(yield* targets(), (target) =>
          ctx.integration.connection
            .active(target.integrationID)
            .pipe(
              Effect.map((connection) => [
                target.providerID,
                target.integrationID,
                target.source,
                target.baseURL.href,
                target.identity,
                fingerprint(target.apiKey),
                fingerprint(JSON.stringify(target.headers)),
                fingerprint(JSON.stringify(target.tls)),
                IntegrationConnection.key(connection),
              ]),
            ),
        ),
      )
    })

    const loading = yield* FiberHandle.make<void, never>()
    const watched = { inputs: yield* inputs() }
    yield* ctx.event.subscribe({ types: ["config.updated", "provider.updated", "integration.updated"] }).pipe(
      Stream.runForEach(() =>
        Effect.gen(function* () {
          const next = yield* inputs()
          if (next === watched.inputs) return
          watched.inputs = next
          yield* FiberHandle.run(loading, refresh())
        }),
      ),
      Effect.forkScoped({ startImmediately: true }),
    )
    // A sign-in or sign-out of an identity, or a switch to another saved key.
    yield* bus.subscribe(Credential.Event.Switched).pipe(
      Stream.runForEach(() => FiberHandle.run(loading, refresh())),
      Effect.forkScoped({ startImmediately: true }),
    )
    yield* FiberHandle.run(loading, refresh())
    // SharedCache measures freshness from when the load finishes.
    yield* FiberHandle.awaitEmpty(loading).pipe(
      Effect.andThen(Effect.sleep(SharedCache.interval)),
      Effect.andThen(FiberHandle.run(loading, refresh(), { onlyIfMissing: true })),
      Effect.forever,
      Effect.forkScoped,
    )

    yield* ctx.provider.transform((editor) => {
      for (const [providerID, state] of states.current) applyDiscoveredModels(editor, providerID, state.models)
    })
  }),
} satisfies PluginInternal.InternalPlugin)

export function applyDiscoveredModels(editor: ProviderEditor, providerID: string, models: readonly Listed[]) {
  const record = editor.get(providerID)
  if (!record) return
  const providerPackage = record.provider.package || openaiCompatible
  for (const item of models) {
    const known = catalogModel(editor, item.id, providerID)
    if (item.chat === false || (known?.type !== undefined && known.type !== "chat")) continue
    editor.models.update(providerID, item.id, (model) => {
      model.modelID = Model.ID.make(item.id)
      model.name = item.name ?? known?.name ?? item.id
      const reported = item.modalities?.filter((input) => input !== "text") ?? []
      // models.dev knows the model's inputs, but an OpenAI-compatible gateway carries text and images, and PDFs
      // only when it says so.
      const inputs = known
        ? known.capabilities.input.filter(
            (input) =>
              !(model.package ?? providerPackage ?? openaiCompatible).endsWith("openai-compatible") ||
              input === "text" ||
              input === "image" ||
              (input === "pdf" && reported.includes("pdf")),
          )
        : ["text" as const]
      // Without anyone's word on a model, tools stay on so it can run an agent, and images stay off so a text-only
      // model never receives one. Config can say otherwise.
      model.capabilities = {
        tools: item.tools ?? known?.capabilities.tools ?? true,
        input: item.modalities ? ["text", ...reported] : inputs,
        output: ["text"],
        ...(known?.capabilities.temperature === undefined ? {} : { temperature: known.capabilities.temperature }),
      }
      if (known) {
        if (known.family) model.family = known.family
        model.limit = { ...known.limit }
        model.time = { ...known.time }
        model.status = known.status
      }
      if (item.context) model.limit.context = item.context
      if (item.input) model.limit.input = item.input
      if (item.output) model.limit.output = item.output
      // Only the gateway's own prices: it may charge more or less than the model's maker.
      model.cost = item.cost ? [item.cost] : []
      const spelled = { ...model, package: model.package ?? providerPackage }
      const effort = item.efforts ?? (known?.variants.length ? known.variants.map((variant) => variant.id) : undefined)
      const reasoning = item.reasoning ?? effort !== undefined
      model.variants = reasoning
        ? [...Variant.resolve(spelled, effort ? Variant.supports({ supported: true, effort }) : undefined)]
        : []
    })
  }
}

// `path` names the list on the base URL's host; without one, the format's usual place next to the base URL.
// A path that would leave the host, such as `/\\other.example`, which URL parsing reads as `//other.example`, names no
// list: discovery sends the provider's credential, so it never goes anywhere chat doesn't.
export function listURL(source: ConfigProvider.Discovery, baseURL: URL) {
  const base = baseURL.pathname.replace(/\/+$/, "")
  const path =
    source.path ?? (source.format === "litellm" ? `${base.replace(/\/v1$/, "")}/v1/model/info` : `${base}/models`)
  const url = URL.parse(path, baseURL.origin)
  return url?.origin === baseURL.origin ? url.href : undefined
}

export function fetchModels(
  http: HttpClient.HttpClient,
  target: Pick<Target, "source" | "url" | "baseURL">,
  headers: Readonly<Record<string, string>>,
  app: App.Info,
): Effect.Effect<readonly Listed[], unknown> {
  const get = <S extends Schema.Top>(url: string, schema: S, params: Record<string, string> = {}) =>
    http
      .execute(
        HttpClientRequest.get(url).pipe(
          HttpClientRequest.acceptJson,
          HttpClientRequest.setHeader("User-Agent", App.useragent(app)),
          HttpClientRequest.setHeaders(headers),
          HttpClientRequest.setUrlParams(params),
        ),
      )
      .pipe(
        Effect.flatMap(
          Effect.fnUntraced(function* (response) {
            if (response.status !== 401 && response.status !== 403)
              return yield* HttpClientResponse.filterStatusOk(response)
            const text = yield* response.text.pipe(Effect.orElseSucceed(() => ""))
            return yield* new Rejected({
              status: response.status,
              reason: Option.getOrUndefined(decodeRejection(text))?.error.message,
            })
          }),
        ),
        Effect.flatMap(HttpClientResponse.schemaBodyJson(schema)),
        Effect.timeout("15 seconds"),
      )
  const url = target.url
  if (target.source.format === "openai")
    return pages((cursor) =>
      get(url, OpenAIPage, cursor ? { after: cursor } : {}).pipe(
        Effect.map((page) => {
          const items = page.data
            .flatMap((raw) => Option.toArray(decodeID(raw)))
            .map((item): Listed => ({ id: item.id }))
          return { items, next: page.has_more ? (page.last_id ?? items.at(-1)?.id) : undefined }
        }),
      ),
    )
  if (target.source.format === "openrouter")
    return pages((cursor) =>
      get(url, OpenRouterPage, cursor ? { page_token: cursor } : {}).pipe(
        Effect.map((page) => ({
          items: page.data.flatMap((raw) => Option.toArray(decodeOpenRouter(raw))).map(openrouter),
          next: page.next_page_token || undefined,
        })),
      ),
    )
  // A key limited to inference routes can't read model info, but its plain list still names what it can call.
  const listed = get(`${target.baseURL.origin}${target.baseURL.pathname.replace(/\/+$/, "")}/models`, LiteLLMList).pipe(
    Effect.map((response) =>
      response.data
        .flatMap((raw) => Option.toArray(decodeLiteLLMListed(raw)))
        .map((item): Listed => {
          const targets = [item.model, item.base_model].filter(
            (target): target is string => typeof target === "string" && target.length > 0,
          )
          const name = item.display_name?.trim()
          return {
            id: item.id,
            ...(name ? { name } : {}),
            plain: true,
            ...(targets.length > 0 ? { targets } : {}),
            ...(item.mode ? { chat: chatModes.has(item.mode) } : {}),
            ...positive("context", item.max_input_tokens),
            ...positive("output", item.max_output_tokens),
          }
        }),
    ),
  )
  return get(url, LiteLLMList).pipe(
    Effect.flatMap((response) => {
      const deployments = response.data.flatMap((raw) => Option.toArray(decodeDeployment(raw)))
      // A gateway in front of the proxy may answer every path with a plain list.
      if (deployments.length === 0 && response.data.length > 0) return listed
      const grouped = litellm(deployments)
      return Effect.tap(Effect.succeed(grouped), (kept) => {
        const known = new Set(kept.filter((item) => item.chat !== false).map((item) => item.id))
        const partial = [...Map.groupBy(deployments, (deployment) => deployment.model_name)]
          .filter(([id, items]) => {
            if (!known.has(id)) return false
            const declared = items.map((item) => item.model_info?.reasoning_effort_levels)
            return declared.some(Array.isArray) && declared.some((levels) => !Array.isArray(levels))
          })
          .map(([id]) => id)
        return partial.length === 0
          ? Effect.void
          : Effect.logDebug("LiteLLM declares reasoning efforts for only some deployments of these models", {
              models: partial,
            })
      })
    }),
    Effect.catchIf(
      (error) => !SharedCache.transient(error),
      () => listed,
    ),
  )
}

// Follows a list's pages until one names no next page, adds nothing new, or there have been `maxPages`.
function pages<E>(
  page: (cursor: string | undefined) => Effect.Effect<{ readonly items: readonly Listed[]; readonly next?: string }, E>,
) {
  return Effect.gen(function* () {
    const found = new Map<string, Listed>()
    for (let count = 0, cursor: string | undefined; count < maxPages; count++) {
      const response = yield* page(cursor)
      const before = found.size
      for (const item of response.items) if (!found.has(item.id)) found.set(item.id, item)
      cursor = response.next
      if (!cursor || found.size === before) break
    }
    return Array.from(found.values())
  })
}

function openrouter(item: typeof OpenRouterModel.Type): Listed {
  const inputs = item.architecture?.input_modalities
  const outputs = item.architecture?.output_modalities
  const parameters = item.supported_parameters
  const input = perMillion(item.pricing?.prompt)
  const output = perMillion(item.pricing?.completion)
  return {
    id: item.id,
    ...(outputs ? { chat: outputs.includes("text") } : {}),
    ...positive("context", item.context_length ?? item.max_input_tokens),
    ...positive("input", item.max_input_tokens),
    ...positive("output", item.max_output_tokens ?? item.top_provider?.max_completion_tokens),
    ...(inputs ? { modalities: modalities(inputs) } : {}),
    ...(item.reasoning ? { efforts: item.reasoning.supported_efforts } : {}),
    ...(parameters
      ? {
          tools: parameters.includes("tools"),
          reasoning: parameters.includes("reasoning") || parameters.includes("reasoning_effort"),
        }
      : {}),
    // Without a cache price, cached tokens are priced as input so a cost is never understated.
    ...(input !== undefined && output !== undefined
      ? {
          cost: {
            input,
            output,
            cache: {
              read: perMillion(item.pricing?.input_cache_read) ?? input,
              write: perMillion(item.pricing?.input_cache_write) ?? input,
            },
          },
        }
      : {}),
  }
}

// One model name can be several deployments LiteLLM balances between, so a request may reach any of them: the model
// gets the smallest limits and only the capabilities all of them report.
function litellm(deployments: readonly (typeof Deployment.Type)[]) {
  return Array.from(Map.groupBy(deployments, (deployment) => deployment.model_name)).map(([id, items]): Listed => {
    const infos = items.map((item) => item.model_info ?? {})
    const first = infos[0]
    const all = (supports: (info: (typeof infos)[number]) => boolean | null | undefined) => {
      const reported = infos.map(supports).filter((value) => typeof value === "boolean")
      return reported.length === 0 ? undefined : reported.length === infos.length && reported.every(Boolean)
    }
    const vision = all((info) => info.supports_vision)
    const pdf = all((info) => info.supports_pdf_input)
    const tools = all((info) => info.supports_function_calling)
    const reasoning = all((info) => info.supports_reasoning)
    const levels = infos.map((info) => info.reasoning_effort_levels)
    const declared = levels.filter((levels): levels is string[] => Array.isArray(levels))
    const efforts =
      declared.length === 0
        ? undefined
        : declared.length === infos.length
          ? [
              ...new Set(
                declared[0].filter((effort) => effort !== "default" && declared.every((list) => list.includes(effort))),
              ),
            ]
          : []
    const defaults = infos.map((info) => info.default_reasoning_effort)
    const defaultEffort =
      new Set(defaults).size === 1 &&
      typeof defaults[0] === "string" &&
      (efforts === undefined || efforts.includes(defaults[0]))
        ? defaults[0]
        : undefined
    const input = typeof first?.input_cost_per_token === "number" ? perToken(first.input_cost_per_token) : undefined
    const output = typeof first?.output_cost_per_token === "number" ? perToken(first.output_cost_per_token) : undefined
    const name = infos.map((info) => info.display_name?.trim()).find(Boolean)
    const upstream = items[0]?.litellm_params?.model
    const targets = Array.from(
      new Set(
        items.flatMap((item) =>
          [
            item.model,
            item.base_model,
            item.litellm_params?.model,
            item.litellm_params?.base_model,
            item.model_info?.base_model,
          ].filter((target): target is string => typeof target === "string" && target.length > 0),
        ),
      ),
    )
    return {
      id,
      ...(name ? { name } : {}),
      ...(typeof upstream === "string" ? { upstream } : {}),
      ...(targets.length > 0 ? { targets } : {}),
      chat: infos.every((info) => !info.mode || chatModes.has(info.mode)),
      ...positive("context", least(infos.map((info) => info.max_input_tokens))),
      ...positive("output", least(infos.map((info) => info.max_output_tokens))),
      ...(vision === undefined && pdf === undefined
        ? {}
        : { modalities: ["text" as const, ...(vision ? ["image" as const] : []), ...(pdf ? ["pdf" as const] : [])] }),
      ...(tools === undefined ? {} : { tools }),
      ...(reasoning === undefined ? {} : { reasoning }),
      ...(efforts !== undefined ? { efforts } : {}),
      ...(defaultEffort !== undefined ? { defaultEffort } : {}),
      ...(input !== undefined && output !== undefined
        ? {
            cost: {
              input,
              output,
              cache: {
                read: perToken(first?.cache_read_input_token_cost ?? first?.input_cost_per_token ?? 0),
                write: perToken(first?.cache_creation_input_token_cost ?? first?.input_cost_per_token ?? 0),
              },
            },
          }
        : {}),
    }
  })
}

function modalities(inputs: readonly string[]) {
  return [
    "text" as const,
    ...(inputs.includes("image") ? ["image" as const] : []),
    ...(inputs.includes("file") || inputs.includes("pdf") ? ["pdf" as const] : []),
  ]
}

function least(values: readonly (number | null | undefined)[]) {
  const known = values.filter((value): value is number => typeof value === "number" && value > 0)
  return known.length === 0 ? undefined : Math.min(...known)
}

function positive<K extends "context" | "input" | "output">(key: K, value: number | null | undefined) {
  return typeof value === "number" && value > 0 ? ({ [key]: Math.floor(value) } as Record<K, number>) : {}
}

// Gateways price per token; OpenCode per million. Rounding drops the float noise of the conversion.
function perToken(value: number) {
  return Money.USDPerMillionTokens.make(Math.round(value * 1e12) / 1e6)
}

function perMillion(value: string | null | undefined) {
  const parsed = value ? Number(value) : Number.NaN
  return Number.isFinite(parsed) && parsed >= 0 ? perToken(parsed) : undefined
}
