import { ServerHandoff } from "@opencode/core/codemode/handoff-signal"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { PersistentPty } from "@opencode/core/persistent-pty"
import { Plugin } from "@opencode/core/plugin/service"
import { PtyTicket } from "@opencode/core/pty/ticket"
import { Session } from "@opencode/core/session"
import { ShellSelect } from "@opencode/core/shell/select"
import {
  ForbiddenError,
  InvalidRequestError,
  PtyNotFoundError,
  ServiceUnavailableError,
} from "@opencode/protocol/errors"
import {
  PTY_CONNECT_TICKET_QUERY,
  PTY_CONNECT_TOKEN_HEADER,
  PTY_CONNECT_TOKEN_HEADER_VALUE,
} from "@opencode/protocol/groups/persistent-pty"
import { Cause, Effect, Queue } from "effect"
import { HttpServerRequest, HttpServerResponse } from "effect/http"
import { HttpApiBuilder, HttpApiSchema } from "effect/http-api"
import { Socket } from "effect/socket"
import { Api } from "../api"
import { ServerAuth } from "../auth"
import { CorsConfig, isAllowedRequestOrigin } from "../cors"
import { requestRef } from "../location"
import { authorizedRequest, singleSearchParam } from "../middleware/authorization"
import { makeArtifact } from "./artifact"
import { makeBlob } from "./blob"
import { makeBrowserTunnel } from "./experimental/browser-tunnel"
import { makeAutomation } from "./automation"
import { makeEnvSecret } from "./env-secret"
import { makeJob } from "./job"
import { makeScratch } from "./location"
import { makeMachine, makeMachineLink } from "./machine"
import { makePersistentPtyHandoff } from "./persistent-pty-handoff"
import { makeMediaGet } from "./media"
import { makePush } from "./push"
import { makeSpace } from "./space"
import { type Outbound, runPtySocket } from "./pty-socket"

// PersistentPty is machine-wide, but the configured shell lives on a Location.
// Resolve it there and leave command undefined on failure so PersistentPty keeps its $SHELL fallback.
const configuredShell = (locations: LocationServiceMap.Interface, ref: Location.Ref) =>
  Plugin.awaitActivation.pipe(
    Effect.andThen(ShellSelect.Service.use((shell) => shell.resolve({ priority: "config" }))),
    Effect.provide(locations.get(ref)),
    Effect.catchCause((cause) =>
      Cause.hasInterrupts(cause)
        ? Effect.failCause(cause).pipe(Effect.orDie)
        : Effect.succeed(undefined),
    ),
  )

