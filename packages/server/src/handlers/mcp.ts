import { Devices } from "@opencode/core/device"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Mcp } from "@opencode/core/mcp/index"
import { PtyTicket } from "@opencode/core/pty/ticket"
import { McpTool } from "@opencode/core/tool/mcp"
import { ForbiddenError, McpServerNotFoundError } from "@opencode/protocol/errors"
import { PTY_CONNECT_TOKEN_HEADER, PTY_CONNECT_TOKEN_HEADER_VALUE } from "@opencode/protocol/groups/pty"
import { Deferred, Effect, Exit, Option, Queue } from "effect"
import { HttpServerResponse } from "effect/http"
import { HttpApiBuilder, HttpApiSchema } from "effect/http-api"
import { Socket } from "effect/socket"
import { Api } from "../api"
import { ServerAuth } from "../auth"
import { CorsConfig, isAllowedRequestOrigin } from "../cors"
import { resolvePrincipal, validateTicketPrincipal } from "../middleware/authorization"
import { RemoteAccess } from "../remote-access"
import { DeviceStreamTracker } from "../stream-tracker"
import { locationErrors, requestRef, response } from "../location"
import { devicesEnabled } from "./device"
import { holdLocation, type Outbound, runPtySocket } from "./pty-socket"
import { missingSession } from "./session-error"

const notFound = <A, R>(effect: Effect.Effect<A, Mcp.NotFoundError, R>) =>
  effect.pipe(Effect.mapError((error) => new McpServerNotFoundError({ server: error.server, message: error.message })))

const refused = (error: McpTool.AppRefusedError) => new ForbiddenError({ message: error.message })

