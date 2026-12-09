import { Model } from "@opencode/schema/model"
import { Provider } from "./provider.js"
import type { DeepMutable } from "./schema.js"
import { Context, Effect, Layer, Schema, Stream } from "effect"
import { and, desc, isNotNull, isNull } from "drizzle-orm"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { Bus } from "./bus.js"
import { State } from "./state.js"
import { Location } from "./location.js"
import { Database } from "./database/database.js"
import { SessionTable } from "./session/sql.js"
import { freeze } from "immer"
import { AISDKNative } from "./aisdk-native.js"

export const ID = Model.ID
export type ID = typeof ID.Type

export const VariantID = Model.VariantID
export type VariantID = typeof VariantID.Type

// Grouping of models, eg claude opus, claude sonnet
export const Family = Model.Family
export type Family = Model.Family

export const ReasoningField = Model.ReasoningField
export type ReasoningField = Model.ReasoningField

export const Compatibility = Model.Compatibility
export type Compatibility = Model.Compatibility

export const Capabilities = Model.Capabilities
export type Capabilities = Model.Capabilities

/** Merges partial config capabilities onto a base model's capabilities, defaulting unset fields. */
export const mergeCapabilities = (config: Partial<Capabilities>, base: Capabilities | undefined) => {
  const fallback = base ?? Capabilities.default()
  return {
    tools: config.tools ?? fallback.tools,
    freeform: (config.freeform ?? base?.freeform)?.slice(),
    input: [...(config.input ?? fallback.input)],
    output: [...(config.output ?? fallback.output)],
    temperature: config.temperature ?? base?.temperature,
  }
}

export const Cost = Model.Cost

export const Type = Model.Type
export type Type = Model.Type

export const Ref = Model.Ref
export type Ref = typeof Ref.Type

export const Info = Model.Info
export type Info = Model.Info

/** Effective provider and model settings used only while constructing a runtime model. */
export type RuntimeInfo = Omit<Info, "settings"> & { readonly settings?: Provider.Settings }

export type MutableInfo = DeepMutable<Info>

export { Event } from "@opencode/schema/model"

export interface Editor {
  /** Includes disabled candidates so later transforms can re-enable them. */
  readonly list: (providerID?: Provider.ID) => readonly MutableInfo[]
  readonly get: (providerID: Provider.ID, modelID: ID) => MutableInfo | undefined
  readonly update: (providerID: Provider.ID, modelID: ID, update: (model: MutableInfo) => void) => void
  readonly remove: (providerID: Provider.ID, modelID: ID) => void
  readonly default: {
    readonly get: () => { providerID: Provider.ID; modelID: ID } | undefined
    readonly set: (providerID: Provider.ID, modelID: ID) => void
  }
  /** Coherent, read-only provider inputs, including definitions from inactive providers. */
  readonly provider: {
    readonly list: () => readonly Provider.Definition[]
    readonly get: (providerID: Provider.ID) => Provider.Definition | undefined
  }
}

