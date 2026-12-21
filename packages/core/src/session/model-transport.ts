export * as SessionModelTransport from "./model-transport.js"

import { WebSocket } from "@opencode/ai/effect"
import { Context, Effect, Layer, Metric } from "effect"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { SessionSchema } from "./schema.js"
import { webSocketConstructor } from "../effect/app-node-platform.js"

const events = Metric.counter("opencode_session_websocket_events_total", {
  description: "Session WebSocket lifecycle events",
  incremental: true,
})

// Reasoning models can stream nothing for several minutes while still working.
export const IDLE_TIMEOUT_MS = 30 * 60 * 1000

/** Selects the connection for one exchange. Its output feeds the affinity key, so changed headers reopen the socket. */
export interface Handshake {
  readonly url: string
  readonly headers: Record<string, string>
}

/**
 * Per-exchange taps. `handshake` runs before the connection is selected; `send` sees each outbound
 * frame after the driver builds it; `receive` sees each inbound frame before the driver observes it.
 */
export interface Interceptor {
  readonly handshake?: (connect: Handshake) => Effect.Effect<Handshake>
  readonly send?: (frame: string) => Effect.Effect<string>
  readonly receive?: (frame: string) => Effect.Effect<string>
}

/** The interceptor of the call in progress. The pool's hooks run in the call's fiber, so they read it from there. */
const CurrentInterceptor = Context.Reference<Interceptor | undefined>("@opencode/SessionModelTransport/Interceptor", {
  defaultValue: () => undefined,
})

export interface Interface {
  /** The pool and the call's interceptor, to provide around a call that passes `webSocket: { session }`. */
  readonly context: (interceptor: Interceptor | undefined) => Context.Context<never>
  readonly close: (sessionID: SessionSchema.ID) => Effect.Effect<void>
  readonly closeAll: Effect.Effect<void>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/SessionModelTransport") {}

export const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const pool = yield* WebSocket.pool({
      // The metric keeps its snake_case event and fallback reason labels.
      onEvent: (event) =>
        Metric.update(
          events.pipe(
            Metric.withAttributes({
              event: event.type.replaceAll("-", "_"),
              ...event.attributes,
              ...(event.attributes.reason === undefined
                ? {}
                : { reason: event.attributes.reason.replaceAll("-", "_") }),
            }),
          ),
          1,
        ),
      onHandshake: (input) =>
        Effect.flatMap(CurrentInterceptor, (interceptor) =>
          interceptor?.handshake
            ? interceptor.handshake({ url: input.url, headers: { ...input.headers } })
            : Effect.succeed(input),
        ),
      onSend: (input) =>
        Effect.flatMap(
          CurrentInterceptor,
          (interceptor) => interceptor?.send?.(input.frame) ?? Effect.succeed(input.frame),
        ),
      onReceive: (input) =>
        Effect.flatMap(
          CurrentInterceptor,
          (interceptor) => interceptor?.receive?.(input.frame) ?? Effect.succeed(input.frame),
        ),
    })
    return Service.of({
      context: (interceptor) =>
        Context.make(WebSocket.Service, pool).pipe(Context.add(CurrentInterceptor, interceptor)),
      close: pool.close,
      closeAll: pool.closeAll,
    })
  }),
)

export const node = makeGlobalNode({ service: Service, layer, deps: [webSocketConstructor] })
