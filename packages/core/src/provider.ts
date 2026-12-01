export * as Provider from "./provider.js"

import { Context, Effect, Layer, Option, Schema, Stream, Struct } from "effect"
import { Provider } from "@opencode/schema/provider"
import { Model } from "@opencode/schema/model"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { HttpTimeout, type ProviderPackage } from "@opencode/ai/effect"
import { Npm } from "@opencode/util/npm"
import type { DeepMutable } from "./schema.js"
import { importModule, resolveModule } from "@opencode/util/runtime-import"
import { Bus } from "./bus.js"
import { Integration } from "./integration.js"
import { State } from "./state.js"
import { IntegrationConnection } from "./integration/connection.js"
import { Credential } from "@opencode/schema/credential"
import { Location } from "./location.js"
import { freeze } from "immer"
import { AISDKNative } from "./aisdk-native.js"

export { AISDK_PREFIX, aisdk, isAISDK, mergeHeaders, mergeOverlay, packageName } from "./aisdk-native.js"

export const ID = Provider.ID
export type ID = typeof ID.Type

export class LoadError extends Schema.TaggedError<LoadError>()("Provider.LoadError", {
  package: Schema.String,
  cause: Schema.Defect(),
}) {}

const packages = new Map<string, Promise<unknown>>()
const builtins = new Map<string, () => Promise<unknown>>([
  ["@opencode/ai/providers/alibaba", () => import("@opencode/ai/providers/alibaba")],
  ["@opencode/ai/providers/alibaba/chat", () => import("@opencode/ai/providers/alibaba/chat")],
  ["@opencode/ai/providers/alibaba/messages", () => import("@opencode/ai/providers/alibaba/messages")],
  ["@opencode/ai/providers/alibaba/responses", () => import("@opencode/ai/providers/alibaba/responses")],
  ["@opencode/ai/providers/alibaba/images", () => import("@opencode/ai/providers/alibaba/images")],
  ["@opencode/ai/providers/alibaba/embeddings", () => import("@opencode/ai/providers/alibaba/embeddings")],
  ["@opencode/ai/providers/amazon-bedrock", () => import("@opencode/ai/providers/amazon-bedrock")],
  ["@opencode/ai/providers/amazon-bedrock/mantle", () => import("@opencode/ai/providers/amazon-bedrock/mantle")],
  [
    "@opencode/ai/providers/amazon-bedrock/mantle/chat",
    () => import("@opencode/ai/providers/amazon-bedrock/mantle/chat"),
  ],
  [
    "@opencode/ai/providers/amazon-bedrock/mantle/messages",
    () => import("@opencode/ai/providers/amazon-bedrock/mantle/messages"),
  ],
  [
    "@opencode/ai/providers/amazon-bedrock/mantle/responses",
    () => import("@opencode/ai/providers/amazon-bedrock/mantle/responses"),
  ],
  ["@opencode/ai/providers/anthropic", () => import("@opencode/ai/providers/anthropic")],
  ["@opencode/ai/providers/anthropic-compatible", () => import("@opencode/ai/providers/anthropic-compatible")],
  ["@opencode/ai/providers/azure", () => import("@opencode/ai/providers/azure")],
  ["@opencode/ai/providers/azure/chat", () => import("@opencode/ai/providers/azure/chat")],
  ["@opencode/ai/providers/azure/responses", () => import("@opencode/ai/providers/azure/responses")],
  ["@opencode/ai/providers/azure/images", () => import("@opencode/ai/providers/azure/images")],
  ["@opencode/ai/providers/azure/embeddings", () => import("@opencode/ai/providers/azure/embeddings")],
  ["@opencode/ai/providers/azure/messages", () => import("@opencode/ai/providers/azure/messages")],
  ["@opencode/ai/providers/baseten", () => import("@opencode/ai/providers/baseten")],
  ["@opencode/ai/providers/baseten/decisions", () => import("@opencode/ai/providers/baseten/decisions")],
  ["@opencode/ai/providers/byteplus/videos", () => import("@opencode/ai/providers/byteplus/videos")],
  ["@opencode/ai/providers/cerebras", () => import("@opencode/ai/providers/cerebras")],
  ["@opencode/ai/providers/cloudflare-ai-gateway", () => import("@opencode/ai/providers/cloudflare-ai-gateway")],
  [
    "@opencode/ai/providers/cloudflare-ai-gateway/decisions",
    () => import("@opencode/ai/providers/cloudflare-ai-gateway/decisions"),
  ],
  ["@opencode/ai/providers/cloudflare-workers-ai", () => import("@opencode/ai/providers/cloudflare-workers-ai")],
  [
    "@opencode/ai/providers/cloudflare-workers-ai/decisions",
    () => import("@opencode/ai/providers/cloudflare-workers-ai/decisions"),
  ],
  [
    "@opencode/ai/providers/cloudflare-workers-ai/images",
    () => import("@opencode/ai/providers/cloudflare-workers-ai/images"),
  ],
  ["@opencode/ai/providers/cohere", () => import("@opencode/ai/providers/cohere")],
  ["@opencode/ai/providers/cohere/chat", () => import("@opencode/ai/providers/cohere/chat")],
  ["@opencode/ai/providers/cohere/embeddings", () => import("@opencode/ai/providers/cohere/embeddings")],
  ["@opencode/ai/providers/deepinfra", () => import("@opencode/ai/providers/deepinfra")],
  ["@opencode/ai/providers/deepinfra/embeddings", () => import("@opencode/ai/providers/deepinfra/embeddings")],
  ["@opencode/ai/providers/deepseek", () => import("@opencode/ai/providers/deepseek")],
  ["@opencode/ai/providers/digitalocean", () => import("@opencode/ai/providers/digitalocean")],
  ["@opencode/ai/providers/digitalocean/decisions", () => import("@opencode/ai/providers/digitalocean/decisions")],
  ["@opencode/ai/providers/digitalocean/embeddings", () => import("@opencode/ai/providers/digitalocean/embeddings")],
  ["@opencode/ai/providers/digitalocean/images", () => import("@opencode/ai/providers/digitalocean/images")],
  ["@opencode/ai/providers/digitalocean/responses", () => import("@opencode/ai/providers/digitalocean/responses")],
  ["@opencode/ai/providers/fireworks", () => import("@opencode/ai/providers/fireworks")],
  ["@opencode/ai/providers/fireworks/embeddings", () => import("@opencode/ai/providers/fireworks/embeddings")],
  ["@opencode/ai/providers/google", () => import("@opencode/ai/providers/google")],
  ["@opencode/ai/providers/google/decisions", () => import("@opencode/ai/providers/google/decisions")],
  ["@opencode/ai/providers/google/interactions", () => import("@opencode/ai/providers/google/interactions")],
  ["@opencode/ai/providers/google/embeddings", () => import("@opencode/ai/providers/google/embeddings")],
  ["@opencode/ai/providers/google/images", () => import("@opencode/ai/providers/google/images")],
  ["@opencode/ai/providers/google/videos", () => import("@opencode/ai/providers/google/videos")],
  ["@opencode/ai/providers/google-vertex", () => import("@opencode/ai/providers/google-vertex")],
  ["@opencode/ai/providers/google-vertex/chat", () => import("@opencode/ai/providers/google-vertex/chat")],
  ["@opencode/ai/providers/google-vertex/gemini", () => import("@opencode/ai/providers/google-vertex/gemini")],
  [
    "@opencode/ai/providers/google-vertex/interactions",
    () => import("@opencode/ai/providers/google-vertex/interactions"),
  ],
  ["@opencode/ai/providers/google-vertex/messages", () => import("@opencode/ai/providers/google-vertex/messages")],
  ["@opencode/ai/providers/google-vertex/mistral", () => import("@opencode/ai/providers/google-vertex/mistral")],
  ["@opencode/ai/providers/google-vertex/responses", () => import("@opencode/ai/providers/google-vertex/responses")],
  ["@opencode/ai/providers/google-vertex/embeddings", () => import("@opencode/ai/providers/google-vertex/embeddings")],
  ["@opencode/ai/providers/google-vertex/images", () => import("@opencode/ai/providers/google-vertex/images")],
  ["@opencode/ai/providers/google-vertex-messages", () => import("@opencode/ai/providers/google-vertex-messages")],
  ["@opencode/ai/providers/groq", () => import("@opencode/ai/providers/groq")],
  ["@opencode/ai/providers/meta", () => import("@opencode/ai/providers/meta")],
  ["@opencode/ai/providers/meta/chat", () => import("@opencode/ai/providers/meta/chat")],
  ["@opencode/ai/providers/meta/images", () => import("@opencode/ai/providers/meta/images")],
  ["@opencode/ai/providers/meta/messages", () => import("@opencode/ai/providers/meta/messages")],
  ["@opencode/ai/providers/meta/responses", () => import("@opencode/ai/providers/meta/responses")],
  ["@opencode/ai/providers/minimax", () => import("@opencode/ai/providers/minimax")],
  ["@opencode/ai/providers/minimax/chat", () => import("@opencode/ai/providers/minimax/chat")],
  ["@opencode/ai/providers/minimax/images", () => import("@opencode/ai/providers/minimax/images")],
  ["@opencode/ai/providers/minimax/messages", () => import("@opencode/ai/providers/minimax/messages")],
  ["@opencode/ai/providers/minimax/responses", () => import("@opencode/ai/providers/minimax/responses")],
  ["@opencode/ai/providers/minimax/videos", () => import("@opencode/ai/providers/minimax/videos")],
  ["@opencode/ai/providers/mistral", () => import("@opencode/ai/providers/mistral")],
  ["@opencode/ai/providers/moonshot", () => import("@opencode/ai/providers/moonshot")],
  ["@opencode/ai/providers/moonshot/chat", () => import("@opencode/ai/providers/moonshot/chat")],
  ["@opencode/ai/providers/moonshot/messages", () => import("@opencode/ai/providers/moonshot/messages")],
  ["@opencode/ai/providers/moonshot/responses", () => import("@opencode/ai/providers/moonshot/responses")],
  ["@opencode/ai/providers/openai", () => import("@opencode/ai/providers/openai")],
  ["@opencode/ai/providers/openai/chat", () => import("@opencode/ai/providers/openai/chat")],
  ["@opencode/ai/providers/openai/responses", () => import("@opencode/ai/providers/openai/responses")],
  ["@opencode/ai/providers/openai/images", () => import("@opencode/ai/providers/openai/images")],
  ["@opencode/ai/providers/openai/embeddings", () => import("@opencode/ai/providers/openai/embeddings")],
  ["@opencode/ai/providers/openai-compatible", () => import("@opencode/ai/providers/openai-compatible")],
  [
    "@opencode/ai/providers/openai-compatible/responses",
    () => import("@opencode/ai/providers/openai-compatible/responses"),
  ],
  ["@opencode/ai/providers/openai-compatible/images", () => import("@opencode/ai/providers/openai-compatible/images")],
  [
    "@opencode/ai/providers/openai-compatible/decisions",
    () => import("@opencode/ai/providers/openai-compatible/decisions"),
  ],
  [
    "@opencode/ai/providers/openai-compatible/embeddings",
    () => import("@opencode/ai/providers/openai-compatible/embeddings"),
  ],
  [
    "@opencode/ai/providers/openai-compatible-responses",
    () => import("@opencode/ai/providers/openai-compatible-responses"),
  ],
  ["@opencode/ai/providers/opencode/decisions", () => import("@opencode/ai/providers/opencode/decisions")],
  ["@opencode/ai/providers/openrouter", () => import("@opencode/ai/providers/openrouter")],
  ["@opencode/ai/providers/openrouter/decisions", () => import("@opencode/ai/providers/openrouter/decisions")],
  ["@opencode/ai/providers/openrouter/embeddings", () => import("@opencode/ai/providers/openrouter/embeddings")],
  ["@opencode/ai/providers/openrouter/images", () => import("@opencode/ai/providers/openrouter/images")],
  ["@opencode/ai/providers/openrouter/videos", () => import("@opencode/ai/providers/openrouter/videos")],
  ["@opencode/ai/providers/openrouter/responses", () => import("@opencode/ai/providers/openrouter/responses")],
  ["@opencode/ai/providers/togetherai", () => import("@opencode/ai/providers/togetherai")],
  ["@opencode/ai/providers/typesafe-ai/decisions", () => import("@opencode/ai/providers/typesafe-ai/decisions")],
  ["@opencode/ai/providers/venice", () => import("@opencode/ai/providers/venice")],
  ["@opencode/ai/providers/venice/responses", () => import("@opencode/ai/providers/venice/responses")],
  ["@opencode/ai/providers/volcengine/videos", () => import("@opencode/ai/providers/volcengine/videos")],
  ["@opencode/ai/providers/vercel-ai-gateway", () => import("@opencode/ai/providers/vercel-ai-gateway")],
  ["@opencode/ai/providers/vercel-ai-gateway/chat", () => import("@opencode/ai/providers/vercel-ai-gateway/chat")],
  [
    "@opencode/ai/providers/vercel-ai-gateway/messages",
    () => import("@opencode/ai/providers/vercel-ai-gateway/messages"),
  ],
  [
    "@opencode/ai/providers/vercel-ai-gateway/responses",
    () => import("@opencode/ai/providers/vercel-ai-gateway/responses"),
  ],
  [
    "@opencode/ai/providers/vercel-ai-gateway/decisions",
    () => import("@opencode/ai/providers/vercel-ai-gateway/decisions"),
  ],
  ["@opencode/ai/providers/vercel-ai-gateway/images", () => import("@opencode/ai/providers/vercel-ai-gateway/images")],
  [
    "@opencode/ai/providers/vercel-ai-gateway/embeddings",
    () => import("@opencode/ai/providers/vercel-ai-gateway/embeddings"),
  ],
  ["@opencode/ai/providers/xai", () => import("@opencode/ai/providers/xai")],
  ["@opencode/ai/providers/xai/images", () => import("@opencode/ai/providers/xai/images")],
  ["@opencode/ai/providers/xai/videos", () => import("@opencode/ai/providers/xai/videos")],
  ["@opencode/ai/providers/zai", () => import("@opencode/ai/providers/zai")],
  ["@opencode/ai/providers/zai/chat", () => import("@opencode/ai/providers/zai/chat")],
  ["@opencode/ai/providers/zai/images", () => import("@opencode/ai/providers/zai/images")],
  ["@opencode/ai/providers/zai-coding-plan", () => import("@opencode/ai/providers/zai-coding-plan")],
  ["@opencode/ai/providers/zai-coding-plan/chat", () => import("@opencode/ai/providers/zai-coding-plan/chat")],
  ["@opencode/ai/providers/zai-coding-plan/messages", () => import("@opencode/ai/providers/zai-coding-plan/messages")],
  [
    "@opencode/ai/providers/zai-coding-plan/responses",
    () => import("@opencode/ai/providers/zai-coding-plan/responses"),
  ],
])

