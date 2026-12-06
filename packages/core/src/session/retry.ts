export * as SessionRetry from "./retry.js"

import { Clock, Context, Deferred, Duration, Effect, Layer } from "effect"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Bus } from "../bus.js"
import { SessionError } from "@opencode/schema/session-error"
import { SessionEvent } from "./event.js"
import { SessionMessage } from "./message.js"
import { SessionSchema } from "./schema.js"

export interface Target {
  readonly sessionID: SessionSchema.ID
  readonly assistantMessageID: SessionMessage.ID
  readonly attempt: number
}

export interface Interface {
  readonly wait: (input: Target & { readonly delay: number; readonly error: SessionError.Error }) => Effect.Effect<void>
  readonly retry: (input: Target) => Effect.Effect<boolean>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/SessionRetry") {}

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const bus = yield* Bus.Service
    const waiting = new Map<SessionSchema.ID, Target & { readonly signal: Deferred.Deferred<void> }>()

    return Service.of({
      wait: (input) =>
        Effect.acquireUseRelease(
          Effect.sync(() => {
            const entry = { ...input, signal: Deferred.makeUnsafe<void>() }
            waiting.set(input.sessionID, entry)
            return entry
          }),
          (entry) =>
            Effect.gen(function* () {
              const scheduled = yield* Clock.currentTimeMillis
              // Register before publishing so clients can act as soon as the countdown is visible.
              yield* bus.publish(SessionEvent.RetryScheduled, {
                sessionID: input.sessionID,
                assistantMessageID: input.assistantMessageID,
                attempt: input.attempt,
                at: scheduled + input.delay,
                error: input.error,
              })
              const remaining = Math.max(0, scheduled + input.delay - (yield* Clock.currentTimeMillis))
              yield* Effect.raceFirst(Effect.sleep(Duration.millis(remaining)), Deferred.await(entry.signal))
            }),
          (entry) =>
            Effect.sync(() => {
              if (waiting.get(input.sessionID) === entry) waiting.delete(input.sessionID)
            }),
        ),
      retry: Effect.fn("SessionRetry.retry")(
        function* (input) {
          const entry = waiting.get(input.sessionID)
          if (!entry || entry.assistantMessageID !== input.assistantMessageID || entry.attempt !== input.attempt)
            return false
          // Consume once: duplicate or delayed requests must not skip the next attempt's backoff.
          waiting.delete(input.sessionID)
          return yield* Deferred.succeed(entry.signal, undefined)
        },
        Effect.uninterruptible,
      ),
    })
  }),
)

export const node = makeGlobalNode({
  service: Service,
  layer,
  deps: [Bus.node],
})
