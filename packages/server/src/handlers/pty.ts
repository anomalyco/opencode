import { Devices } from "@opencode/core/device"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Pty } from "@opencode/core/pty"
import { PtyProtocol } from "@opencode/core/pty/protocol"
import { PtyTicket } from "@opencode/core/pty/ticket"
import { Deferred, Effect, Exit, Option, Queue } from "effect"
import { HttpServerRequest, HttpServerResponse } from "effect/http"
import { HttpApiBuilder, HttpApiSchema } from "effect/http-api"
import { Socket } from "effect/socket"
import { Api } from "../api"
import { ServerAuth } from "../auth"
import { CorsConfig, isAllowedRequestOrigin } from "../cors"
import {
  resolvePrincipal,
  singleSearchParam,
  validateTicketPrincipal,
} from "../middleware/authorization"
import { RemoteAccess } from "../remote-access"
import { DeviceStreamTracker } from "../stream-tracker"
import { devicesEnabled } from "./device"
import { ForbiddenError, PtyNotFoundError, ServiceUnavailableError } from "@opencode/protocol/errors"
import {
  PTY_CONNECT_TICKET_QUERY,
  PTY_CONNECT_TOKEN_HEADER,
  PTY_CONNECT_TOKEN_HEADER_VALUE,
} from "@opencode/protocol/groups/pty"
import { locationErrors, requestRef, response } from "../location"
import { holdLocation, type Outbound, runPtySocket } from "./pty-socket"

const notFound = (ptyID: Pty.ID) => new PtyNotFoundError({ ptyID, message: `PTY session not found: ${ptyID}` })

