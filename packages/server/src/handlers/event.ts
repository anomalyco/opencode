import { Devices } from "@opencode/core/device"
import { Event } from "@opencode/schema/event"
import { Deferred, Effect, Option, Stream } from "effect"
import { HttpServerResponse } from "effect/http"
import { HttpApiBuilder } from "effect/http-api"
import { Api } from "../api"
import { ServerAuth } from "../auth"
import { EventFeed } from "../event-feed"
import { principalKey, resolvePrincipal } from "../middleware/authorization"
import { DeviceStreamTracker } from "../stream-tracker"

export const EventHandler = HttpApiBuilder.group(Api, "server.event", (handlers) =>
  Effect.gen(function* () {
    const feed = yield* EventFeed.Service
    const auth = yield* ServerAuth.Config
    const devices = Option.getOrUndefined(yield* Effect.serviceOption(Devices.Service))
    const streamTracker = Option.getOrUndefined(yield* Effect.serviceOption(DeviceStreamTracker.Service))
    return handlers.handleRaw("event.subscribe", (ctx) =>
      Effect.gen(function* () {
        const principal = ServerAuth.required(auth) ? yield* resolvePrincipal(ctx.request, auth, devices) : undefined
        const trackedPrincipal = principal ? principalKey(principal) : undefined

        const output = Stream.unwrap(
          Effect.gen(function* () {
            const revoked = yield* Deferred.make<void>()
            if (streamTracker && trackedPrincipal !== undefined) {
              yield* streamTracker.track(trackedPrincipal, {
                close: () => {
                  Effect.runFork(Deferred.succeed(revoked, undefined))
                },
              })
            }
            const subscription = yield* feed.subscribe(ctx.query.types)
            const events = Stream.make(
              EventFeed.frame({
                id: Event.ID.create(),
                type: "server.connected",
                data: { stream: subscription.id },
              }),
            ).pipe(Stream.concat(subscription.events))
            const heartbeat = Stream.tick("15 seconds").pipe(Stream.map(() => ": heartbeat\n\n"))
            return events.pipe(
              Stream.merge(heartbeat, { haltStrategy: "left" }),
              Stream.interruptWhen(Deferred.await(revoked)),
              Stream.encodeText,
            )
          }),
        )
        return HttpServerResponse.stream(output, {
          contentType: "text/event-stream",
          headers: {
            "Cache-Control": "no-cache, no-transform",
            "X-Accel-Buffering": "no",
            "X-Content-Type-Options": "nosniff",
          },
        })
      }),
    )
  }),
)
