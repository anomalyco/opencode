export * as WarmingPlugin from "./warming.js"

import { define } from "@opencode/plugin/effect/plugin"
import type { SessionHooks } from "@opencode/plugin/effect/session"
import type { Provider } from "@opencode/schema/provider"
import type { Session } from "@opencode/schema/session"
import { ConfigWarming } from "@opencode/schema/config/warming"
import { withoutParentSpan } from "@opencode/util/observability/tracing"
import { Cause, Clock, Data, Deferred, Duration, Effect, FiberMap, Option, Schema, Stream } from "effect"
import { Config } from "../config.js"
import { LocationServiceMap } from "../location-service-map.js"
import { ModelResolver } from "../model-resolver.js"
import { resolveModel } from "./optimize.js"

const decodeWarming = Schema.decodeUnknownOption(ConfigWarming.Warming)

const defaults = {
  prompt: "This is a keep-alive request. Do not perform any work or use tools. Reply with exactly: OK",
  interval: "auto" as "auto" | Duration.Duration,
  duration: Duration.minutes(30),
}

/** `ttl` is how long the provider keeps a cache entry after the request that last sent it, when that is known. */
type Settings = typeof defaults & { auto: boolean; interval: Duration.Duration; ttl: Duration.Duration | undefined }

/** Whether a session is warmed after a request, and why not. */
type Decision = Data.TaggedEnum<{
  Warm: { readonly settings: Settings }
  /** Neither the top-level `warming` nor the model's `cache.warming` turns it on. */
  Off: {}
  /** `"auto"` timing only makes sense when the provider supports explicit prompt-cache markers. */
  NoExplicitCache: {}
  /** `"auto"` timing on a cache that lasts at least `duration`, so no ping is needed before the window closes. */
  CacheOutlivesWindow: {}
  /** An explicit interval that isn't positive and shorter than a finite `duration`. */
  InvalidInterval: { readonly interval: Duration.Duration; readonly duration: Duration.Duration }
  /** An explicit interval no shorter than the model's known `cache.ttl`, so every ping would land after it expired. */
  IntervalOutlivesCache: { readonly interval: Duration.Duration; readonly ttl: Duration.Duration }
}>
const Decision = Data.taggedEnum<Decision>()

// The interval for "auto" when the model has no cache.ttl, a little under the five minutes most explicit caches last.
const fallbackInterval = Duration.minutes(4)
const fallbackTTL = Duration.minutes(5)

