import { Event } from "@opencode/schema/event"
import { Effect, Stream } from "effect"
import { HttpServerResponse } from "effect/http"
import { HttpApiBuilder } from "effect/http-api"
import { Api } from "../api"
import { EventFeed } from "../event-feed"

export const EventHandler = HttpApiBuilder.group(Api, "server.event", (handlers) =>
  Effect.gen(function* () {
    const feed = yield* EventFeed.Service
    return handlers.handleRaw("event.subscribe", (ctx) =>
      Effect.succeed(
        HttpServerResponse.stream(
          Stream.unwrap(
            feed.subscribeBytes(ctx.query.types, { heartbeat: true }).pipe(
              Effect.map((subscription) =>
                Stream.make(
                  EventFeed.frameBytes({
                    id: Event.ID.create(),
                    type: "server.connected",
                    data: { stream: subscription.id },
                  }),
                ).pipe(Stream.concat(subscription.events)),
              ),
            ),
          ),
          {
            contentType: "text/event-stream",
            headers: {
              "Cache-Control": "no-cache, no-transform",
              "X-Accel-Buffering": "no",
              "X-Content-Type-Options": "nosniff",
            },
          },
        ),
      ),
    )
  }),
)