import { createHash } from "node:crypto"
import { Flag } from "@opencode/core/flag"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { AbsolutePath } from "@opencode/core/schema"
import type { Session } from "@opencode/core/session"
import type { SessionMessage } from "@opencode/core/session/message"
import { SessionViewReader } from "@opencode/core/session/view-reader"
import { ConflictError, ServiceUnavailableError } from "@opencode/protocol/errors"
import { Global } from "@opencode/util/global"
import { Effect } from "effect"
import { type HttpServerRequest, HttpServerResponse } from "effect/http"
import { matchesIfNoneMatch } from "../middleware/etag"
import { missingMessage, missingSession } from "./session-error"

/** `sessionView.*` in the `server.experimental` group. */
export const makeSessionView = Effect.gen(function* () {
  const views = yield* SessionViewReader.Service
  const global = yield* Global.Service
  const locations = yield* LocationServiceMap.Service
  // The routes have no Location of their own, so the flag is read from the server's base configuration, as machines' is.
  const enabled = Flag.enabled("session_view").pipe(
    Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(global.config) }))),
    Effect.orElseSucceed(() => false),
    Effect.filterOrFail(
      (on) => on,
      () =>
        new ServiceUnavailableError({
          message: "Session views are off. Turn on the session_view flag.",
          service: "session_view",
        }),
    ),
  )

  return {
    message: Effect.fn("SessionViewHandler.message")(function* (
      sessionID: Session.ID,
      query: { readonly before?: string; readonly maxBytes?: string },
      request: HttpServerRequest.HttpServerRequest,
    ) {
      yield* enabled
      const page = yield* views
        .page({ sessionID, before: integer(query.before), maxBytes: integer(query.maxBytes) })
        .pipe(Effect.catchTag("Session.NotFoundError", missingSession))
      return respond(request, page)
    }),
    part: Effect.fn("SessionViewHandler.part")(function* (
      params: { readonly sessionID: Session.ID; readonly messageID: SessionMessage.ID; readonly ordinal: string },
      query: { readonly detailRevision?: string },
      request: HttpServerRequest.HttpServerRequest,
    ) {
      yield* enabled
      const { json, detailRevision } = yield* views.part({ ...params, ordinal: Number(params.ordinal) }).pipe(
        Effect.catchTags({
          "Session.NotFoundError": missingSession,
          "Session.MessageNotFoundError": missingMessage,
        }),
      )
      if (query.detailRevision !== undefined && query.detailRevision !== detailRevision)
        return yield* new ConflictError({ message: "This part has changed", resource: params.messageID })
      return respond(request, json)
    }),
  }
})

const integer = (value: string | undefined) => (value === undefined ? undefined : Number(value))

function respond(request: HttpServerRequest.HttpServerRequest, body: string) {
  // Weak, since the same body may be sent compressed or not.
  const etag = `W/"${createHash("sha256").update(body).digest("base64url")}"`
  const headers = { etag, "cache-control": "private, no-store", "x-content-type-options": "nosniff" }
  if (matchesIfNoneMatch(request.headers["if-none-match"], etag))
    return HttpServerResponse.empty({ status: 304, headers })
  return HttpServerResponse.text(body, { contentType: "application/json", headers })
}
