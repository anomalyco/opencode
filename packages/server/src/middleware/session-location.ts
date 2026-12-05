import { Instance } from "@opencode/core/instance/service"
import { Session } from "@opencode/core/session"
import { Effect, Layer } from "effect"
import { HttpRouter, HttpServerResponse } from "effect/http"
import { HttpApiMiddleware } from "effect/http-api"
import {
  LocationNotFoundError,
  InvalidRequestError,
  PermissionNotFoundError,
  SessionNotFoundError,
} from "@opencode/protocol/errors"
import { locationErrors, sessionInfo, type LocationServices } from "../location"

export class SessionLocationMiddleware extends HttpApiMiddleware.Service<
  SessionLocationMiddleware,
  { provides: LocationServices }
>()("@opencode/HttpApiSessionLocation", {
  error: [InvalidRequestError, SessionNotFoundError, LocationNotFoundError],
}) {}

export const sessionLocationLayer = Layer.effect(
  SessionLocationMiddleware,
  Effect.gen(function* () {
    const sessions = yield* Session.Service
    const instances = yield* Instance.Service

    return SessionLocationMiddleware.of((effect, options) =>
      Effect.gen(function* () {
        const route = yield* HttpRouter.RouteContext
        const session = yield* sessionInfo(sessions, route.params.sessionID)
        // Permission requests live in memory, so a Session without live capabilities has none pending.
        // Reading one must not boot its Location.
        if (
          options.endpoint.identifier === "session.permission.get" &&
          instances.live &&
          !(yield* instances.live(session))
        ) {
          const requestID = route.params.requestID ?? ""
          return yield* HttpServerResponse.schemaJson(PermissionNotFoundError)(
            new PermissionNotFoundError({ requestID, message: `Permission request not found: ${requestID}` }),
            { status: 404 },
          ).pipe(Effect.orDie)
        }
        return yield* effect.pipe(instances.provide(session), locationErrors)
      }),
    )
  }),
)
