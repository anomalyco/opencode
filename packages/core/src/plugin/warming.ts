export * as WarmingPlugin from "./warming.js"

import { define } from "@opencode/plugin/effect/plugin"
import type { SessionHooks } from "@opencode/plugin/effect/session"
import type { Provider } from "@opencode/schema/provider"
import type { Session } from "@opencode/schema/session"
import { ConfigWarming } from "@opencode/schema/config/warming"
import { withoutParentSpan } from "@opencode/util/observability/tracing"
import { Cause, Clock, Data, Deferred, Duration, Effect, FiberMap, Option, Schema, Stream } from "effect"
import { Config } from "../config.js"
import { resolveModel } from "./optimize.js"

const decodeWarming = Schema.decodeUnknownOption(ConfigWarming.Warming)

const defaults = {
  prompt: "This is a keep-alive request. Do not perform any work or use tools. Reply with exactly: OK",
  interval: "auto" as "auto" | Duration.Duration,
  duration: Duration.minutes(30),
}

/** `ttl` is how long the provider keeps a cache entry after the request that last sent it. */
type Settings = typeof defaults & {
  interval: Duration.Duration
  ttl: Duration.Duration
  model: string
  reportsCacheRead: boolean
}

/** Whether a session is warmed after a request, and why not. */
type Decision = Data.TaggedEnum<{
  Warm: { readonly settings: Settings }
  /** Neither the top-level `warming` nor the model's `cache.warming` turns it on. */
  Off: {}
  /** `"auto"` timing on a cache that lasts longer than `duration`, so no ping is needed before the window closes. */
  CacheOutlivesWindow: {}
  /** An explicit interval that isn't positive and shorter than a finite `duration`. */
  InvalidInterval: { readonly interval: Duration.Duration; readonly duration: Duration.Duration }
}>
const Decision = Data.taggedEnum<Decision>()

// The interval for "auto" when the model has no cache.ttl, a little under the five minutes most explicit caches last.
const fallbackInterval = Duration.minutes(4)
const fallbackTTL = Duration.minutes(5)

