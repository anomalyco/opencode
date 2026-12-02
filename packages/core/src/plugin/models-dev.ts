import { define } from "@opencode/plugin/effect/plugin"
import { Integration } from "@opencode/schema/integration"
import { Effect, Semaphore, Stream } from "effect"
import { Bus } from "../bus.js"
import { Flag } from "../flag.js"
import { Model } from "../model.js"
import { ModelsDev } from "../models-dev.js"
import { Provider } from "../provider.js"

// These catalog entries require inference profiles on Bedrock Runtime.
// Opus/Sonnet 4.6 and Opus 5.5 support in-region calls in eu-west-2 and must remain available.
const BEDROCK_PROFILE_ONLY_IDS = [
  "amazon.nova-2-lite-v1:0",
  "anthropic.claude-fable-5",
  "anthropic.claude-fable-5-1",
  "anthropic.claude-haiku-4-5-20251001-v1:0",
  "anthropic.claude-haiku-5-5",
  "anthropic.claude-opus-4-1-20250805-v1:0",
  "anthropic.claude-opus-4-5-20251101-v1:0",
  "anthropic.claude-opus-4-7",
  "anthropic.claude-opus-4-8",
  "anthropic.claude-opus-5",
  "anthropic.claude-sonnet-4-5-20250929-v1:0",
  "anthropic.claude-sonnet-5",
  "anthropic.claude-sonnet-5-5",
  "deepseek.r1-v1:0",
  "meta.llama4-maverick-17b-instruct-v1:0",
  "meta.llama4-scout-17b-instruct-v1:0",
  "mistral.pixtral-large-2502-v1:0",
  "writer.palmyra-x4-v1:0",
  "writer.palmyra-x5-v1:0",
]

const EMPTY: readonly Model.Info[] = []

export const ModelsDevPlugin = define({
  id: "opencode.models.dev",
  effect: Effect.fn(function* (ctx) {
    const modelsDev = yield* ModelsDev.Service
    const providers = yield* Provider.Service
    const bus = yield* Bus.Service
    const flags = yield* Flag.Service

    const isSparse = () =>
      flags.current().models_dev_sparse.enabled &&
      Object.hasOwn(modelsDev, "headers") &&
      Object.hasOwn(modelsDev, "models") &&
      modelsDev.headers !== undefined &&
      modelsDev.models !== undefined
    const speeds = () => flags.current().model_speeds.enabled

    // Filtering and definition indexes are shared across Locations. Only Model materialization
    // makes mutable copies, after provider configuration and access have been resolved.
    const state: {
      sparse: boolean
      speeds: boolean
      headers: readonly ModelsDev.Header[]
      hydrated: Map<Provider.ID, readonly Model.Info[]>
    } = {
      sparse: false,
      speeds: false,
      headers: [],
      hydrated: new Map(),
    }

    const hydrateLock = Semaphore.makeUnsafe(1)

    const refreshProvider: Provider.Refresher = (id) =>
      hydrateLock.withPermit(
        Effect.gen(function* () {
          if (!state.sparse || !Object.hasOwn(modelsDev, "refreshProvider") || !modelsDev.refreshProvider) return false
          const updated = yield* modelsDev.refreshProvider(id)
          if (!updated) return false
          const currentSpeeds = speeds()
          const [nextHeaders, fetched] = yield* Effect.all([
            modelsDev.headers!(currentSpeeds),
            modelsDev.models!(new Set([id]), currentSpeeds),
          ])
          state.headers = filterHeaders(nextHeaders)
          state.hydrated.set(id, filterModels(id, fetched.get(id) ?? EMPTY))
          return true
        }),
      )

    const hydrate: Provider.Hydrator = (ids) =>
      hydrateLock.withPermit(
        Effect.gen(function* () {
          if (!state.sparse || !Object.hasOwn(modelsDev, "models") || !modelsDev.models) return false
          const missing = new Set<Provider.ID>()
          for (const id of ids) {
            if (!state.hydrated.has(id)) missing.add(id)
          }
          if (missing.size === 0) return false
          const currentSpeeds = speeds()
          const fetched = yield* modelsDev.models(missing, currentSpeeds)
          for (const id of missing) {
            state.hydrated.set(id, filterModels(id, fetched.get(id) ?? EMPTY))
          }
          // Re-read headers so on-demand KV/network shards pair their live info (package/baseURL/voices) with models.
          if (Object.hasOwn(modelsDev, "headers") && modelsDev.headers) {
            state.headers = filterHeaders(yield* modelsDev.headers(currentSpeeds))
          }
          return true
        }),
      )

    const load = Effect.fnUntraced(function* (refreshed = false) {
      return yield* hydrateLock.withPermit(
        Effect.gen(function* () {
          const currentSpeeds = speeds()
          if (isSparse() && modelsDev.headers && modelsDev.models) {
            const nextHeaders = filterHeaders(yield* modelsDev.headers(currentSpeeds))
            if (!refreshed && state.sparse && nextHeaders === state.headers && currentSpeeds === state.speeds)
              return false
            const existingIDs = new Set(state.hydrated.keys())
            const fetched = existingIDs.size > 0 ? yield* modelsDev.models(existingIDs, currentSpeeds) : new Map()
            const nextHydrated = new Map<Provider.ID, readonly Model.Info[]>()
            for (const id of existingIDs) {
              nextHydrated.set(id, filterModels(id, fetched.get(id) ?? EMPTY))
            }
            const unchanged =
              state.sparse &&
              nextHeaders === state.headers &&
              currentSpeeds === state.speeds &&
              [...state.hydrated].every(([id, models]) => nextHydrated.get(id) === models)
            if (unchanged) return false
            state.sparse = true
            state.speeds = currentSpeeds
            state.headers = nextHeaders
            state.hydrated = nextHydrated
            return true
          }
          const next = snapshots(yield* modelsDev.get(currentSpeeds))
          if (!state.sparse && next === state.headers) return false
          state.sparse = false
          state.speeds = currentSpeeds
          state.headers = next
          state.hydrated = new Map()
          return true
        }),
      )
    })

    yield* load()

    yield* ctx.integration.transform((integrations) => {
      for (const provider of state.headers) {
        if (provider.environment.length === 0) continue
        const integrationID = provider.info.id
        integrations.update(integrationID, (integration) => (integration.name = provider.info.name))
        integrations.method.update({
          integrationID,
          method: { type: "key" },
        })
        integrations.method.update({
          integrationID,
          method: {
            type: "env",
            // Every listed variable is treated as a key; plugins override providers that also list setup values.
            names: [...provider.environment],
          },
        })
      }
    })

    yield* providers.transform((editor) => {
      for (const provider of state.headers) {
        const models = state.sparse ? state.hydrated.get(provider.info.id) : (provider as ModelsDev.Snapshot).models
        editor.add({
          info: { ...provider.info, integrationID: Integration.ID.make(provider.info.id) },
          models: models ?? EMPTY,
          ...(state.sparse && models === undefined ? { hydrate } : {}),
          ...(state.sparse ? { refresh: refreshProvider } : {}),
        })
      }
    })

    const refresh = (refreshed = false) =>
      load(refreshed).pipe(
        Effect.flatMap((changed) =>
          changed ? ctx.integration.reload().pipe(Effect.andThen(ctx.provider.reload())) : Effect.void,
        ),
      )

    yield* bus.subscribe(ModelsDev.Event.Refreshed).pipe(
      Stream.runForEach(() => refresh(true)),
      Effect.forkScoped({ startImmediately: true }),
    )
    yield* flags.changes().pipe(
      Stream.filter((keys) => keys.has("model_speeds") || keys.has("models_dev_sparse")),
      Stream.runForEach(() => refresh(false)),
      Effect.forkScoped({ startImmediately: true }),
    )
    // A refresh that landed between the initial read and the subscription above published
    // Refreshed to nobody here. On a cold cache that read served the bundled snapshot, so
    // re-read now instead of waiting for the next TTL refresh.
    yield* refresh(false)
  }),
})