/** Native `@opencode/ai/providers/*` entrypoints bundled with Core and loadable by name from config. */
export const builtinPackages: ReadonlySet<string> = new Set(builtins.keys())

export const loadPackage = Effect.fn("Provider.loadPackage")(function* (input: string, npm?: Npm.Interface) {
  const specifier = AISDKNative.packageName(input)
  const builtin = builtins.get(specifier)
  if (builtin) return yield* importPackage(specifier, specifier, builtin)
  const resolved = yield* Effect.sync(() => {
    if (specifier.startsWith("file://") || specifier.startsWith("@opencode/ai/")) return specifier
    try {
      return import.meta.resolve(specifier)
    } catch {
      return undefined
    }
  })
  if (resolved) return yield* importPackage(specifier, resolved)
  if (!npm) {
    return yield* new LoadError({
      package: specifier,
      cause: new Error(`Provider package ${specifier} is not installed`),
    })
  }
  const parts = specifier.split("/")
  const root = specifier.startsWith("@") ? parts.slice(0, 2).join("/") : (parts[0] ?? specifier)
  const installed = yield* npm.add(root).pipe(Effect.mapError((cause) => new LoadError({ package: specifier, cause })))
  const entrypoint = yield* Effect.try({
    try: () => resolveModule(specifier, installed.directory),
    catch: (cause) => new LoadError({ package: specifier, cause }),
  })
  return yield* importPackage(specifier, entrypoint)
})