export const Plugin = define({
  id: "opencode.warming",
  effect: Effect.fn(function* (ctx) {
    const config = yield* Config.Service
    const resolver = yield* ModelResolver.Service
    const models = new Map<string, ModelResolver.Resolved["model"]>()
    // A model's or provider's `cache.warming` overrides the top-level `warming`.
    const decide = Effect.fn("WarmingPlugin.decide")(function* (event: SessionHooks["context"]) {
      // Warming must never fail the request it hooks, so an unreadable catalog falls back to the top-level setting.
      const selected = yield* resolveModel(ctx, event).pipe(Effect.orElseSucceed(() => undefined))
      const cache = selected?.settings?.cache
      const local = cache?.warming === undefined ? undefined : Option.getOrUndefined(decodeWarming(cache.warming))
      if (cache?.warming !== undefined && local === undefined)
        yield* Effect.logWarning("invalid cache.warming setting; using the top-level warming setting", {
          model: event.model,
        })
      const global = Config.latest(yield* config.entries(), "warming")
      if (!(local ?? global)) return Decision.Off()
      // The keep-alive prompt is only set at the top level; a model's setting changes timing.
      const settings = {
        ...defaults,
        ...(typeof global === "object" ? global : {}),
        ...(typeof local === "object" ? local : {}),
      }
      const auto = settings.interval === "auto"
      const key = `${event.model.providerID}/${event.model.id}`
      if (auto && selected && !models.has(key)) {
        const resolved = yield* resolver.resolveModel(selected).pipe(Effect.orElseSucceed(() => undefined))
        if (resolved) models.set(key, resolved.model)
      }
      const modelCache = auto ? models.get(key)?.capabilities?.cache : undefined
      const explicit = modelCache === false ? undefined : modelCache?.explicit
      if (auto && !explicit) return Decision.NoExplicitCache()
      const { duration } = settings
      const ttl = parseTTL(cache?.ttl) ?? (typeof explicit === "object" ? shortestTTL(explicit.ttl) : undefined)
      // "auto" pings at 90% of the cache's lifetime, so it lands before the cache expires.
      const interval =
        settings.interval === "auto" ? (ttl ? Duration.times(ttl, 0.9) : fallbackInterval) : settings.interval
      // The full TTL can cover the window even when the 90% interval falls inside it.
      if (auto && Duration.isFinite(duration) && Duration.isGreaterThanOrEqualTo(ttl ?? fallbackTTL, duration))
        return Decision.CacheOutlivesWindow()
      const valid =
        Duration.isFinite(duration) &&
        Duration.isGreaterThan(interval, Duration.zero) &&
        Duration.isLessThan(interval, duration)
      if (valid && ttl && Duration.isGreaterThanOrEqualTo(interval, ttl))
        return Decision.IntervalOutlivesCache({ interval, ttl })
      // Without a cache.ttl, an interval shorter than five minutes assumes the five minutes most explicit caches last,
      // and a longer explicit one implies a cache that lasts at least that long, so it sets no earlier deadline.
      if (valid)
        return Decision.Warm({
          settings: {
            ...settings,
            auto,
            interval,
            ttl: ttl ?? (Duration.isLessThan(interval, fallbackTTL) ? fallbackTTL : undefined),
          },
        })
      return Decision.InvalidInterval({ interval, duration })
    })

    // Each warmed session's loop. A real request replaces it, and closing the plugin interrupts them all.
    const loops = yield* FiberMap.make<Session.ID>()
    // A ping during a model request would compete with it, which stalls single-slot local models. A request runs from
    // its context or compaction hook, because `session.step.started` waits for the first response chunk, until an end
    // event completes and removes its entry.
    const running = new Map<Session.ID, Deferred.Deferred<void>>()
    // Sessions already told why automatic warming is skipped; the checks still run on every request.
    const skipped = new Map<Session.ID, "CacheOutlivesWindow" | "NoExplicitCache">()

    // The interval counts from when the latest request or ping was sent, since that is when the cache's lifetime starts.
    const warm = Effect.fnUntraced(function* (sessionID: Session.ID, settings: Settings, sent: number) {
      const expires = sent + Duration.toMillis(settings.duration)
      while (true) {
        const due = Math.min(sent + Duration.toMillis(settings.interval), expires)
        yield* Effect.sleep(Duration.millis(due - (yield* Clock.currentTimeMillis)))
        // A ping after the cache expired would only write a new one, and none is wanted after the window closes, so a
        // late wake or a request that outlasts either deadline stops the loop until the next real request.
        const deadline = settings.ttl ? Math.min(sent + Duration.toMillis(settings.ttl), expires) : expires
        if ((yield* Clock.currentTimeMillis) >= deadline) return
        const request = running.get(sessionID)
        if (request) {
          // Ping as soon as the request ends, if it ends before the deadline.
          const remaining = deadline - (yield* Clock.currentTimeMillis)
          const ended = yield* Deferred.await(request).pipe(Effect.timeoutOption(Duration.millis(remaining)))
          if (Option.isNone(ended) || (yield* Clock.currentTimeMillis) >= deadline) return
        }

        sent = yield* Clock.currentTimeMillis
        yield* Effect.logInfo("warming session", { sessionID })
        const result = yield* ctx.session
          .generate({ sessionID, prompt: settings.prompt })
          .pipe(
            Effect.catchCause((cause) =>
              Cause.hasInterruptsOnly(cause)
                ? Effect.failCause(cause)
                : Effect.logWarning("failed to warm session", { sessionID, cause }).pipe(Effect.as(undefined)),
            ),
          )
        // A ping that wrote more than it read rebuilt the cache instead of keeping it, so later pings would keep
        // paying for that. Providers that report no cache usage never count as a miss.
        if (result && result.tokens.cache.read < result.tokens.cache.write)
          return yield* Effect.logInfo("stopped warming session after a cache miss", {
            sessionID,
            read: result.tokens.cache.read,
            write: result.tokens.cache.write,
          })
      }
    })

    const hook = (tracked: boolean) => (event: SessionHooks["context"]) =>
      Effect.gen(function* () {
        const session = yield* ctx.session.get({ sessionID: event.sessionID }).pipe(Effect.orDie)
        if (session.parentID) return
        if (session.time.archived) {
          skipped.delete(event.sessionID)
          return yield* FiberMap.remove(loops, event.sessionID)
        }
        if (tracked && !running.has(event.sessionID)) running.set(event.sessionID, yield* Deferred.make<void>())
        const stop = FiberMap.remove(loops, event.sessionID)
        const skip = (reason: "CacheOutlivesWindow" | "NoExplicitCache") =>
          Effect.gen(function* () {
            yield* stop
            if (skipped.get(event.sessionID) === reason) return
            skipped.set(event.sessionID, reason)
            yield* Effect.logInfo(
              reason === "CacheOutlivesWindow"
                ? "not warming: the prompt cache outlives the warming window"
                : "not warming: the model does not support explicit prompt caching",
              { sessionID: event.sessionID, model: event.model },
            )
          })
        yield* Decision.$match(yield* decide(event), {
          Warm: ({ settings }) =>
            Effect.gen(function* () {
              // Our own ping runs these hooks too. Once generate exposes request metadata, tag it instead.
              if (text(event) === settings.prompt) return
              skipped.delete(event.sessionID)
              if (!(yield* FiberMap.has(loops, event.sessionID)))
                yield* Effect.logInfo("scheduled session warming", {
                  sessionID: event.sessionID,
                  interval: settings.interval,
                })
              // Replacing the loop restarts the interval and the window, and cancels a ping in flight.
              yield* FiberMap.run(
                loops,
                event.sessionID,
                withoutParentSpan(warm(event.sessionID, settings, yield* Clock.currentTimeMillis)),
              )
            }),
          Off: () => stop,
          InvalidInterval: (decision) =>
            Effect.logWarning("warming interval must be positive and shorter than a finite duration", {
              interval: decision.interval,
              duration: decision.duration,
            }).pipe(Effect.andThen(stop)),
          IntervalOutlivesCache: (decision) =>
            Effect.logWarning("warming interval must be shorter than the model's cache.ttl", {
              model: event.model,
              interval: decision.interval,
              ttl: decision.ttl,
            }).pipe(Effect.andThen(stop)),
          CacheOutlivesWindow: () => skip("CacheOutlivesWindow"),
          NoExplicitCache: () => skip("NoExplicitCache"),
        })
      })
    yield* ctx.session.hook("context", hook(true))
    yield* ctx.session.hook("compaction", hook(true))
    // Generate requests report no end, so they don't count as running.
    yield* ctx.session.hook("generate", hook(false))

    // A turn always ends with an execution event and a compaction with its own, so a request that ends without its
    // own event can't stay running past them.
    yield* ctx.event
      .subscribe({
        types: [
          "config.updated",
          "model.updated",
          "provider.updated",
          "session.step.streamed",
          "session.step.failed",
          "session.compaction.ended",
          "session.compaction.failed",
          "session.execution.succeeded",
          "session.execution.failed",
          "session.execution.interrupted",
          "session.archived",
          "session.deleted",
          "session.moved",
        ],
      })
      .pipe(
        Stream.runForEach((event) =>
          Effect.gen(function* () {
            if (
              event.type === "config.updated" ||
              event.type === "model.updated" ||
              event.type === "provider.updated"
            ) {
              models.clear()
              return
            }
            const sessionID = event.data.sessionID
            // Plugin instances belong to a Location, and session.moved reaches both the source and the destination.
            // The source stops its loop so the destination's instance, which the next request schedules, is the only
            // one warming the session. The destination ignores it: a request may already be running there.
            if (event.type === "session.moved") {
              const destination = LocationServiceMap.canonical(event.data.location)
              const self = LocationServiceMap.canonical(ctx.location)
              if (destination.directory === self.directory && destination.workspaceID === self.workspaceID) return
            }
            if (event.type === "session.execution.failed") yield* FiberMap.remove(loops, sessionID)
            if (
              event.type === "session.archived" ||
              event.type === "session.deleted" ||
              event.type === "session.moved"
            ) {
              skipped.delete(sessionID)
              yield* FiberMap.remove(loops, sessionID)
              if (event.type === "session.archived") return
            }
            const request = running.get(sessionID)
            running.delete(sessionID)
            if (request) yield* Deferred.succeed(request, undefined)
          }),
        ),
        Effect.forkScoped({ startImmediately: true }),
      )
  }),
})

function text(event: SessionHooks["context"]) {
  const message = event.messages.at(-1)
  if (message?.role !== "user" || message.content.length !== 1) return
  const part = message.content[0]
  return part?.type === "text" ? part.text : undefined
}

const units = { ms: 1, s: 1_000, m: 60_000, h: 3_600_000, d: 86_400_000 }

function parseTTL(ttl: Provider.CacheTTL | undefined) {
  const match = ttl?.match(/^([\d.]+)(ms|s|m|h|d)$/)
  if (match) return Duration.millis(Number(match[1]) * units[match[2] as keyof typeof units])
}

function shortestTTL(ttls: ReadonlyArray<Provider.CacheTTL> | undefined) {
  return ttls?.reduce<Duration.Duration | undefined>((shortest, ttl) => {
    const parsed = parseTTL(ttl)
    if (!parsed) return shortest
    return shortest ? Duration.min(shortest, parsed) : parsed
  }, undefined)
}