const preparedHeaders = new WeakMap<readonly ModelsDev.Header[], readonly ModelsDev.Header[]>()
const preparedModels = new WeakMap<readonly Model.Info[], readonly Model.Info[]>()
const prepared = new WeakMap<readonly ModelsDev.Snapshot[], readonly ModelsDev.Snapshot[]>()

function isLegacyAlias(id: Provider.ID) {
  // These deprecated aliases are replaced by the canonical Azure and Google Vertex providers.
  return id === "azure-cognitive-services" || id === "google-vertex-anthropic"
}

function filterHeaders(data: readonly ModelsDev.Header[]) {
  const cached = preparedHeaders.get(data)
  if (cached) return cached
  const result = data.filter((provider) => !isLegacyAlias(provider.info.id))
  preparedHeaders.set(data, result)
  return result
}

function filterModels(providerID: Provider.ID, models: readonly Model.Info[]) {
  if (models.length === 0) return EMPTY
  const cached = preparedModels.get(models)
  if (cached) return cached
  const result = models.filter(
    (model) =>
      model.status !== "deprecated" &&
      // Non-chat models are kept for lookups; the Model service never offers them for sessions.
      ((model.type ?? "chat") !== "chat" || Model.supportsText(model)) &&
      !(providerID === Provider.ID.amazonBedrock && BEDROCK_PROFILE_ONLY_IDS.includes(model.modelID ?? model.id)),
  )
  preparedModels.set(models, result)
  return result
}

function snapshots(data: readonly ModelsDev.Snapshot[]) {
  const cached = prepared.get(data)
  if (cached) return cached
  const result = data
    .filter((provider) => !isLegacyAlias(provider.info.id))
    .map((provider) => ({
      ...provider,
      models: filterModels(provider.info.id, provider.models),
    }))
  prepared.set(data, result)
  return result
}
