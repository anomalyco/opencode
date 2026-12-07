import { define } from "@opencode/plugin/effect/plugin"
import { Effect, Option, Schedule, Schema } from "effect"
import { isDeepStrictEqual } from "node:util"
import { Environment } from "../../../environment/index.js"
import { Flag } from "../../../flag.js"
import { Model } from "../../../model.js"
import { Provider } from "../../../provider.js"
import type { PluginInternal } from "../../internal.js"
import { connectAntigravity } from "./connection.js"
import { which } from "../../../util/which.js"
import { antigravityCommand } from "./command.js"
import { catalog, registerContextLimitReloader } from "./models.js"

const ID = Provider.ID.antigravity
const CONTEXT_LIMITS_KEY = "antigravity:context-limits"
const contextLimitKey = (modelID: string) => `antigravity:context-limit:${modelID}`
const PROBED_LIMITS_KEY = "antigravity:probed-limits"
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
const PROBE_TIMEOUT_MS = 5_000

export type UsageProbe = {
  readonly current: () => number | undefined
  readonly seq: () => number
  readonly wait: (afterSeq: number, ms: number, signal: AbortSignal) => Promise<void>
}

export async function probeContextLimits(
  agent: {
    readonly select: (id: string) => Promise<void>
    readonly close: () => Promise<void>
  },
  models: readonly { readonly id: string; readonly modelID: string }[],
  usage: UsageProbe,
  signal: AbortSignal,
  options?: { readonly initialMs?: number; readonly modelMs?: number; readonly timeoutMs?: number },
) {
  const limits: Record<string, number> = {}
  const deadline = AbortSignal.timeout(options?.timeoutMs ?? PROBE_TIMEOUT_MS)
  const probeSignal = AbortSignal.any([signal, deadline])
  const stop = () => {
    void agent.close().catch(() => {})
  }
  probeSignal.addEventListener("abort", stop, { once: true })
  try {
    await usage.wait(0, options?.initialMs ?? INITIAL_USAGE_MS, probeSignal)
    if (signal.aborted) throw signal.reason
    if (deadline.aborted || usage.current() === undefined) return limits
    // Best-effort: agy acp emits usage_update on session/new and whenever session/set_model
    // switches to a model with a different context window. Probing only covers representative
    // catalog models and never blocks returning the discovered model list on timeout.
    for (const model of models) {
      if (signal.aborted) throw signal.reason
      if (deadline.aborted) break
      const before = usage.seq()
      let onAbort: (() => void) | undefined
      try {
        await Promise.race([
          agent.select(model.modelID),
          new Promise<never>((_, reject) => {
            onAbort = () => reject(probeSignal.reason)
            probeSignal.addEventListener("abort", onAbort, { once: true })
          }),
        ])
      } catch {
        if (signal.aborted) throw signal.reason
        if (deadline.aborted) break
        continue
      } finally {
        if (onAbort) probeSignal.removeEventListener("abort", onAbort)
      }
      await usage.wait(before, options?.modelMs ?? MODEL_USAGE_MS, probeSignal)
      if (signal.aborted) throw signal.reason
      if (deadline.aborted) break
      const limit = usage.current()
      if (limit !== undefined) limits[model.id] = limit
    }
    return limits
  } finally {
    probeSignal.removeEventListener("abort", stop)
  }
}

async function discover(directory: string, signal: AbortSignal) {
  let observedLimit: number | undefined
  let usageSeq = 0
  let notifyUsage: (() => void) | undefined
  const usage: UsageProbe = {
    current: () => observedLimit,
    seq: () => usageSeq,
    wait: (afterSeq, ms, waitSignal) => {
      if (usageSeq > afterSeq || waitSignal.aborted) return Promise.resolve()
      return new Promise<void>((resolve) => {
        const done = () => {
          clearTimeout(timer)
          waitSignal.removeEventListener("abort", done)
          if (notifyUsage === done) notifyUsage = undefined
          resolve()
        }
        notifyUsage = done
        waitSignal.addEventListener("abort", done, { once: true })
        const timer = setTimeout(done, ms)
      })
    },
  }
  const agent = await connectAntigravity(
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
    const limits = await probeContextLimits(agent, models, usage, signal)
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
    const decodeLimits = (raw: unknown) => {
      const parsed = Schema.decodeUnknownOption(StoredLimits)(raw)
      return new Map<string, number>(
        Option.isSome(parsed)
          ? Object.entries(parsed.value).filter(([, size]) => Number.isFinite(size) && size > 0)
          : [],
      )
    }
    // Verified limits come from real turn usage_update events and always take precedence over
    // best-effort discovery probing. Each model is persisted under its own key so concurrent
    // Locations never overwrite each other's verified limits; legacy combined map stays readable.
    const verifiedLimits = decodeLimits(yield* ctx.storage.get(CONTEXT_LIMITS_KEY))
    const hydrateVerifiedLimits = (modelIDs: readonly string[]) =>
      Effect.forEach(
        modelIDs,
        (modelID) =>
          ctx.storage.get(contextLimitKey(modelID)).pipe(
            Effect.map((raw) => {
              const size = Option.getOrUndefined(Schema.decodeUnknownOption(Schema.Number)(raw))
              if (size !== undefined && Number.isFinite(size) && size > 0) {
                const normalized = Math.floor(size)
                const changed = verifiedLimits.get(modelID) !== normalized
                verifiedLimits.set(modelID, normalized)
                return changed
              }
              return false
            }),
            Effect.orElseSucceed(() => false),
          ),
        { concurrency: "unbounded" },
      ).pipe(Effect.map((changes) => changes.some(Boolean)))
    if (discovered?.models.length) yield* hydrateVerifiedLimits(discovered.models.map((model) => model.id))
    let probedLimits = decodeLimits(yield* ctx.storage.get(PROBED_LIMITS_KEY))
    yield* Effect.acquireRelease(
      Effect.sync(() =>
        registerContextLimitReloader(ctx.location.directory, verifiedLimits, (modelID, size) =>
          ctx.storage
            .set(contextLimitKey(modelID), size)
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
          limit: { context: verifiedLimits.get(model.id) ?? probedLimits.get(model.id) ?? 0, output: 0 },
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
      Effect.flatMap((result) =>
        Effect.gen(function* () {
          const nextCatalog = { models: result.models, image: result.image }
          const catalogChanged = !isDeepStrictEqual(discovered, nextCatalog)
          discovered = nextCatalog
          const verifiedChanged = yield* hydrateVerifiedLimits(result.models.map((model) => model.id))
          const nextProbed = new Map<string, number>(
            Object.entries(result.limits).filter(([, size]) => Number.isFinite(size) && size > 0),
          )
          const probedChanged =
            nextProbed.size !== probedLimits.size ||
            [...nextProbed.entries()].some(([modelID, size]) => probedLimits.get(modelID) !== size)
          probedLimits = nextProbed
          yield* Effect.all([
            ctx.storage.set(CATALOG_KEY, nextCatalog).pipe(Effect.ignore),
            probedChanged
              ? ctx.storage.set(PROBED_LIMITS_KEY, Object.fromEntries(probedLimits)).pipe(Effect.ignore)
              : Effect.void,
          ])
          if (catalogChanged || probedChanged || verifiedChanged) yield* ctx.provider.reload()
        }),
      ),
      Effect.catch((error) =>
        Effect.logWarning("Antigravity models unavailable; check agy and agy acp --login", { error }),
      ),
      Effect.forkScoped,
    )
  }),
} satisfies PluginInternal.InternalPlugin)