const settingsKeys = Struct.keys(Provider.Settings.schema.fields)
const providerOnlyKeys = settingsKeys.filter((key) => !(key in Model.Settings.schema.fields))

/** The provider options: every settings key OpenCode doesn't read itself. */
export function nativeSettings(settings: Settings) {
  return Struct.omit(settings, settingsKeys)
}

/** Settings a model inherits from its provider. */
export function modelSettings(settings: Settings | undefined) {
  return settings && Struct.omit(settings, providerOnlyKeys)
}

const decodeTimeout = Schema.decodeUnknownOption(HttpTimeout)

/** Applied to `headerTimeout` when provider settings leave it unset or invalid. */
export const DEFAULT_TIMEOUT_MS = 300_000

/**
 * Replaces `DEFAULT_TIMEOUT_MS` for model families that can send no response headers for minutes: Gemini while it
 * thinks before a large tool call, and DeepSeek while a request waits in its queue.
 */
export const LONG_HEADER_TIMEOUT_MS = 600_000
const longHeaderFamilies = ["gemini", "deepseek"]

/**
 * Applied to `chunkTimeout` when provider settings leave it unset or invalid. Some providers, such as DeepSeek, have
 * specifically asked clients to allow at least 15 minutes, because their models can stream nothing for minutes while
 * they reason.
 */
