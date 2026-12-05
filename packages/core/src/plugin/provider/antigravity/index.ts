import { define } from "@opencode/plugin/effect/plugin"
import { Effect, Option, Schedule, Schema } from "effect"
import { Environment } from "../../../environment/index.js"
import { Flag } from "../../../flag.js"
import { Model } from "../../../model.js"
import { Provider } from "../../../provider.js"
import type { PluginInternal } from "../../internal.js"
import { connect } from "#acp-connection"
import { which } from "../../../util/which.js"
import { antigravityCommand } from "./command.js"
import { catalog, registerContextLimitReloader } from "./models.js"

const ID = Provider.ID.antigravity
const CONTEXT_LIMITS_KEY = "antigravity:context-limits"
const CATALOG_KEY = "antigravity:catalog"
const StoredLimits = Schema.Record(Schema.String, Schema.Number)
const StoredCatalog = Schema.Struct({
  image: Schema.Boolean,
  models: Schema.Array(
    Schema.Struct({
      id: Schema.String,
      modelID: Schema.String,
      name: Schema.String,
      variants: Schema.Array(
        Schema.Struct({
          id: Schema.String,
          settings: Schema.optionalKey(Schema.Record(Schema.String, Schema.Unknown)),
        }),
      ),
    }),
  ),
})

const INITIAL_USAGE_MS = 150
const MODEL_USAGE_MS = 100

async function discover(directory: string, signal: AbortSignal) {
  let observedLimit: number | undefined
  let usageSeq = 0
  let notifyUsage: (() => void) | undefined
  const waitForUsage = (afterSeq: number, ms: number) => {
    if (usageSeq > afterSeq || signal.aborted) return Promise.resolve()
    return new Promise<void>((resolve) => {
      const done = () => {
        clearTimeout(timer)
        signal.removeEventListener("abort", done)
        if (notifyUsage === done) notifyUsage = undefined
        resolve()
      }
      notifyUsage = done
      signal.addEventListener("abort", done, { once: true })
      const timer = setTimeout(done, ms)
    })
  }
  const agent = await connect(
    antigravityCommand,
    directory,
    {
      requestPermission: () => ({ outcome: { outcome: "cancelled" } }),
      sessionUpdate: ({ update }) => {
        if (update.sessionUpdate !== "usage_update") return
        if (!Number.isFinite(update.size) || update.size <= 0) return
        observedLimit = Math.floor(update.size)
        usageSeq++
        notifyUsage?.()
      },
    },
    AbortSignal.any([signal, AbortSignal.timeout(15_000)]),
  )
  try {
    const models = catalog(agent.models, agent.legacy)
    const limits: Record<string, number> = {}
    await waitForUsage(0, INITIAL_USAGE_MS)
    if (observedLimit !== undefined) {
      // agy acp emits usage_update on session/new and whenever session/set_model switches to a
      // model with a different context window, so selecting each catalog model populates real
      // limits up front without sending a prompt.
      for (const model of models) {
        if (signal.aborted) break
        const before = usageSeq
        try {
          await agent.select(model.modelID)
        } catch {
          continue
        }
        await waitForUsage(before, MODEL_USAGE_MS)
        if (observedLimit !== undefined) limits[model.id] = observedLimit
      }
    }
    return { models, image: agent.image, limits }
  } finally {
    await agent.close()
  }
}

export const AntigravityPlugin = define({
  id: "opencode.provider.antigravity",
  effect: Effect.fn("Antigravity.Plugin")(function* (ctx) {
    if (!(yield* Flag.enabled("antigravity"))) return
    const environment = yield* Effect.serviceOption(Environment.Service)
    if (Option.isSome(environment) && !environment.value.local) return
    const hasBinary = Boolean(which(antigravityCommand[0]))
    const storedCatalog = hasBinary
      ? Schema.decodeUnknownOption(StoredCatalog)(yield* ctx.storage.get(CATALOG_KEY))
      : Option.none()
    let discovered: Omit<Awaited<ReturnType<typeof discover>>, "limits"> | undefined = Option.isSome(storedCatalog)
      ? {
          image: storedCatalog.value.image,
          models: storedCatalog.value.models.map((model) => ({
            ...model,
            variants: model.variants.map((variant) => ({
              id: Model.VariantID.make(variant.id),
              ...(variant.settings ? { settings: variant.settings } : {}),
            })),
          })),
        }
      : undefined
    const storedLimits = Schema.decodeUnknownOption(StoredLimits)(yield* ctx.storage.get(CONTEXT_LIMITS_KEY))
    const limits = new Map<string, number>(
      Option.isSome(storedLimits)
        ? Object.entries(storedLimits.value).filter(([, size]) => Number.isFinite(size) && size > 0)
        : [],
    )
    yield* Effect.acquireRelease(
      Effect.sync(() =>
        registerContextLimitReloader(ctx.location.directory, limits, () =>
          ctx.storage
            .set(CONTEXT_LIMITS_KEY, Object.fromEntries(limits))
            .pipe(Effect.ignore, Effect.andThen(ctx.provider.reload())),
        ),
      ),
      (unregister) => Effect.sync(unregister),
    )
    yield* ctx.provider.transform((editor) => {
      editor.add({
        info: { id: ID, name: "Google Antigravity", activation: "auto", package: "" },
        models: (discovered?.models ?? []).map((model) => ({
          ...Model.Info.default(ID, Model.ID.make(model.id)),
          modelID: Model.ID.make(model.modelID),
          name: model.name,
          variants: model.variants,
          limit: { context: limits.get(model.id) ?? 0, output: 0 },
          capabilities: { tools: false, input: discovered?.image ? ["text", "image"] : ["text"], output: ["text"] },
        })),
      })
    })
    yield* Effect.suspend(() => {
      if (!which(antigravityCommand[0])) return Effect.fail(`${antigravityCommand[0]} not found on PATH`)
      return Effect.tryPromise({
        try: (signal) => discover(ctx.location.directory, signal),
        catch: (error) => (error instanceof Error ? error.message : String(error)),
      })
    }).pipe(
      // `agy` may be installed or signed in after OpenCode starts, so keep trying briefly on cold cache.
      discovered
        ? Effect.tapError(() => Effect.void)
        : Effect.retry({ schedule: Schedule.spaced("15 seconds"), times: 7 }),
      Effect.flatMap((result) => {
        const nextCatalog = { models: result.models, image: result.image }
        const catalogChanged = JSON.stringify(discovered) !== JSON.stringify(nextCatalog)
        discovered = nextCatalog
        let limitsChanged = false
        for (const [modelID, size] of Object.entries(result.limits)) {
          if (limits.get(modelID) === size) continue
          limits.set(modelID, size)
          limitsChanged = true
        }
        return Effect.all([
          ctx.storage.set(CATALOG_KEY, nextCatalog).pipe(Effect.ignore),
          limitsChanged
            ? ctx.storage.set(CONTEXT_LIMITS_KEY, Object.fromEntries(limits)).pipe(Effect.ignore)
            : Effect.void,
        ]).pipe(Effect.andThen(catalogChanged || limitsChanged ? ctx.provider.reload() : Effect.void))
      }),
      Effect.catch((error) =>
        Effect.logWarning("Antigravity models unavailable; check agy and agy acp --login", { error }),
      ),
      Effect.forkScoped,
    )
  }),
} satisfies PluginInternal.InternalPlugin)
