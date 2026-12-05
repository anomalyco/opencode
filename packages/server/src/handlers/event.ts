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
      Effect.gen(function* () {
        const output = Stream.unwrap(
          feed
            .subscribe({ types: ctx.query.types, progress: ctx.query.progress })
            .pipe(
              Effect.map((subscription) =>
                Stream.make(
                  EventFeed.frame({
                    id: Event.ID.create(),
                    type: "server.connected",
                    data: { stream: subscription.id },
                  }),
                ).pipe(
                  Stream.concat(
                    subscription.events.pipe(
                      Stream.catchTag("EventFeed.SubscriberOverflow", (error) =>
                        Stream.fromEffect(
                          Effect.logWarning("Event stream subscriber overflowed; closing for resync", {
                            stream: subscription.id,
                            capacity: error.capacity,
                            bufferedBytes: error.bufferedBytes,
                            maxBufferedBytes: error.maxBufferedBytes,
                          }).pipe(Effect.as(EventFeed.overflowFrame(error))),
                        ),
                      ),
                    ),
                  ),
                ),
              ),
            ),
        )
        const heartbeat = Stream.tick("15 seconds").pipe(Stream.map(() => ": heartbeat\n\n"))
        return HttpServerResponse.stream(
          output.pipe(Stream.merge(heartbeat, { haltStrategy: "left" }), Stream.encodeText),
          {
            contentType: "text/event-stream",
            headers: {
              "Cache-Control": "no-cache, no-transform",
              "X-Accel-Buffering": "no",
              "X-Content-Type-Options": "nosniff",
            },
          },
        )
      }),
    )
  }),
)