export interface Interface extends State.Transformable<Editor> {
  readonly get: (providerID: Provider.ID, modelID: ID) => Effect.Effect<Info | undefined>
  readonly all: () => Effect.Effect<readonly Info[]>
  /** Enabled models of the given types, chat when none are given. Only chat models are offered for sessions. */
  readonly available: (types?: readonly Model.Type[]) => Effect.Effect<readonly Info[]>
  readonly default: () => Effect.Effect<Info | undefined>
  readonly small: (providerID: Provider.ID) => Effect.Effect<Info | undefined>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Model") {}

export class ResolveRefError extends Schema.TaggedError<ResolveRefError>()("Model.ResolveRefError", {
  reason: Schema.String,
}) {
  override get message() {
    return this.reason
  }
}

/** A model a caller named as "providerID/modelID" or "providerID/modelID#variant", checked to be an available chat model. */
export const resolveRef = Effect.fn("Model.resolveRef")(function* (models: Interface, input: string) {
  const ref = yield* Effect.try({
    try: () => Ref.parse(input),
    catch: () =>
      new ResolveRefError({
        reason: `Invalid model "${input}". Use "providerID/modelID" or "providerID/modelID#variant".`,
      }),
  })
  const model = (yield* models.available()).find((model) => model.providerID === ref.providerID && model.id === ref.id)
  if (model === undefined) {
    const other = (yield* models.available(["image", "video", "decision"])).find(
      (model) => model.providerID === ref.providerID && model.id === ref.id,
    )
    return yield* new ResolveRefError({
      reason: other
        ? `Model "${ref.providerID}/${ref.id}" is ${other.type === "image" ? "an image" : other.type === "video" ? "a video" : "a decision"} model; subagents need a chat model. Use the models tool to find one.`
        : `Model "${ref.providerID}/${ref.id}" is not available. Use the models tool to see what is available.`,
    })
  }
  if (ref.variant !== undefined && !model.variants.some((variant) => variant.id === ref.variant))
    return yield* new ResolveRefError({
      reason:
        model.variants.length === 0
          ? `Model "${ref.providerID}/${ref.id}" has no variants. Omit the variant.`
          : `Variant "${ref.variant}" is not available for "${ref.providerID}/${ref.id}". Available: ${model.variants.map((variant) => variant.id).join(", ")}.`,
    })
  return ref
})

type Data = {
  prepared: boolean
  models: Map<Provider.ID, ReadonlyMap<ID, Info>>
  defaultModel?: { providerID: Provider.ID; modelID: ID }
}

const EMPTY_MODELS: readonly Info[] = Object.freeze([])
const SMALL_FAMILIES = ["gpt-luna", "gemini-flash-lite", "gemini-flash", "claude-haiku"] as const
const MAX_TYPES_CACHE_ENTRIES = 32

function cloneValue<T>(value: T): T {
  if (value === null || typeof value !== "object") return value
  if (Array.isArray(value)) {
    const out = new Array<unknown>(value.length)
    for (let i = 0; i < value.length; i++) out[i] = cloneValue(value[i])
    return out as T
  }
  const proto = Object.getPrototypeOf(value)
  if (proto !== Object.prototype && proto !== null) return structuredClone(value)
  const record = value as Record<string, unknown>
  const out: Record<string, unknown> = {}
  for (const key in record) out[key] = cloneValue(record[key])
  return out as T
}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const providers = yield* Provider.Service
    const bus = yield* Bus.Service
    const location = yield* Location.Service
    const { db } = yield* Database.Service
    const disableFree = ["1", "true"].includes(process.env.OPENCODE_DISABLE_FREE_MODELS?.toLowerCase() ?? "")
    let input: Provider.Snapshot | undefined
    let prepared = false
    const state: State.Interface<Data, Editor> = State.create<Data, Editor>({
      name: "model",
      initial: () =>
        prepared
          ? {
              prepared: true,
              models: new Map((input?.available ?? []).map((record) => [record.provider.id, record.models])),
            }
          : { prepared: false, models: new Map() },
      editor: (data) => {
        // Definitions are shared across Locations; a provider's map and a model are copied before their first edit.
        const owned = new WeakSet<ReadonlyMap<ID, Info>>()
        const drafts = new WeakSet<Info>()
        const writable = (providerID: Provider.ID) => {
          const current = data.models.get(providerID)
          if (!current) return undefined
          if (owned.has(current)) return current as Map<ID, Info>
          const copy = new Map(current)
          owned.add(copy)
          data.models.set(providerID, copy)
          return copy
        }
        const draft = (providerID: Provider.ID, modelID: ID) => {
          const models = writable(providerID)
          if (!models) return undefined
          const current = models.get(modelID)
          if (!current) return undefined
          if (drafts.has(current)) return current as MutableInfo
          const copy = cloneValue(current) as MutableInfo
          drafts.add(copy)
          models.set(modelID, copy)
          return copy
        }
        return {
          list: (providerID) => {
            const ids = providerID === undefined ? Array.from(data.models.keys()) : [providerID]
            return ids.flatMap((id) =>
              Array.from(data.models.get(id)?.keys() ?? []).flatMap((modelID) => draft(id, modelID) ?? []),
            )
          },
          get: draft,
          update: (providerID, modelID, update) => {
            // Model edits cannot create/enable a provider or bypass its availability decision.
            const models = writable(providerID)
            if (!models) return
            const model = draft(providerID, modelID) ?? (Info.default(providerID, modelID) as MutableInfo)
            update(model)
            model.id = modelID
            model.providerID = providerID
            const provider = input?.records.get(providerID)?.provider
            AISDKNative.rewrite(model, {
              builtins: Provider.builtinPackages,
              specifier: model.package ?? provider?.package,
              providerID,
              canonical: model.canonical ?? provider?.canonical,
              modelID: model.modelID ?? modelID,
            })
            drafts.add(model)
            models.set(modelID, model)
          },
          remove: (providerID, modelID) => {
            writable(providerID)?.delete(modelID)
          },
          default: {
            get: () => data.defaultModel,
            set: (providerID, modelID) => {
              data.defaultModel = { providerID, modelID }
            },
          },
          provider: {
            list: () => Array.from(input?.records.values() ?? []),
            get: (providerID) => input?.records.get(providerID),
          },
        }
      },
      // read() also refreshes dependencies changed inside a State.batch before notification.
      notify: () => notify,
    })
    yield* Effect.addFinalizer(() => State.shutdown(state.reload()))
    let cached:
      | {
          revision: number
          data: Data
          all: readonly Info[]
          available: readonly Info[]
          availableByProvider: ReadonlyMap<Provider.ID, readonly Info[]>
          other: ReadonlyMap<Model.Type, readonly Info[]>
          byProvider: ReadonlyMap<Provider.ID, ReadonlyMap<ID, Info>>
          byTypes: Map<string, readonly Info[]>
        }
      | undefined
    const materialize = () => {
      prepared = true
      try {
        const candidate = state.get()
        if (candidate.prepared) return candidate
        state.invalidate()
        return state.get()
      } finally {
        prepared = false
      }
    }
    // An unedited model keeps its shared definition object across rebuilds, so its merged output is reusable.
    const merged = new WeakMap<Info, { provider: Provider.Info | undefined; model: Info }>()
    const read = Effect.fn("Model.snapshot")(function* () {
      while (true) {
        const current = yield* providers.snapshot()
        if (input !== current) {
          input = current
          state.invalidate()
        }
        if (cached && cached.revision === state.revision()) return cached
        const data = materialize()
        const revision = state.revision()
        if (cached?.data === data) return cached
        // A failed model transform can remove its plugin's provider/integration registrations.
        // Re-materialize from the surviving inputs, not from the failed candidate's seed.
        if (current !== (yield* providers.snapshot())) continue
        const byProvider = new Map(
          Array.from(data.models, ([providerID, models]) => {
            const provider = current.records.get(providerID)?.provider
            return [
              providerID,
              new Map(
                Array.from(models, ([id, model]) => {
                  const reusable = merged.get(model)
                  if (reusable && reusable.provider === provider) return [id, reusable.model]
                  const value = {
                    ...model,
                    ...(provider?.canonical === undefined ? {} : { canonical: provider.canonical }),
                    package: model.package ?? provider?.package,
                    compatibility:
                      provider?.compatibility === undefined
                        ? model.compatibility
                        : { ...provider.compatibility, ...model.compatibility },
                    settings: Provider.mergeOverlay(
                      Provider.modelSettings(provider?.settings),
                      Provider.modelSettings(model.settings),
                    ),
                    headers: Provider.mergeHeaders(provider?.headers, model.headers),
                    body: Provider.mergeOverlay(provider?.body, model.body),
                  } satisfies Info
                  merged.set(model, { provider, model: value })
                  return [id, value]
                }),
              ),
            ]
          }),
        )
        if (disableFree)
          for (const providerID of [Provider.ID.opencode, Provider.ID.make("opencode-go")])
            byProvider.get(providerID)?.forEach((model, id, models) => {
              if (!model.cost.some((cost) => cost.input > 0)) models.delete(id)
            })
        // Non-chat models (image, decision…) only show up when listed by type, so nothing that
        // picks or resolves a session model can reach them.
        const other = new Map<Model.Type, Info[]>()
        byProvider.forEach((models) =>
          models.forEach((model, id) => {
            if ((model.type ?? "chat") === "chat") return
            models.delete(id)
            if (!model.enabled) return
            const type = model.type!
            const bucket = other.get(type)
            if (bucket) {
              bucket.push(model)
              return
            }
            other.set(type, [model])
          }),
        )
        const all = Array.from(byProvider.values())
          .flatMap((models) => Array.from(models.values()))
          .sort((left, right) => right.time.released - left.time.released)
        other.forEach((models) => models.sort((left, right) => right.time.released - left.time.released))
        const available = preferFree(all.filter((model) => model.enabled))
        const availableByProvider = new Map<Provider.ID, Info[]>()
        for (const model of available) {
          const bucket = availableByProvider.get(model.providerID)
          if (bucket) {
            bucket.push(model)
            continue
          }
          availableByProvider.set(model.providerID, [model])
        }
        cached = {
          revision,
          data: freeze(data, true),
          all: freeze(all, true),
          available: freeze(available, true),
          availableByProvider: freeze(availableByProvider, true),
          other: freeze(other, true),
          byProvider: freeze(byProvider, true),
          byTypes: new Map(),
        }
        return cached
      }
    })
    let published: typeof cached
    const notify: Effect.Effect<void> = Effect.gen(function* () {
      const value = yield* read()
      if (value === published) return
      published = value
      yield* bus.publish(
        Model.Event.Updated,
        {},
        {
          location: { directory: location.directory, workspaceID: location.workspaceID },
        },
      )
    })
    yield* bus.subscribe(Provider.Event.Updated).pipe(
      Stream.runForEach(() => notify),
      Effect.forkScoped({ startImmediately: true }),
    )
    return Service.of({
      // Defer reading Provider.snapshot() until read() so State.batch coalesces transforms into one fold.
      transform: (update) =>
        state.transform((editor) => {
          if (!prepared) return
          update(editor)
        }),
      reload: state.reload,
      get: Effect.fn("Model.get")((providerID, modelID) =>
        read().pipe(Effect.map((value) => value.byProvider.get(providerID)?.get(modelID))),
      ),
      all: Effect.fn("Model.all")(() => read().pipe(Effect.map((value) => value.all))),
      available: Effect.fn("Model.available")((types?: readonly Model.Type[]) =>
        read().pipe(
          Effect.map((value) => {
            if (types === undefined || types.length === 0) return value.available
            if (types.length === 1) {
              const type = types[0]!
              return type === "chat" ? value.available : (value.other.get(type) ?? EMPTY_MODELS)
            }
            const key = types.join("\0")
            const hit = value.byTypes.get(key)
            if (hit) return hit
            const result = freeze(
              [...new Set(types)].flatMap((type) =>
                type === "chat" ? value.available : (value.other.get(type) ?? EMPTY_MODELS),
              ),
              true,
            )
            if (value.byTypes.size >= MAX_TYPES_CACHE_ENTRIES) value.byTypes.clear()
            value.byTypes.set(key, result)
            return result
          }),
        ),
      ),
      default: Effect.fn("Model.default")(function* () {
        const value = yield* read()
        const enabled = (selected: { providerID: string; modelID: string } | undefined) => {
          const model =
            selected && value.byProvider.get(Provider.ID.make(selected.providerID))?.get(ID.make(selected.modelID))
          return model?.enabled ? model : undefined
        }
        const configured = enabled(value.data.defaultModel)
        if (configured) return configured
        // Without a configured default, follow the last unarchived top-level Session, across all projects.
        const recent = yield* db
          .select({ model: SessionTable.model })
          .from(SessionTable)
          .where(and(isNull(SessionTable.parent_id), isNull(SessionTable.time_archived), isNotNull(SessionTable.model)))
          .orderBy(desc(SessionTable.time_updated))
          .limit(1)
          .get()
          .pipe(Effect.orDie)
        return (
          enabled(recent?.model ? { providerID: recent.model.providerID, modelID: recent.model.id } : undefined) ??
          value.available.find(supportsText)
        )
      }),
      small: Effect.fn("Model.small")(function* (providerID) {
        const value = yield* read()
        const candidates = value.availableByProvider.get(providerID)
        if (!candidates) return undefined
        const matches = new Map<string, Info>()
        for (const model of candidates) {
          if (
            model.status !== "active" ||
            !model.family ||
            matches.has(model.family) ||
            !model.capabilities.input.some((item) => item.startsWith("text")) ||
            !model.capabilities.output.some((item) => item.startsWith("text"))
          )
            continue
          if (model.family === SMALL_FAMILIES[0]) return model
          matches.set(model.family, model)
        }
        for (const family of SMALL_FAMILIES) {
          const match = matches.get(family)
          if (match) return match
        }
        return undefined
      }),
    })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Provider.node, Bus.node, Location.node, Database.node],
})