export const DEFAULT_CHUNK_TIMEOUT_MS = 900_000

/** One timeout setting without a default; invalid values are dropped. */
export function timeout(value: unknown) {
  return Option.getOrUndefined(decodeTimeout(value))
}

/**
 * Request timeouts from provider settings, resolved for every route. `timeout` has no default. The model's catalog
 * `family` (`gemini-pro`, `deepseek-flash`, ...) picks the `headerTimeout` default.
 */
export function timeouts(settings: Readonly<Record<string, unknown>>, family?: string) {
  return {
    timeout: timeout(settings.timeout),
    headerTimeout:
      timeout(settings.headerTimeout) ??
      (longHeaderFamilies.some((prefix) => family?.startsWith(prefix)) ? LONG_HEADER_TIMEOUT_MS : DEFAULT_TIMEOUT_MS),
    chunkTimeout: timeout(settings.chunkTimeout) ?? DEFAULT_CHUNK_TIMEOUT_MS,
  }
}

const decodeEncoding = Schema.decodeUnknownOption(Provider.Encoding)

/** Request body encoding from provider or model settings; invalid values are dropped. */
export function encoding(settings: Readonly<Record<string, unknown>>) {
  return Option.getOrUndefined(decodeEncoding(settings.encoding))
}

const decodeTls = Schema.decodeUnknownOption(Provider.Tls)