export const PtyHandler = HttpApiBuilder.group(Api, "server.pty", (handlers) =>
  Effect.gen(function* () {
    const locations = yield* LocationServiceMap.Service
    const tickets = yield* PtyTicket.Service
    const cors = yield* CorsConfig
    const auth = yield* ServerAuth.Config
    const devices = Option.getOrUndefined(yield* Effect.serviceOption(Devices.Service))
    const streamTracker = Option.getOrUndefined(yield* Effect.serviceOption(DeviceStreamTracker.Service))
    const enabled = yield* devicesEnabled
    const policyDenied = yield* RemoteAccess.make

    return handlers
      .handle(
        "pty.list",
        Effect.fnUntraced(function* () {
          const pty = yield* Pty.Service
          return yield* response(pty.list())
        }),
      )
      .handle(
        "pty.create",
        Effect.fnUntraced(function* (ctx) {
          const pty = yield* Pty.Service
          const location = yield* Location.Service
          return yield* response(
            pty
              .create({
                ...ctx.payload,
                cwd: ctx.payload.cwd || location.directory,
              })
              .pipe(
                Effect.mapError((error) => new ServiceUnavailableError({ message: error.message, service: "pty" })),
              ),
          )
        }),
      )
      .handle(
        "pty.get",
        Effect.fnUntraced(function* (ctx) {
          const pty = yield* Pty.Service
          return yield* response(
            pty.get(ctx.params.ptyID).pipe(Effect.catchTag("Pty.NotFoundError", () => notFound(ctx.params.ptyID))),
          )
        }),
      )
      .handle(
        "pty.update",
        Effect.fnUntraced(function* (ctx) {
          const pty = yield* Pty.Service
          return yield* response(
            pty
              .update(ctx.params.ptyID, ctx.payload)
              .pipe(Effect.catchTag("Pty.NotFoundError", () => notFound(ctx.params.ptyID))),
          )
        }),
      )
      .handle(
        "pty.remove",
        Effect.fnUntraced(function* (ctx) {
          const pty = yield* Pty.Service
          yield* pty
            .remove(ctx.params.ptyID)
            .pipe(Effect.catchTag("Pty.NotFoundError", () => notFound(ctx.params.ptyID)))
          return HttpApiSchema.NoContent.make()
        }),
      )
      .handle(
        "pty.connectToken",
        Effect.fnUntraced(function* (ctx) {
          const request = yield* HttpServerRequest.HttpServerRequest
          // The custom header forces a CORS preflight, so cross-origin browser pages cannot
          // mint tickets without passing the server's origin policy.
          if (
            request.headers[PTY_CONNECT_TOKEN_HEADER] !== PTY_CONNECT_TOKEN_HEADER_VALUE ||
            !isAllowedRequestOrigin(request.headers.origin, request.headers.host, cors)
          )
            return yield* new ForbiddenError({ message: "Invalid PTY connect token request" })
          const pty = yield* Pty.Service
          const location = yield* Location.Service
          yield* pty.get(ctx.params.ptyID).pipe(Effect.catchTag("Pty.NotFoundError", () => notFound(ctx.params.ptyID)))
          const principal = ServerAuth.required(auth) ? yield* resolvePrincipal(request, auth, devices) : undefined
          return yield* response(
            tickets.issue({
              ptyID: ctx.params.ptyID,
              directory: location.directory,
              workspaceID: location.workspaceID,
              ...(principal ? { principalId: ServerAuth.principalId(principal) } : {}),
            }),
          )
        }),
      )
      .handleRaw(
        "pty.connect",
        Effect.fn("PtyHandler.connect")(function* (ctx) {
          if (!isAllowedRequestOrigin(ctx.request.headers.origin, ctx.request.headers.host, cors))
            return HttpServerResponse.empty({ status: 403 })

          const ref = LocationServiceMap.canonical(requestRef(ctx.request))
          const params = yield* HttpServerRequest.ParsedSearchParams
          const ticket = singleSearchParam(params, PTY_CONNECT_TICKET_QUERY)
          let trackedPrincipal: string | undefined
          if (ticket !== undefined) {
            const consumed = yield* tickets.consumePrincipal({
              ticket,
              ptyID: ctx.params.ptyID,
              directory: ref.directory,
              workspaceID: ref.workspaceID,
            })
            if (!consumed.ok) return HttpServerResponse.empty({ status: 403 })
            const rejected = yield* validateTicketPrincipal(consumed.principalId, {
              auth,
              devices,
              policyDenied,
              devicesEnabled: enabled,
            })
            if (rejected !== undefined) return HttpServerResponse.empty({ status: rejected })
            trackedPrincipal = consumed.principalId
          } else if (ServerAuth.required(auth)) {
            const principal = yield* resolvePrincipal(ctx.request, auth, devices, enabled)
            if (!principal) return HttpServerResponse.empty({ status: 401 })
            trackedPrincipal = ServerAuth.principalId(principal)
          }

          return yield* Effect.gen(function* () {
            const pty = yield* Pty.Service
            const exists = yield* pty.get(ctx.params.ptyID).pipe(
              Effect.as(true),
              Effect.catchTag("Pty.NotFoundError", () => Effect.succeed(false)),
            )
            if (!exists) return HttpServerResponse.empty({ status: 404 })
            const parsedCursor = singleSearchParam(params, "cursor")
            const cursorNumber = parsedCursor === undefined ? undefined : Number(parsedCursor)
            const cursor =
              cursorNumber !== undefined && Number.isSafeInteger(cursorNumber) && cursorNumber >= -1
                ? cursorNumber
                : undefined

            const socket = yield* Effect.orDie(ctx.request.upgrade)
            // TODO: Integrate graceful-shutdown socket tracking before clients migrate to this route.
            const outbox = yield* Queue.unbounded<Outbound>()
            yield* holdLocation(outbox)
            const attachment = yield* pty
              .attach(ctx.params.ptyID, {
                cursor,
                onData: (chunk) => Queue.offerUnsafe(outbox, chunk),
                onEnd: () => Queue.offerUnsafe(outbox, new Socket.CloseEvent(1000)),
              })
              .pipe(
                Effect.catchTags({
                  "Pty.NotFoundError": () =>
                    Effect.sync(() => {
                      Queue.offerUnsafe(outbox, new Socket.CloseEvent(4404, "session not found"))
                    }),
                  "Pty.ExitedError": () =>
                    Effect.sync(() => {
                      Queue.offerUnsafe(outbox, new Socket.CloseEvent(4404, "session exited"))
                    }),
                }),
              )
            if (attachment) {
              for (const chunk of PtyProtocol.chunks(attachment.replay)) Queue.offerUnsafe(outbox, chunk)
              Queue.offerUnsafe(outbox, PtyProtocol.metaFrame(attachment.cursor))
              attachment.activate()
            }

            const revoked = yield* Deferred.make<void>()
            if (streamTracker && trackedPrincipal !== undefined) {
              yield* streamTracker.track(trackedPrincipal, {
                close: () => {
                  Deferred.doneUnsafe(revoked, Exit.void)
                },
              })
              const rejected = yield* validateTicketPrincipal(trackedPrincipal, {
                auth,
                devices,
                policyDenied,
                devicesEnabled: enabled,
              })
              if (rejected !== undefined) Deferred.doneUnsafe(revoked, Exit.void)
            }
            yield* runPtySocket({
              socket,
              outbox,
              revoked,
              onMessage: (message) =>
                Effect.sync(() => {
                  if (!attachment) return
                  const decoded = PtyProtocol.decodeInput(message)
                  if (decoded !== undefined) attachment.write(decoded)
                }),
              detach: () => attachment?.detach(),
            })
            return HttpServerResponse.empty()
          }).pipe(Effect.scoped, Effect.provide(locations.get(ref)), locationErrors)
        }),
      )
  }),
)