// Signed out, only free OpenCode models are enabled. Clients default to the first available model, so keep
// these free models ahead of each new free launch instead of letting release order pick the default.
const PREFERRED_FREE = [
  "big-pickle",
  "deepseek-v4.1-flash-free",
  "muse-spark-1.3-contributor-free",
]

function preferFree(models: Info[]) {
  const freeOnly = models.every(
    (model) => model.providerID === Provider.ID.opencode && !model.cost.some((cost) => cost.input > 0),
  )
  if (!freeOnly) return models
  const picks = PREFERRED_FREE.flatMap((id) => models.find((model) => model.id === id) ?? [])
  return [...picks, ...models.filter((model) => !picks.includes(model))]
}

export function supportsText(model: Pick<Info, "capabilities">) {
  return (
    (model.capabilities.input.length === 0 || model.capabilities.input.some((item) => item.startsWith("text"))) &&
    (model.capabilities.output.length === 0 || model.capabilities.output.some((item) => item.startsWith("text")))
  )
}

export function compatibility(input: unknown): Compatibility | undefined {
  if (typeof input === "string") return { reasoningField: input }
  if (typeof input !== "object" || input === null || Array.isArray(input) || !("field" in input)) return undefined
  return typeof input.field === "string" ? { reasoningField: input.field } : undefined
}

export function parse(input: string): { providerID: Provider.ID; modelID: ID } {
  const index = input.indexOf("/")
  return {
    providerID: Provider.ID.make(index === -1 ? input : input.slice(0, index)),
    modelID: ID.make(index === -1 ? "" : input.slice(index + 1)),
  }
}

export * as Model from "./model.js"
