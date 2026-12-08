import { define } from "@opencode/plugin/effect/plugin"
import type { Document, Entry } from "@opencode/schema/config"
import { ConfigProvider } from "@opencode/schema/config/provider"
import { Model } from "@opencode/schema/model"
import { Effect, Schema, Scope, Stream } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { Config } from "../../config.js"
import { ConfigIntegration } from "../../config/integration.js"
import type { ProviderEditor } from "@opencode/plugin/effect/provider"
import { activeCredential } from "./credential-settings.js"

export * as OpenAICompatibleDiscovery from "./openai-compatible-discovery.js"

const OPENAI_COMPATIBLE_PACKAGE = "@opencode/ai/providers/openai-compatible"
const REQUEST_TIMEOUT = "15 seconds"
const REFRESH_INTERVAL = "30 seconds"

const ModelsResponse = Schema.Struct({
  data: Schema.Array(Schema.Struct({ id: Schema.String })),
})

type Loaded = {
  readonly models: readonly string[]
  readonly stale: readonly string[]
}

export const Plugin = define<Scope.Scope | HttpClient.HttpClient | Config.Service>({
  id: "opencode.provider.openai-compatible-discovery",
  effect: (ctx) => Effect.fn(function* () {
    const http = HttpClient.filterStatusOk(yield* HttpClient.HttpClient)
    const config = yield* Config.Service
    const loaded = new Map<string, Loaded>()

    const refresh = Effect.fn("OpenAICompatibleDiscovery.refresh")(function* (
      providerID: string,
      baseURL: string,
      apiKey: string | undefined,
    ) {
      const request = HttpClientRequest.get(`${baseURL}/models`).pipe(HttpClientRequest.acceptJson)
      const authed = apiKey ? request.pipe(HttpClientRequest.bearerToken(apiKey)) : request
      const response = yield* http.execute(authed).pipe(
        Effect.flatMap(HttpClientResponse.schemaBodyJson(ModelsResponse)),
        Effect.timeout(REQUEST_TIMEOUT),
      )
      const models = [...new Set(response.data.flatMap((model) => (model.id.length > 0 ? [model.id] : [])))].toSorted((a, b) =>
        a.localeCompare(b),
      )
      const previous = loaded.get(providerID)?.models ?? []
      loaded.set(providerID, { models, stale: previous.filter((id) => !models.includes(id)) })
    })

    const sync = Effect.fn("OpenAICompatibleDiscovery.sync")(function* () {
      const entries = yield* config.entries()
      const custom = customOpenAICompatibleProviders(entries)
      const refreshing = new Set<string>()
      for (const [providerID, item] of custom) {
        const baseURL = baseURLOf(item)
        if (!baseURL) continue
        refreshing.add(providerID)
        const { credential } = yield* activeCredential(ctx, providerID).pipe(Effect.orElseSucceed(() => ({ credential: undefined })))
        const credentialKey = credential?.type === "key" ? credential.key : undefined
        const settingKey = typeof item.settings?.apiKey === "string" ? item.settings.apiKey : undefined
        yield* refresh(providerID, baseURL, credentialKey ?? settingKey).pipe(
          Effect.catchCause((cause) => Effect.logWarning("failed to discover custom provider models", { providerID, baseURL, cause })),
        )
      }
      for (const providerID of loaded.keys()) if (!refreshing.has(providerID)) loaded.delete(providerID)
      yield* ctx.provider.reload()
    })
    const safeSync = sync().pipe(Effect.catchCause(() => Effect.void))

    yield* ctx.provider.transform((providers) => applyDiscovered(providers, loaded))
    yield* safeSync
    yield* Effect.forever(Effect.andThen(safeSync, Effect.sleep(REFRESH_INTERVAL))).pipe(Effect.forkScoped({ startImmediately: true }))
    yield* ctx.event
      .subscribe({ types: ["config.updated", "credential.updated", "credential.switched"] })
      .pipe(Stream.runForEach(() => safeSync), Effect.forkScoped({ startImmediately: true }))
  })().pipe(Effect.catchCause(() => Effect.void)),
})

function applyDiscovered(providers: ProviderEditor, loaded: Map<string, Loaded>) {
  for (const [providerID, entry] of loaded) {
    for (const modelID of entry.stale) providers.models.remove(providerID, modelID)
    for (const modelID of entry.models) {
      providers.models.update(providerID, modelID, (model) => {
        model.modelID = Model.ID.make(modelID)
        model.name = modelID
        model.package = undefined
      })
    }
  }
}

function customOpenAICompatibleProviders(entries: readonly Entry[]) {
  return entries
    .filter((entry): entry is Document => entry.type === "document" && !(entry instanceof ConfigIntegration.Document))
    .flatMap((file) => Object.entries(file.info.providers ?? {}))
    .filter(([, item]) => item.package === OPENAI_COMPATIBLE_PACKAGE)
}

function baseURLOf(item: ConfigProvider.Info) {
  const baseURL = item.settings?.baseURL
  if (typeof baseURL !== "string") return undefined
  const trimmed = baseURL.trim().replace(/\/+$/, "")
  return trimmed.length > 0 ? trimmed : undefined
}