export const PersistentPtyHandler = HttpApiBuilder.group(Api, "server.experimental", (handlers) =>
  Effect.gen(function* () {
    const tickets = yield* PtyTicket.Service
    const cors = yield* CorsConfig
    const auth = yield* ServerAuth.Config
    const pty = yield* PersistentPty.Service
    const locations = yield* LocationServiceMap.Service
    const sessions = yield* Session.Service
    const signal = yield* ServerHandoff.Service
    const endpoint = yield* makePersistentPtyHandoff({ pty, handoff: signal })
    const artifact = yield* makeArtifact
    const job = yield* makeJob
    const scratch = yield* makeScratch
    const space = yield* makeSpace
    const mediaGet = yield* makeMediaGet
    const blob = yield* makeBlob
    const automation = yield* makeAutomation
    const machine = yield* makeMachine
    const machineLink = yield* makeMachineLink
    const browserTunnel = yield* makeBrowserTunnel
    const push = yield* makePush
    const envSecret = yield* makeEnvSecret

    return handlers
      .handleRaw("media.get", (ctx) => mediaGet(ctx.params.hash, ctx.request))
      .handle("blob.list", (ctx) => blob.list(ctx.query))
      .handleRaw("blob.create", (ctx) => blob.create(ctx.query, ctx.request))
      .handle("blob.get", (ctx) => blob.get(ctx.params.blobID))
      .handleRaw("blob.content", (ctx) => blob.content(ctx.params.blobID, ctx.request))
      .handle("blob.update", (ctx) => blob.update(ctx.params.blobID, ctx.payload))
      .handle("blob.remove", (ctx) => blob.remove(ctx.params.blobID))
      .handleRaw("browser.tunnel", (ctx) => browserTunnel(ctx.request))
      .handle("job.list", (ctx) => job.list(ctx.query))
      .handle("job.cancel", (ctx) => job.cancel(ctx.params.id, ctx.query))
      .handleRaw("machine.link", (ctx) => machineLink(ctx.request))
      .handle("machine.list", () => machine.list())
      .handle("machine.add", (ctx) => machine.add(ctx.payload))
      .handle("machine.remove", (ctx) => machine.remove(ctx.params.name))
      .handle("machine.update", (ctx) => machine.update(ctx.params.name, ctx.payload))
      .handle("machine.file.ticket", (ctx) => machine.fileTicket(ctx.query.path))
      .handleRaw("machine.file.read", (ctx) => machine.fileRead(ctx.query.path, ctx.request, ctx.query.ticket))
      .handle("machine.file.list", (ctx) => machine.fileList(ctx.query.path))
      .handle("push.get", () => push.get())
      .handle("push.device.register", (ctx) => push.register(ctx.params.deviceID, ctx.payload))
      .handle("push.device.remove", (ctx) => push.remove(ctx.params.deviceID))
      .handle("push.device.update", (ctx) => push.update(ctx.params.deviceID, ctx.payload))
      .handle("push.device.session.set", (ctx) =>
        push.setDeviceBell(ctx.params.deviceID, ctx.params.sessionID, ctx.payload),
      )
      .handle("push.device.session.remove", (ctx) => push.removeDeviceBell(ctx.params.deviceID, ctx.params.sessionID))
      .handle("push.session.set", (ctx) => push.setSessionBell(ctx.params.sessionID, ctx.payload))
      .handle("push.session.remove", (ctx) => push.removeSessionBell(ctx.params.sessionID))
      .handle("push.settings.set", (ctx) => push.setSettings(ctx.payload))
      .handle("location.scratch", (ctx) => scratch(ctx.request))
      .handle("space.write", (ctx) => space.write(ctx.payload.changes))
      .handle("space.sync", (ctx) => space.sync(ctx.payload.spaces))
      .handle("space.subscribe", (ctx) => space.subscribe(ctx.payload))
      .handle("space.unsubscribe", (ctx) => space.unsubscribe(ctx.payload))
      .handle("space.reset", () => space.reset())
      .handle("secret.list", (ctx) => envSecret.list(ctx.query, ctx.request))
      .handle("secret.set", (ctx) => envSecret.set(ctx.payload, ctx.request))
      .handle("secret.remove", (ctx) => envSecret.remove(ctx.query, ctx.request))
      .handle("artifacts.providers", (ctx) => artifact.providers(ctx.query, ctx.request))
      .handle("artifacts.list", (ctx) => artifact.list(ctx.query, ctx.request))
      .handle("artifacts.create", (ctx) => artifact.create(ctx.query, ctx.payload, ctx.request))
      .handle("artifacts.get", (ctx) => artifact.get(ctx.params.artifactID, ctx.query, ctx.request))
      .handle("artifacts.update", (ctx) => artifact.update(ctx.params.artifactID, ctx.query, ctx.payload, ctx.request))
      .handle("artifacts.delete", (ctx) => artifact.remove(ctx.params.artifactID, ctx.query, ctx.request))
      .handleRaw("artifacts.view", (ctx) => artifact.view(ctx.params.artifactID, ctx.query, ctx.request))
      .handle("automation.create", (ctx) => automation.create(ctx.payload))
      .handle("automation.update", (ctx) => automation.update(ctx.params.automationID, ctx.payload))
      .handle("automation.list", (ctx) => automation.list(ctx.query))
      .handle("automation.get", (ctx) => automation.get(ctx.params.automationID))
      .handle("automation.pause", (ctx) => automation.pause(ctx.params.automationID))
      .handle("automation.resume", (ctx) => automation.resume(ctx.params.automationID))
      .handle("automation.run", (ctx) => automation.run(ctx.params.automationID))
      .handle("automation.delete", (ctx) => automation.remove(ctx.params.automationID))
      .handle(
        "persistentPty.read",
        Effect.fnUntraced(function* (ctx) {
          return { data: yield* pty.read(ctx.params.sessionID, ctx.query.lines).pipe(mapUnavailable) }
        }),
      )
      .handle(
        "persistentPty.list",
        Effect.fnUntraced(function* (ctx) {
          return { data: yield* pty.list(ctx.params.sessionID).pipe(mapUnavailable) }
        }),
      )
      .handle(
        "persistentPty.create",
        Effect.fnUntraced(function* (ctx) {
          const session = yield* sessions
            .get(ctx.params.sessionID)
            .pipe(Effect.catchTag("Session.NotFoundError", () => Effect.succeed(undefined)))
          return {
            data: yield* pty
              .create(ctx.params.sessionID, {
                command:
                  ctx.payload.command ??
                  (yield* configuredShell(locations, session?.location ?? requestRef(ctx.request))),
                args: ctx.payload.args,
                cwd: ctx.payload.cwd,
                title: ctx.payload.title,
                env: ctx.payload.env,
                cols: ctx.payload.size?.cols,
                rows: ctx.payload.size?.rows,
              })
              .pipe(
                Effect.catchTags({
                  "PersistentPty.InvalidCwdError": (error) =>
                    new InvalidRequestError({ message: error.message, kind: "invalid_cwd", field: "cwd" }),
                  "PersistentPty.UnavailableError": unavailable,
                }),
              ),
          }
        }),
      )
      .handle(
        "persistentPty.shutdown",
        Effect.fnUntraced(function* () {
          yield* endpoint.shutdown
          yield* pty.shutdown().pipe(mapUnavailable)
          return HttpApiSchema.NoContent.make()
        }),
      )
      .handle(
        "persistentPty.handoff",
        Effect.fnUntraced(function* () {
          return yield* endpoint.handoff.pipe(mapUnavailable)
        }),
      )
      .handle(
        "persistentPty.get",
        Effect.fnUntraced(function* (ctx) {
          return { data: yield* pty.get(ctx.params.ptyID).pipe(mapTerminalError) }
        }),
      )
      .handle(
        "persistentPty.update",
        Effect.fnUntraced(function* (ctx) {
          if (ctx.payload.size)
            yield* pty
              .resize(ctx.params.ptyID, ctx.payload.size.cols, ctx.payload.size.rows, ctx.payload.attachmentID)
              .pipe(mapTerminalError)
          if (ctx.payload.title === undefined) return { data: yield* pty.get(ctx.params.ptyID).pipe(mapTerminalError) }
          return { data: yield* pty.rename(ctx.params.ptyID, ctx.payload.title).pipe(mapTerminalError) }
        }),
      )
      .handle(
        "persistentPty.snapshot",
        Effect.fnUntraced(function* (ctx) {
          return { data: yield* pty.snapshot(ctx.params.ptyID).pipe(mapTerminalError) }
        }),
      )
      .handle(
        "persistentPty.remove",
        Effect.fnUntraced(function* (ctx) {
          yield* pty.remove(ctx.params.ptyID).pipe(mapTerminalError)
          return HttpApiSchema.NoContent.make()
        }),
      )
      .handle(
        "persistentPty.connectToken",
        Effect.fnUntraced(function* (ctx) {
          const request = yield* HttpServerRequest.HttpServerRequest
          if (
            request.headers[PTY_CONNECT_TOKEN_HEADER] !== PTY_CONNECT_TOKEN_HEADER_VALUE ||
            !isAllowedRequestOrigin(request.headers.origin, request.headers.host, cors)
          )
            return yield* new ForbiddenError({ message: "Invalid persistent PTY connect token request" })
          yield* pty.get(ctx.params.ptyID).pipe(mapTerminalError)
          return { data: yield* tickets.issue({ ptyID: ctx.params.ptyID }) }
        }),
      )
      .handleRaw(
        "persistentPty.connect",
        Effect.fn("PersistentPtyHandler.connect")(function* (ctx) {
          if (!isAllowedRequestOrigin(ctx.request.headers.origin, ctx.request.headers.host, cors))
            return HttpServerResponse.empty({ status: 403 })

          const params = yield* HttpServerRequest.ParsedSearchParams
          const ticket = singleSearchParam(params, PTY_CONNECT_TICKET_QUERY)
          if (ticket !== undefined && !(yield* tickets.consume({ ticket, ptyID: ctx.params.ptyID })))
            return HttpServerResponse.empty({ status: 403 })
          if (ticket === undefined && ServerAuth.required(auth) && !(yield* authorizedRequest(ctx.request, auth)))
            return HttpServerResponse.empty({ status: 401 })

          const cursor = Number(singleSearchParam(params, "cursor") ?? "0")
          const role = singleSearchParam(params, "role") === "observer" ? "observer" : "controller"
          const framedInput = singleSearchParam(params, "input_protocol") === "1"
          const attachmentID = singleSearchParam(params, "attachment_id") ?? crypto.randomUUID()
          const takeover = singleSearchParam(params, "takeover") === "true"
          if (!Number.isSafeInteger(cursor) || cursor < 0) return HttpServerResponse.empty({ status: 400 })

          const socket = yield* Effect.orDie(ctx.request.upgrade)
          const outbox = yield* Queue.unbounded<Outbound>()
          let attachment: PersistentPty.Attachment | undefined
          // Bun's native ws upgrade must start before asynchronous daemon I/O.
          const onOpen = Effect.gen(function* () {
            attachment = yield* pty
              .attach(ctx.params.ptyID, {
                cursor,
                attachmentID,
                role,
                takeover,
                onEvent: (event) => {
                  if (event.type === "output") Queue.offerUnsafe(outbox, event.data)
                  if (event.type === "resized")
                    Queue.offerUnsafe(
                      outbox,
                      JSON.stringify({ ...event, checkpoint: Buffer.from(event.checkpoint).toString("base64") }),
                    )
                  if (event.type !== "output" && event.type !== "resized")
                    Queue.offerUnsafe(outbox, JSON.stringify(event))
                },
                onEnd: () => Queue.offerUnsafe(outbox, new Socket.CloseEvent(1000)),
              })
              .pipe(
                Effect.catchTags({
                  "PersistentPty.NotFoundError": () => Effect.succeed(undefined),
                  "PersistentPty.UnavailableError": () => Effect.succeed(undefined),
                }),
              )
            if (!attachment) {
              Queue.offerUnsafe(outbox, new Socket.CloseEvent(4404, "terminal unavailable"))
              return
            }

            Queue.offerUnsafe(
              outbox,
              JSON.stringify({
                type: "attached",
                attachmentID,
                inputProtocol: framedInput ? 1 : 0,
                info: attachment.info,
                role: attachment.role,
                generation: attachment.generation,
                replay: {
                  requestedOffset: attachment.replay.requestedOffset,
                  availableOffset: attachment.replay.availableOffset,
                  endOffset: attachment.replay.endOffset,
                  truncated: attachment.replay.truncated,
                },
              }),
            )
            if (attachment.replay.data.length > 0) Queue.offerUnsafe(outbox, attachment.replay.data)
            Queue.offerUnsafe(
              outbox,
              JSON.stringify({ type: "replay_complete", endOffset: attachment.replay.endOffset }),
            )
            attachment.activate()
          })

          yield* runPtySocket({
            socket,
            outbox,
            onOpen,
            onMessage: (message) => {
              if (!attachment) return Effect.void
              const data = typeof message === "string" ? Buffer.from(message) : message
              if (!framedInput)
                return pty
                  .input(ctx.params.ptyID, attachmentID, attachment.info.size.cols, attachment.info.size.rows, data)
                  .pipe(Effect.ignore)
              if (data.byteLength < 5) return Effect.void
              const view = new DataView(data.buffer, data.byteOffset, data.byteLength)
              const type = data[0]
              const cols = view.getUint16(1)
              const rows = view.getUint16(3)
              if ((type !== 0 && type !== 1) || cols === 0 || rows === 0) return Effect.void
              if (type === 0) return pty.control(ctx.params.ptyID, attachmentID, cols, rows).pipe(Effect.ignore)
              return pty.input(ctx.params.ptyID, attachmentID, cols, rows, data.subarray(5)).pipe(Effect.ignore)
            },
            detach: () => attachment?.detach(),
            // Clients ignore text messages they do not know, so this only keeps a proxy from dropping an idle terminal.
            keepalive: { frame: JSON.stringify({ type: "keepalive" }), interval: "20 seconds" },
          })
          return HttpServerResponse.empty()
        }),
      )
  }),
)

const mapUnavailable = <A>(effect: Effect.Effect<A, PersistentPty.UnavailableError>) =>
  effect.pipe(Effect.catchTag("PersistentPty.UnavailableError", unavailable))

const mapTerminalError = <A>(effect: Effect.Effect<A, PersistentPty.NotFoundError | PersistentPty.UnavailableError>) =>
  effect.pipe(
    Effect.catchTags({
      "PersistentPty.NotFoundError": notFound,
      "PersistentPty.UnavailableError": unavailable,
    }),
  )

const notFound = (error: PersistentPty.NotFoundError) =>
  new PtyNotFoundError({ ptyID: error.ptyID, message: `PTY session not found: ${error.ptyID}` })

const unavailable = (error: PersistentPty.UnavailableError) =>
  new ServiceUnavailableError({ message: error.message, service: "opencode-pty" })
