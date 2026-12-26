import type { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { Form } from "@opencode/core/form"
import { Instance } from "@opencode/core/instance/service"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Project } from "@opencode/core/project"
import { Session } from "@opencode/core/session"
import { SessionQuestion } from "@opencode/core/session/question"
import { LocationNotFoundError, InvalidRequestError, SessionNotFoundError } from "@opencode/protocol/errors"
import { Effect, Layer, Schema } from "effect"
import { HttpRouter, HttpServerRequest, HttpServerResponse } from "effect/http"
import { HttpApiMiddleware } from "effect/http-api"
import { locationErrors, requestRef, sessionInfo } from "../location"

export class FormLocationMiddleware extends HttpApiMiddleware.Service<
  FormLocationMiddleware,
  { provides: Form.Service }
>()("@opencode/HttpApiFormLocation", {
  error: [InvalidRequestError, SessionNotFoundError, LocationNotFoundError],
}) {}

export const formLocationLayer = Layer.effect(
  FormLocationMiddleware,
  Effect.gen(function* () {
    const sessions = yield* Session.Service
    const database = yield* Database.Service
    const instances = yield* Instance.Service
    const locations = yield* LocationServiceMap.Service
    const projects = yield* Project.Service
    // Lazily reuse the server's bus and database without opening another Location.
    const scope = yield* Effect.scope
    const services = yield* Effect.context<Bus.Service | Database.Service>()
    const fallback = yield* Effect.cached(Layer.buildWithScope(Form.layer, scope).pipe(Effect.provide(services)))

    return FormLocationMiddleware.of((effect, options) =>
      Effect.gen(function* () {
        const route = yield* HttpRouter.RouteContext
        if (route.params.sessionID === "global") {
          // Temporary MCP elicitation escape hatch. This is still Location-scoped; it only bypasses
          // the session row lookup because some MCP elicitations cannot currently be attributed to
          // a real session. Keep this undocumented and remove once elicitations carry session ownership.
          const request = yield* HttpServerRequest.HttpServerRequest
          return yield* effect.pipe(Effect.provide(locations.get(requestRef(request))), locationErrors)
        }

        const session = yield* sessionInfo(sessions, route.params.sessionID)
        // A cold Location can still have a pending question on another server. Listing must not
        // boot the Location: clients poll whole subagent trees, including deleted worktrees.
        if (options.endpoint.identifier === "session.form.list" && instances.live && !(yield* instances.live(session)))
          return HttpServerResponse.jsonUnsafe({
            data: database.file ? yield* SessionQuestion.list(database.db, session.id) : [],
          })
        return yield* effect.pipe(
          instances.provide(session),
          Effect.catchTag("FileSystem.DirectoryNotFoundError", (error) =>
            Effect.gen(function* () {
              // A renamed worktree can still have a live question on its original server.
              const id = route.params.formID
              if (!database.file || !Schema.is(Form.ID)(id)) return yield* Effect.fail(error)
              const question = yield* SessionQuestion.get(database.db, id, session.location)
              if (question?.form.sessionID !== session.id) return yield* Effect.fail(error)
              const project = yield* projects.resolve(session.location.directory, {
                persist: false,
                local: false,
                workspaceID: session.location.workspaceID,
              })
              return yield* effect.pipe(
                Effect.provide(yield* fallback),
                Effect.provideService(Location.Service, { ...session.location, project }),
              )
            }),
          ),
          locationErrors,
        )
      }),
    )
  }),
)