export const McpHandler = HttpApiBuilder.group(Api, "server.mcp", (handlers) =>
  Effect.gen(function* () {
    const locations = yield* LocationServiceMap.Service
    const cors = yield* CorsConfig
    const tickets = yield* PtyTicket.Service
    const auth = yield* ServerAuth.Config
    const devices = Option.getOrUndefined(yield* Effect.serviceOption(Devices.Service))
    const streamTracker = Option.getOrUndefined(yield* Effect.serviceOption(DeviceStreamTracker.Service))
    const enabled = yield* devicesEnabled
    const policyDenied = yield* RemoteAccess.make

    return handlers
      .handle(
        "mcp.list",
        Effect.fnUntraced(function* () {
          const service = yield* Mcp.Service
          return yield* response(service.servers())
        }),
      )
      .handle(
        "mcp.add",
        Effect.fnUntraced(function* (ctx) {
          const service = yield* Mcp.Service
          yield* service.add(ctx.params.server, ctx.payload.config)
          return HttpApiSchema.NoContent.make()
        }),
      )
      .handle(
        "mcp.remove",
        Effect.fnUntraced(function* (ctx) {
          const service = yield* Mcp.Service
          yield* notFound(service.remove(ctx.params.server))
          return HttpApiSchema.NoContent.make()
        }),
      )
      .handle(
        "mcp.connect",
        Effect.fnUntraced(function* (ctx) {
          const service = yield* Mcp.Service
          yield* notFound(service.connect(ctx.params.server))
          return HttpApiSchema.NoContent.make()
        }),
      )
      .handle(
        "mcp.disconnect",
        Effect.fnUntraced(function* (ctx) {
          const service = yield* Mcp.Service
          yield* notFound(service.disconnect(ctx.params.server))
          return HttpApiSchema.NoContent.make()
        }),
      )
      .handle(
        "mcp.resource.catalog",
        Effect.fnUntraced(function* () {
          const service = yield* Mcp.Service
          return yield* response(service.resourceCatalog())
        }),
      )
      .handle(
        "mcp.app.resource",
        Effect.fnUntraced(function* (ctx) {
          const service = yield* McpTool.Service
          return yield* response(
            service
              .appResource({ sessionID: ctx.payload.sessionID, server: ctx.params.server, uri: ctx.payload.uri })
              .pipe(
                Effect.catchTags({
                  "McpTool.AppRefusedError": (error) => Effect.fail(refused(error)),
                  "Session.NotFoundError": (error) => Effect.fail(missingSession(error)),
                  "MCP.NotFoundError": (error) =>
                    Effect.fail(new McpServerNotFoundError({ server: error.server, message: error.message })),
                }),
              ),
          )
        }),
      )
      .handle(
        "mcp.app.call",
        Effect.fnUntraced(function* (ctx) {
          const service = yield* McpTool.Service
          return yield* response(
            service
              .appCall({
                sessionID: ctx.payload.sessionID,
                server: ctx.params.server,
                name: ctx.payload.name,
                args: ctx.payload.arguments ?? {},
              })
              .pipe(
                Effect.catchTags({
                  "McpTool.AppRefusedError": (error) => Effect.fail(refused(error)),
                  "Session.NotFoundError": (error) => Effect.fail(missingSession(error)),
                }),
              ),
          )
        }),
      )
      .handle(
        "mcp.clientToken",
        Effect.fnUntraced(function* (ctx) {
          // The custom header forces a CORS preflight, so cross-origin pages cannot mint tickets.
          if (
            ctx.headers[PTY_CONNECT_TOKEN_HEADER] !== PTY_CONNECT_TOKEN_HEADER_VALUE ||
            !isAllowedRequestOrigin(ctx.request.headers.origin, ctx.request.headers.host, cors)
          )
            return yield* new ForbiddenError({ message: "Invalid client MCP connect token request" })
          const location = yield* Location.Service
          const principal = ServerAuth.required(auth) ? yield* resolvePrincipal(ctx.request, auth, devices) : undefined
          return yield* response(
            tickets.issue({
              mcpClient: ctx.query.name,
              directory: location.directory,
              workspaceID: location.workspaceID,
              ...(principal ? { principalId: ServerAuth.principalId(principal) } : {}),
            }),
          )
        }),
      )
      .handleRaw(
        "mcp.client",
        Effect.fn("McpHandler.client")(function* (ctx) {
          if (!isAllowedRequestOrigin(ctx.request.headers.origin, ctx.request.headers.host, cors))
            return HttpServerResponse.empty({ status: 403 })

          const name = ctx.query.name
          const ref = LocationServiceMap.canonical(requestRef(ctx.request))
          let trackedPrincipal: string | undefined
          if (ctx.query.ticket) {
            const consumed = yield* tickets.consumePrincipal({
              ticket: ctx.query.ticket,
              mcpClient: name,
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
            const mcp = yield* Mcp.Service
            const { McpSocketClient } = yield* Effect.promise(() => import("@opencode/core/mcp/socket-client"))
            const socket = yield* Effect.orDie(ctx.request.upgrade)
            const outbox = yield* Queue.unbounded<Outbound>()
            yield* holdLocation(outbox)
            const state = { attached: false, disconnected: false }
            const transport = McpSocketClient.make({
              send: (text) => Queue.offerUnsafe(outbox, text),
              // A failed attach closes the transport before reporting the error; ignore that close so the
              // socket closes with 1011 below instead of a normal 1000.
              close: (code, reason) => {
                if (state.attached) Queue.offerUnsafe(outbox, new Socket.CloseEvent(code, reason))
              },
            })
            const decoder = new TextDecoder()
            // The attachment lives in this scope, so it ends with the socket.
            yield* mcp.attach(name, transport).pipe(
              Effect.tap(() =>
                Effect.sync(() => {
                  state.attached = true
                }),
              ),
              Effect.catch((error) =>
                state.disconnected
                  ? Effect.logInfo("client MCP disconnected during initialize", { name, error: error.message })
                  : Effect.logError("client MCP attach failed", { name, error: error.message }).pipe(
                      Effect.andThen(
                        Effect.sync(() => Queue.offerUnsafe(outbox, new Socket.CloseEvent(1011, "attach failed"))),
                      ),
                    ),
              ),
              Effect.forkScoped,
            )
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
              // Frames should be text, but binary frames are accepted and decoded as UTF-8.
              onMessage: (message) =>
                Effect.sync(() => transport.deliver(typeof message === "string" ? message : decoder.decode(message))),
              detach: () => {
                state.disconnected = true
                transport.ended()
              },
            })
            return HttpServerResponse.empty()
          }).pipe(Effect.scoped, Effect.provide(locations.get(ref)), locationErrors)
        }),
      )
  }),
)