export const Plugin = define({
  id: "opencode.warming",
  effect: Effect.fn(function* (ctx) {
    const config = yield* Config.Service
    // A model's or provider's `cache.warming` overrides the top-level `warming`.
    const decide = Effect.fn("WarmingPlugin.decide")(function* (event: SessionHooks["context"]) {
      // Warming must never fail the request it hooks, so an unreadable catalog falls back to the top-level setting.
      const resolved = yield* resolveModel(ctx, event).pipe(Effect.orElseSucceed(() => undefined))
      const cache = resolved?.settings?.cache
      const reportsCacheRead = resolved?.cost.some((tier) => tier.cache.read > 0) ?? false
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
      const { duration } = settings
      const ttl = parseTTL(cache?.ttl)
      // "auto" pings at 90% of the cache's lifetime, so it lands before the cache expires.
      const interval =
        settings.interval === "auto" ? (ttl ? Duration.times(ttl, 0.9) : fallbackInterval) : settings.interval
      // A cache that outlives the window, such as "1h" with the 30-minute default, needs no keep-alive.
      if (
        settings.interval === "auto" &&
        Duration.isFinite(duration) &&
        Duration.isGreaterThanOrEqualTo(interval, duration)
      )
        return Decision.CacheOutlivesWindow()
      const valid =
        Duration.isFinite(duration) &&
        Duration.isGreaterThan(interval, Duration.zero) &&
        Duration.isLessThan(interval, duration)
      // Without a cache.ttl, an explicit interval longer than five minutes implies a cache that lasts at least that long.
      if (valid)
        return Decision.Warm({
          settings: {
            ...settings,
            interval,
            ttl: ttl ?? Duration.max(fallbackTTL, interval),
            model: modelKey(event.model),
            reportsCacheRead,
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
    // Sessions already told their cache outlives the window; the check runs on every request.
    const outlived = new Set<Session.ID>()
    // Models observed reporting cached reads, distinguishing implicit-cache misses (cache.write === 0) from providers
    // that never report cache usage.
    const cacheReadModels = new Set<string>()
    const sessionModels = new Map<Session.ID, string>()
    const pingModels = new Map<Session.ID, { readonly model: string; readonly reportsCacheRead: boolean }>()

    // The interval counts from when the latest request or ping was sent, since that is when the cache's lifetime starts.
    const warm = Effect.fnUntraced(function* (sessionID: Session.ID, settings: Settings, sent: number) {
      const expires = sent + Duration.toMillis(settings.duration)
      while (true) {
        const due = Math.min(sent + Duration.toMillis(settings.interval), expires)
        yield* Effect.sleep(Duration.millis(due - (yield* Clock.currentTimeMillis)))
        if ((yield* Clock.currentTimeMillis) >= expires) return
        const request = running.get(sessionID)
        if (request) {
          // Ping as soon as the request ends, unless it outlasted the cache: then a ping would only write a new one,
          // so the next real request starts warming again.
          const remaining = sent + Duration.toMillis(settings.ttl) - (yield* Clock.currentTimeMillis)
          const ended = yield* Deferred.await(request).pipe(
            Effect.timeoutOption(Duration.millis(Math.max(0, remaining))),
          )
          if (Option.isNone(ended)) return
        }

        sent = yield* Clock.currentTimeMillis
        pingModels.delete(sessionID)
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
        const ping = pingModels.get(sessionID) ?? {
          model: settings.model,
          reportsCacheRead: settings.reportsCacheRead,
        }
        pingModels.delete(sessionID)
        // Explicit caches signal a miss via cache.write > cache.read; implicit caches (Gemini, OpenAI, DeepSeek)
        // never report cache.write, so stop when a cache-reporting model sends more uncached input than cache read.
        if (result) {
          const { input, cache } = result.tokens
          if (cache.read > 0) cacheReadModels.add(ping.model)
          const missed =
            cache.read < cache.write ||
            ((ping.reportsCacheRead || cacheReadModels.has(ping.model)) && cache.read < input)
          if (missed)
            return yield* Effect.logInfo("stopped warming session after a cache miss", {
              sessionID,
              input,
              read: cache.read,
              write: cache.write,
            })
        }
      }
    })

    const hook = (kind: "context" | "compaction" | "generate") => (event: SessionHooks["context"]) =>
      Effect.gen(function* () {
        const session = yield* ctx.session.get({ sessionID: event.sessionID }).pipe(Effect.orDie)
        if (session.parentID) return
        if (kind === "context") sessionModels.set(event.sessionID, modelKey(event.model))
        if (kind !== "generate" && !running.has(event.sessionID))
          running.set(event.sessionID, yield* Deferred.make<void>())
        const stop = FiberMap.remove(loops, event.sessionID)
        yield* Decision.$match(yield* decide(event), {
          Warm: ({ settings }) =>
            Effect.gen(function* () {
              // Our own ping runs these hooks too. Once generate exposes request metadata, tag it instead.
              if (text(event) === settings.prompt) {
                pingModels.set(event.sessionID, {
                  model: settings.model,
                  reportsCacheRead: settings.reportsCacheRead,
                })
                return
              }
              outlived.delete(event.sessionID)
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
          CacheOutlivesWindow: () =>
            Effect.gen(function* () {
              yield* stop
              if (outlived.has(event.sessionID)) return
              outlived.add(event.sessionID)
              yield* Effect.logInfo("not warming: the prompt cache outlives the warming window", {
                sessionID: event.sessionID,
                model: event.model,
              })
            }),
        })
      })
    yield* ctx.session.hook("context", hook("context"))
    yield* ctx.session.hook("compaction", hook("compaction"))
    // Generate requests report no end, so they don't count as running.
    yield* ctx.session.hook("generate", hook("generate"))

    // A turn always ends with an execution event and a compaction with its own, so a request that ends without its
    // own event can't stay running past them.
    yield* ctx.event
      .subscribe({
        types: [
          "session.step.streamed",
          "session.step.ended",
          "session.step.failed",
          "session.compaction.ended",
          "session.compaction.failed",
          "session.execution.succeeded",
          "session.execution.failed",
          "session.execution.interrupted",
          "session.deleted",
        ],
      })
      .pipe(
        Stream.runForEach((event) =>
          Effect.gen(function* () {
            const sessionID = event.data.sessionID
            if (event.type === "session.step.ended") {
              const key = sessionModels.get(sessionID)
              if (key && event.data.tokens.cache.read > 0) cacheReadModels.add(key)
              return
            }
            const request = running.get(sessionID)
            running.delete(sessionID)
            if (request) yield* Deferred.succeed(request, undefined)
            if (event.type !== "session.deleted") return
            outlived.delete(sessionID)
            sessionModels.delete(sessionID)
            pingModels.delete(sessionID)
            yield* FiberMap.remove(loops, sessionID)
          }),
        ),
        Effect.forkScoped({ startImmediately: true }),
      )
  }),
})

function modelKey(model: SessionHooks["context"]["model"]) {
  return `${model.providerID}/${model.id}`
}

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
