import { Flag } from "@opencode/core/flag"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Project } from "@opencode/core/project"
import { ForbiddenError, ServiceUnavailableError } from "@opencode/protocol/errors"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { Cause, Effect } from "effect"
import type { HttpServerRequest } from "effect/http"
import { HttpApiBuilder } from "effect/http-api"
import { Api } from "../api"
import { locationErrors, requestRef } from "../location"

export const LocationHandler = HttpApiBuilder.group(Api, "server.location", (handlers) =>
  Effect.gen(function* () {
    const locations = yield* LocationServiceMap.Service
    return handlers
      .handle(
        "location.get",
        Effect.fnUntraced(function* () {
          const location = yield* Location.Service
          return new Location.Info({
            directory: location.directory,
            project: location.project,
          })
        }),
      )
      .handle("location.reload", () =>
        locations.reload.pipe(
          Effect.withSpan("LocationServiceMap.reload"),
          Effect.catchCause((cause) =>
            Cause.hasInterruptsOnly(cause)
              ? Effect.failCause(Cause.fromReasons<never>(cause.reasons.filter(Cause.isInterruptReason)))
              : Effect.fail(new ServiceUnavailableError({ message: Cause.pretty(cause), service: "location" })),
          ),
        ),
      )
  }),
)

export const makeScratch = Effect.gen(function* () {
  const locations = yield* LocationServiceMap.Service
  const global = yield* Global.Service
  const fs = yield* FSUtil.Service
  return Effect.fn("LocationHandler.scratch")(function* (request: HttpServerRequest.HttpServerRequest) {
    const enabled = yield* Flag.enabled("no_project").pipe(
      Effect.provide(locations.get(requestRef(request))),
      locationErrors,
    )
    if (!enabled) return yield* new ForbiddenError({ message: "No project is disabled" })
    return yield* Project.scratch(fs, global).pipe(
      Effect.mapError((error) => new ServiceUnavailableError({ message: error.message, service: "location" })),
    )
  })
})