/** Client certificate from provider settings. An empty `cert` or `key`, such as a missing `{file:}`, leaves it unset. */
export function tls(settings: Readonly<Record<string, unknown>>) {
  const value = Option.getOrUndefined(decodeTls(settings.tls))
  return value?.cert && value.key ? value : undefined
}

export const Request = Provider.Request
export type Request = Provider.Request

export const Compaction = Provider.Compaction
export type Compaction = Provider.Compaction

export const Cache = Provider.Cache
export type Cache = Provider.Cache

export const Transport = Provider.Transport
export type Transport = Provider.Transport

export const Settings = Provider.Settings
export type Settings = Provider.Settings

export const Info = Provider.Info
export type Info = Provider.Info

export type MutableInfo = DeepMutable<Info>

export { Event } from "@opencode/schema/provider"

/** Provider metadata owns its drafts; model definitions remain immutable inputs. */
export type Definition = {
  readonly provider: Info
  readonly models: ReadonlyMap<Model.ID, Model.Info>
  readonly sourceConnection?: IntegrationConnection.Info
}

export type Hydrator = (ids: ReadonlySet<ID>) => Effect.Effect<boolean>

export type Refresher = (id: ID) => Effect.Effect<boolean>

export interface Editor {
  readonly list: () => readonly Definition[]
  readonly get: (providerID: ID) => Definition | undefined
  readonly add: (definition: {
    readonly info: Info
    readonly models: readonly Model.Info[]
    readonly sourceConnection?: IntegrationConnection.Info
    /** Populates models on demand when this provider becomes available or a transform reads its models. */
    readonly hydrate?: Hydrator
    /** Refreshes a single provider's inventory on demand (e.g. after a model miss). */
    readonly refresh?: Refresher
  }) => void
  readonly update: (providerID: ID, update: (provider: MutableInfo) => void) => void
  readonly remove: (providerID: ID) => void
  readonly models: {
    readonly set: (providerID: ID, models: readonly Model.Info[]) => void
    readonly update: (providerID: ID, modelID: Model.ID, update: (model: DeepMutable<Model.Info>) => void) => void
    readonly remove: (providerID: ID, modelID: Model.ID) => void
  }
}

