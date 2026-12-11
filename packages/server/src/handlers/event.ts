import { Event } from "@opencode/schema/event"
import { Session } from "@opencode/schema/session"
import { EventStreamNotFoundError } from "@opencode/protocol/errors"
import { Effect, Stream } from "effect"
import { HttpServerResponse } from "effect/http"
import { HttpApiBuilder, HttpApiSchema } from "effect/http-api"
import { Api } from "../api"
import { EventFeed } from "../event-feed"

export const EventHandler = HttpApiBuilder.group(Api, "server.event", (handlers) =>
  Effect.gen(function* () {
    const feed = yield* EventFeed.Service
    return handlers
      .handle(
        "event.focus",
        Effect.fnUntraced(function* (ctx) {
          if (!(yield* feed.focus(ctx.params.stream, ctx.payload.sessionIDs)))
            return yield* new EventStreamNotFoundError({
              stream: ctx.params.stream,
              message: "No open event stream has this ID",
            })
          return HttpApiSchema.NoContent.make()
        }),
      )
      .handleRaw("event.subscribe", (ctx) =>
        Effect.gen(function* () {
          const output = Stream.unwrap(
            feed
              .subscribe(
                ctx.query.types,
                ctx.query.focusSessionIDs === undefined
                  ? undefined
                  : ctx.query.focusSessionIDs === ""
                    ? []
                    : ctx.query.focusSessionIDs.split(",").map((id) => Session.ID.make(id)),
              )
              .pipe(
                Effect.map((subscription) =>
                  Stream.make(
                    EventFeed.frame({
                      id: Event.ID.create(),
                      type: "server.connected",
                      data: { stream: subscription.id },
                    }),
                  ).pipe(Stream.concat(subscription.events)),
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
