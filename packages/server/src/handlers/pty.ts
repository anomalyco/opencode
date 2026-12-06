import { Pty } from "@opencode/core/pty"
import { PtyProtocol } from "@opencode/core/pty/protocol"
import { PtyTicket } from "@opencode/core/pty/ticket"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { Effect, Exit, Queue } from "effect"
import { HttpServerRequest, HttpServerResponse } from "effect/http"
import { HttpApiBuilder, HttpApiSchema } from "effect/http-api"
import { Socket } from "effect/socket"
import { Api } from "../api"
import { ServerAuth } from "../auth"
import { CorsConfig, isAllowedRequestOrigin } from "../cors"
import { authorizedRequest, singleSearchParam } from "../middleware/authorization"
import { ForbiddenError, PtyNotFoundError, ServiceUnavailableError } from "@opencode/protocol/errors"
import {
  PTY_CONNECT_TICKET_QUERY,
  PTY_CONNECT_TOKEN_HEADER,
  PTY_CONNECT_TOKEN_HEADER_VALUE,
} from "@opencode/protocol/groups/pty"
import { locationErrors, requestRef, response } from "../location"
import { holdLocation, type Outbound, runPtySocket } from "./pty-socket"

const MAX_OUTBOX_BYTES = 16 * 1024 * 1024
const MAX_OUTBOX_ITEMS = 65_536

const notFound = (ptyID: Pty.ID) => new PtyNotFoundError({ ptyID, message: `PTY session not found: ${ptyID}` })

const outboundBytes = (item: Outbound) =>
  typeof item === "string" ? item.length * 2 : item instanceof Uint8Array ? item.byteLength : 0

const makeBoundedOutbox = (socket: Socket.Socket, onOverflow: () => void) =>
  Effect.gen(function* () {
    // Reserve extra slots so terminal close frames (1000, 1012, 1013, 4404) enqueue without blocking.
    const queue = yield* Queue.bounded<Outbound>(MAX_OUTBOX_ITEMS + 4)
    let queuedBytes = 0
    let overflowed = false

    const offer = (item: Outbound) => {
      if (overflowed) return
      if (item instanceof Socket.CloseEvent) {
        Queue.offerUnsafe(queue, item)
        return
      }
      const bytes = outboundBytes(item)
      if (queuedBytes + bytes > MAX_OUTBOX_BYTES || Queue.sizeUnsafe(queue) >= MAX_OUTBOX_ITEMS) {
        overflowed = true
        let close: Socket.CloseEvent | undefined
        while (Queue.sizeUnsafe(queue) > 0) {
          const taken = Queue.takeUnsafe(queue)
          if (!taken || !Exit.isSuccess(taken)) break
          if (taken.value instanceof Socket.CloseEvent && !close) close = taken.value
        }
        queuedBytes = 0
        // 1013 (Try Again Later) lets stalled clients reconnect and replay from their cursor.
        Queue.offerUnsafe(queue, close ?? new Socket.CloseEvent(1013, "slow consumer"))
        onOverflow()
        return
      }
      if (Queue.offerUnsafe(queue, item)) queuedBytes += bytes
    }

    const trackedSocket = Socket.make({
      reader: socket.reader,
      writer: Effect.map(socket.writer, (writer) => ({
        write: (chunk) => {
          queuedBytes = Math.max(0, queuedBytes - outboundBytes(chunk))
          return writer.write(chunk)
        },
        writeAll: (chunks) => {
          for (const chunk of chunks) queuedBytes = Math.max(0, queuedBytes - outboundBytes(chunk))
          return writer.writeAll(chunks)
        },
      })),
    })

    return { queue, offer, socket: trackedSocket }
  })

export const PtyHandler = HttpApiBuilder.group(Api, "server.pty", (handlers) =>
  Effect.gen(function* () {
    const locations = yield* LocationServiceMap.Service
    const tickets = yield* PtyTicket.Service
    const cors = yield* CorsConfig
    const auth = yield* ServerAuth.Config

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
          return yield* response(
            tickets.issue({
              ptyID: ctx.params.ptyID,
              directory: location.directory,
              workspaceID: location.workspaceID,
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
          if (
            ticket !== undefined &&
            !(yield* tickets.consume({
              ticket,
              ptyID: ctx.params.ptyID,
              directory: ref.directory,
              workspaceID: ref.workspaceID,
            }))
          )
            return HttpServerResponse.empty({ status: 403 })
          if (ticket === undefined && ServerAuth.required(auth) && !(yield* authorizedRequest(ctx.request, auth)))
            return HttpServerResponse.empty({ status: 401 })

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
            let attachment: Pty.Attachment | undefined
            const outbox = yield* makeBoundedOutbox(socket, () => attachment?.detach())
            yield* holdLocation(outbox.queue)
            attachment = yield* pty
              .attach(ctx.params.ptyID, {
                cursor,
                onData: (chunk) => outbox.offer(chunk),
                onEnd: () => outbox.offer(new Socket.CloseEvent(1000)),
              })
              .pipe(
                Effect.catchTags({
                  "Pty.NotFoundError": () =>
                    Effect.sync(() => {
                      outbox.offer(new Socket.CloseEvent(4404, "session not found"))
                      return undefined
                    }),
                  "Pty.ExitedError": () =>
                    Effect.sync(() => {
                      outbox.offer(new Socket.CloseEvent(4404, "session exited"))
                      return undefined
                    }),
                }),
              )
            if (attachment) {
              for (const chunk of PtyProtocol.chunks(attachment.replay)) outbox.offer(chunk)
              outbox.offer(PtyProtocol.metaFrame(attachment.cursor))
              attachment.activate()
            }

            yield* runPtySocket({
              socket: outbox.socket,
              outbox: outbox.queue,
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