export interface Snapshot {
  readonly records: ReadonlyMap<ID, Definition>
  readonly available: readonly Definition[]
  readonly providers: readonly Info[]
}

export interface Interface extends State.Transformable<Editor> {
  readonly get: (providerID: ID) => Effect.Effect<Info | undefined>
  readonly all: () => Effect.Effect<readonly Info[]>
  readonly available: () => Effect.Effect<readonly Info[]>
  /** Internal definition/access snapshot; raw model inventories never cross the HTTP API. */
  readonly snapshot: () => Effect.Effect<Snapshot>
  /** Refreshes a single available provider's models on demand. Returns true when updated. */
  readonly refresh?: (providerID: ID) => Effect.Effect<boolean>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Provider") {}

// Every location references the same index for a shared immutable definition array.
const definitions = new WeakMap<readonly Model.Info[], Map<ID, ReadonlyMap<Model.ID, Model.Info>>>()
function index(providerID: ID, models: readonly Model.Info[]) {
  const indexes = definitions.get(models) ?? new Map<ID, ReadonlyMap<Model.ID, Model.Info>>()
  const cached = indexes.get(providerID)
  if (cached) return cached
  // Model shares these definitions without copying, so a foreign definition takes this provider's identity here.
  const result = freeze(
    new Map(models.map((model) => [model.id, model.providerID === providerID ? model : { ...model, providerID }])),
    true,
  )
  indexes.set(providerID, result)
  definitions.set(models, indexes)
  return result
}

// Empty Map sentinel for unhydrated providers: checking `.size` stays passive, while any
// lookup or iteration records the provider ID so snapshot() hydrates it before publishing.
class UnhydratedModelsMap extends Map<Model.ID, Model.Info> {
  readonly #onRead: () => void
  constructor(onRead: () => void) {
    super()
    this.#onRead = onRead
  }
  override get(key: Model.ID) {
    this.#onRead()
    return super.get(key)
  }
  override has(key: Model.ID) {
    this.#onRead()
    return super.has(key)
  }
  override entries() {
    this.#onRead()
    return super.entries()
  }
  override keys() {
    this.#onRead()
    return super.keys()
  }
  override values() {
    this.#onRead()
    return super.values()
  }
  override forEach(
    callbackfn: (value: Model.Info, key: Model.ID, map: Map<Model.ID, Model.Info>) => void,
    thisArg?: unknown,
  ) {
    this.#onRead()
    super.forEach(callbackfn, thisArg)
  }
  override [Symbol.iterator]() {
    this.#onRead()
    return super[Symbol.iterator]()
  }
}

type ProviderRecord = {
  provider: MutableInfo
  models: ReadonlyMap<Model.ID, Model.Info>
  sourceConnection?: IntegrationConnection.Info
}

type ProviderState = {
  readonly records: Map<ID, ProviderRecord>
  readonly hydrators: Map<ID, Hydrator>
  readonly refreshers: Map<ID, Refresher>
  readonly touched: Set<ID>
  frozen: boolean
}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const bus = yield* Bus.Service
    const integrations = yield* Integration.Service
    const location = yield* Location.Service
    const state = State.create<ProviderState, Editor>({
      name: "provider",
      initial: () => ({
        records: new Map(),
        hydrators: new Map(),
        refreshers: new Map(),
        touched: new Set(),
        frozen: false,
      }),
      editor: (current) => {
        const records = current.records
        const hydrators = current.hydrators
        const refreshers = current.refreshers
        const touched = current.touched
        const maps = new WeakSet<ReadonlyMap<Model.ID, Model.Info>>()
        const models = new WeakSet<Model.Info>()
        const entry = (id: ID) => {
          const existing = records.get(id)
          if (existing) return existing
          const added = { provider: Info.empty(id) as MutableInfo, models: new Map<Model.ID, Model.Info>() }
          records.set(id, added)
          maps.add(added.models)
          return added
        }
        const writable = (id: ID) => {
          const record = entry(id)
          if (maps.has(record.models)) return record.models as Map<Model.ID, Model.Info>
          const owned = new Map(record.models)
          record.models = owned
          maps.add(owned)
          return owned
        }
        return {
          list: () => Array.from(records.values()),
          get: (id) => records.get(id),
          add: (definition) => {
            const id = definition.info.id
            if (definition.refresh) refreshers.set(id, definition.refresh)
            // Keep a pending lazy hydrator if a downstream transform (e.g. Azure) read an unhydrated
            // provider's empty map and passed those empty models back into editor.add().
            const keepHydrator =
              definition.hydrate === undefined && definition.models.length === 0 && hydrators.has(id) && touched.has(id)
            const nextHydrator = definition.hydrate ?? (keepHydrator ? hydrators.get(id) : undefined)
            if (nextHydrator) {
              hydrators.set(id, nextHydrator)
              if (!keepHydrator) touched.delete(id)
              records.set(id, {
                provider: structuredClone(definition.info) as MutableInfo,
                models: new UnhydratedModelsMap(() => {
                  if (!current.frozen) touched.add(id)
                }),
                sourceConnection: definition.sourceConnection,
              })
              return
            }
            hydrators.delete(id)
            touched.delete(id)
            records.set(id, {
              provider: structuredClone(definition.info) as MutableInfo,
              models: index(id, definition.models),
              sourceConnection: definition.sourceConnection,
            })
          },
          update: (id, update) => {
            const record = entry(id)
            update(record.provider)
            record.provider.id = id
            AISDKNative.rewrite(record.provider, {
              builtins: builtinPackages,
              specifier: record.provider.package,
              providerID: id,
              canonical: record.provider.canonical,
            })
          },
          remove: (id) => {
            records.delete(id)
            hydrators.delete(id)
            refreshers.delete(id)
            touched.delete(id)
          },
          models: {
            set: (id, values) => {
              hydrators.delete(id)
              touched.delete(id)
              entry(id).models = index(id, values)
            },
            update: (providerID, modelID, update) => {
              const record = entry(providerID)
              const target = writable(providerID)
              const current = target.get(modelID)
              const model = // An earlier add/set can publish and freeze an owned model within this fold.
                (
                  current && models.has(current) && !Object.isFrozen(current)
                    ? current
                    : current
                      ? structuredClone(current)
                      : Model.Info.default(providerID, modelID)
                ) as DeepMutable<Model.Info>
              update(model)
              model.id = modelID
              model.providerID = providerID
              AISDKNative.rewrite(model, {
                builtins: builtinPackages,
                specifier: model.package ?? record.provider.package,
                providerID,
                canonical: model.canonical ?? record.provider.canonical,
                modelID: model.modelID ?? modelID,
              })
              models.add(model)
              target.set(modelID, model)
            },
            remove: (providerID, modelID) => {
              if (!records.has(providerID)) return
              writable(providerID).delete(modelID)
            },
          },
        }
      },
      notify: () => notify,
    })
    // Registrations may outlive a borrowed service layer; their later disposal must
    // not query dependencies that have already closed.
    yield* Effect.addFinalizer(() => State.shutdown(state.reload()))
    let cached: { records: Snapshot["records"]; value: Snapshot } | undefined
    const snapshot = Effect.fn("Provider.snapshot")(function* () {
      const attempted = new Set<ID>()
      while (true) {
        const revision = integrations.revision()
        const current = state.get()
        const records = current.records
        // Connection presence decides availability; resolving OAuth tokens belongs to execution.
        const connections = yield* integrations.list()
        // Either fold can disable a plugin that also contributed to the other domain.
        if (revision !== integrations.revision() || current !== state.get()) continue
        const byID = new Map(connections.map((integration) => [integration.id, integration]))
        const available = Array.from(records.values()).filter((record) => {
          if (record.provider.activation === "disabled") return false
          const integration = byID.get(record.provider.integrationID ?? Integration.ID.make(record.provider.id))
          // Never combine the previous account's discovered endpoints/models with a new connection.
          if (
            record.sourceConnection &&
            IntegrationConnection.key(record.sourceConnection) !==
              IntegrationConnection.key(integration?.connections[0])
          )
            return false
          if (record.provider.activation === "enabled") return true
          if (integration?.connections.length) return true
          return record.provider.integrationID === undefined && !integration
        })
        // Hydrate any available or transform-touched lazy providers in one batch before publishing.
        const pending = new Map<Hydrator, Set<ID>>()
        const enqueue = (id: ID) => {
          if (attempted.has(id)) return
          const hydrator = current.hydrators.get(id)
          if (!hydrator) return
          attempted.add(id)
          const ids = pending.get(hydrator) ?? new Set<ID>()
          ids.add(id)
          pending.set(hydrator, ids)
        }
        for (const record of available) enqueue(record.provider.id)
        for (const id of current.touched) enqueue(id)
        if (pending.size > 0) {
          const results = yield* Effect.forEach(pending, ([hydrator, ids]) => hydrator(ids))
          if (results.some(Boolean)) state.invalidate()
          if (results.some(Boolean) || current !== state.get()) continue
        }
        // A credential change that leaves the same definitions available is not a catalog change.
        if (
          cached?.records === records &&
          cached.value.available.length === available.length &&
          cached.value.available.every((record, index) => record === available[index])
        )
          return cached.value
        // Mark frozen before immer's freeze() walks every Map via forEach(), so freezing
        // disconnected records doesn't look like a transform reading their models.
        current.frozen = true
        const value = freeze({ records, available, providers: available.map((record) => record.provider) }, true)
        cached = { records, value }
        return value
      }
    })
    let published: Snapshot | undefined
    const notify: Effect.Effect<void> = Effect.gen(function* () {
      const value = yield* snapshot()
      if (value === published) return
      published = value
      yield* bus.publish(
        Provider.Event.Updated,
        {},
        {
          location: { directory: location.directory, workspaceID: location.workspaceID },
        },
      )
    })
    yield* bus.subscribe([Integration.Event.Updated, Credential.Event.Switched]).pipe(
      Stream.runForEach(() => notify),
      Effect.forkScoped({ startImmediately: true }),
    )
    return Service.of({
      transform: state.transform,
      reload: state.reload,
      get: Effect.fn("Provider.get")((id) => Effect.sync(() => freeze(state.get().records.get(id)?.provider, true))),
      all: Effect.fn("Provider.all")(() =>
        Effect.sync(() => Array.from(state.get().records.values(), (record) => freeze(record.provider, true))),
      ),
      available: Effect.fn("Provider.available")(() => snapshot().pipe(Effect.map((value) => value.providers))),
      snapshot,
      refresh: Effect.fn("Provider.refresh")(function* (providerID) {
        const snap = yield* snapshot()
        if (!snap.available.some((record) => record.provider.id === providerID)) return false
        const refresher = state.get().refreshers.get(providerID)
        if (!refresher) return false
        const updated = yield* refresher(providerID)
        if (!updated) return false
        yield* state.reload()
        return true
      }),
    })
  }),
)

export const node = makeLocationNode({ service: Service, layer, deps: [Bus.node, Integration.node, Location.node] })

const importPackage = Effect.fn("Provider.importPackage")(function* (
  specifier: string,
  entrypoint: string,
  load = () => importModule(entrypoint),
) {
  const module = yield* Effect.tryPromise({
    try: () => {
      const existing = packages.get(entrypoint)
      if (existing) return existing
      const loaded = load()
      packages.set(entrypoint, loaded)
      return loaded
    },
    catch: (cause) => new LoadError({ package: specifier, cause }),
  })
  if (typeof module !== "object" || module === null || typeof (module as { model?: unknown }).model !== "function") {
    return yield* new LoadError({
      package: specifier,
      cause: new Error(`Provider package ${specifier} does not export model(modelID, settings)`),
    })
  }
  return module as ProviderPackage.Definition
})
