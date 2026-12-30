import { PersistentPty } from "@opencode/core/persistent-pty"
import { PtyTicket } from "@opencode/core/pty/ticket"
import { ProjectImport } from "@opencode/core/project-import"
import { WebServer } from "@opencode/core/web-server"
import { Flag } from "@opencode/core/flag"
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
import { Effect, Queue } from "effect"
import { HttpServerRequest, HttpServerResponse } from "effect/http"
import { HttpApiBuilder, HttpApiSchema } from "effect/http-api"
import { Socket } from "effect/socket"
import { Api } from "../api"
import { CorsConfig, isAllowedRequestOrigin } from "../cors"
import { makeArtifact } from "./artifact"
import { makeBlob } from "./blob"
import { makeBrowserTunnel } from "./experimental/browser-tunnel"
import { makeAutomation } from "./automation"
import { makeJob } from "./job"
import { makeMachine, makeMachineLink } from "./machine"
import { makeMediaGet } from "./media"
import { makePush } from "./push"
import { makeSpace } from "./space"
import { type Outbound, runPtySocket } from "./pty-socket"
import { response } from "../location"

export const PersistentPtyHandler = HttpApiBuilder.group(Api, "server.experimental", (handlers) =>
  Effect.gen(function* () {
    const tickets = yield* PtyTicket.Service
    const cors = yield* CorsConfig
    const pty = yield* PersistentPty.Service
    const artifact = yield* makeArtifact
    const job = yield* makeJob
    const space = yield* makeSpace
    const mediaGet = yield* makeMediaGet
    const blob = yield* makeBlob
    const automation = yield* makeAutomation
    const machine = yield* makeMachine
    const machineLink = yield* makeMachineLink
    const browserTunnel = yield* makeBrowserTunnel
    const push = yield* makePush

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
      .handle("job.cancel", (ctx) => job.cancel(ctx.params.id))
      .handleRaw("machine.link", (ctx) => machineLink(ctx.request))
      .handle("machine.list", () => machine.list())
      .handle("machine.add", (ctx) => machine.add(ctx.payload))
      .handle("machine.remove", (ctx) => machine.remove(ctx.params.name))
      .handle("push.get", () => push.get())
      .handle("push.device.register", (ctx) => push.register(ctx.params.deviceID, ctx.payload))
      .handle("push.device.remove", (ctx) => push.remove(ctx.params.deviceID))
      .handle("push.device.update", (ctx) => push.update(ctx.params.deviceID, ctx.payload))
      .handle("push.device.session.set", (ctx) => push.setDeviceBell(ctx.params.deviceID, ctx.params.sessionID, ctx.payload))
      .handle("push.device.session.remove", (ctx) => push.removeDeviceBell(ctx.params.deviceID, ctx.params.sessionID))
      .handle("push.session.set", (ctx) => push.setSessionBell(ctx.params.sessionID, ctx.payload))
      .handle("push.session.remove", (ctx) => push.removeSessionBell(ctx.params.sessionID))
      .handle("push.settings.set", (ctx) => push.setSettings(ctx.payload))
      .handle("space.write", (ctx) => space.write(ctx.payload.changes))
      .handle("space.sync", (ctx) => space.sync(ctx.payload.spaces))
      .handle("space.subscribe", (ctx) => space.subscribe(ctx.payload))
      .handle("space.unsubscribe", (ctx) => space.unsubscribe(ctx.payload))
      .handle("space.reset", () => space.reset())
      .handle("artifacts.providers", (ctx) => artifact.providers(ctx.query, ctx.request))
      .handle("artifacts.list", (ctx) => artifact.list(ctx.query, ctx.request))
      .handle("artifacts.create", (ctx) => artifact.create(ctx.query, ctx.payload, ctx.request))
      .handle("artifacts.get", (ctx) => artifact.get(ctx.params.artifactID, ctx.query, ctx.request))
      .handle("artifacts.update", (ctx) => artifact.update(ctx.params.artifactID, ctx.query, ctx.payload, ctx.request))
      .handle("artifacts.delete", (ctx) => artifact.remove(ctx.params.artifactID, ctx.query, ctx.request))
      .handleRaw("artifacts.view", (ctx) => artifact.view(ctx.params.artifactID, ctx.query, ctx.request))
      .handle("automation.create", (ctx) => automation.create(ctx.payload))
      .handle("automation.list", (ctx) => automation.list(ctx.query))
      .handle("automation.get", (ctx) => automation.get(ctx.params.automationID))
      .handle("automation.pause", (ctx) => automation.pause(ctx.params.automationID))
      .handle("automation.resume", (ctx) => automation.resume(ctx.params.automationID))
      .handle("automation.delete", (ctx) => automation.remove(ctx.params.automationID))
      .handle(
        "persistentPty.read",
        Effect.fn(function* (ctx) {
          return { data: yield* pty.read(ctx.params.sessionID, ctx.query.lines).pipe(mapUnavailable) }
        }),
      )
      .handle(
        "persistentPty.list",
        Effect.fn(function* (ctx) {
          return { data: yield* pty.list(ctx.params.sessionID).pipe(mapUnavailable) }
        }),
      )
      .handle(
        "persistentPty.create",
        Effect.fn(function* (ctx) {
          return {
            data: yield* pty
              .create(ctx.params.sessionID, {
                command: ctx.payload.command,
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
        Effect.fn(function* () {
          yield* pty.shutdown().pipe(mapUnavailable)
          return HttpApiSchema.NoContent.make()
        }),
      )
      .handle(
        "persistentPty.handoff",
        Effect.fn(function* () {
          return { handoff: yield* pty.handoff().pipe(mapUnavailable) }
        }),
      )
      .handle(
        "persistentPty.get",
        Effect.fn(function* (ctx) {
          return { data: yield* pty.get(ctx.params.ptyID).pipe(mapTerminalError) }
        }),
      )
      .handle(
        "persistentPty.update",
        Effect.fn(function* (ctx) {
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
        Effect.fn(function* (ctx) {
          return { data: yield* pty.snapshot(ctx.params.ptyID).pipe(mapTerminalError) }
        }),
      )
      .handle(
        "persistentPty.remove",
        Effect.fn(function* (ctx) {
          yield* pty.remove(ctx.params.ptyID).pipe(mapTerminalError)
          return HttpApiSchema.NoContent.make()
        }),
      )
      .handle(
        "persistentPty.connectToken",
        Effect.fn(function* (ctx) {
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
      .handle("webServer.detect", () =>
        Effect.gen(function* () {
          yield* requireWebServer()
          const webServer = yield* WebServer.Service
          return yield* response(
            webServer.detect().pipe(
              mapWebServerError,
              Effect.map((value) => value ?? null),
            ),
          )
        }),
      )
      .handle("webServer.list", () =>
        Effect.gen(function* () {
          yield* requireWebServer()
          const webServer = yield* WebServer.Service
          return yield* response(webServer.list().pipe(mapWebServerError))
        }),
      )
      .handle("webServer.start", (ctx) =>
        Effect.gen(function* () {
          yield* requireWebServer()
          const webServer = yield* WebServer.Service
          return yield* response(webServer.start(ctx.payload.script).pipe(mapWebServerError))
        }),
      )
      .handle("webServer.output", (ctx) =>
        Effect.gen(function* () {
          yield* requireWebServer()
          const webServer = yield* WebServer.Service
          return yield* response(webServer.output(ctx.params.id, ctx.query).pipe(mapWebServerError))
        }),
      )
      .handle("webServer.stop", (ctx) =>
        Effect.gen(function* () {
          yield* requireWebServer()
          const webServer = yield* WebServer.Service
          yield* webServer.stop(ctx.params.id).pipe(mapWebServerError)
          return HttpApiSchema.NoContent.make()
        }),
      )
      .handle("webServer.clone", (ctx) =>
        Effect.gen(function* () {
          yield* requireWebServer()
          const importer = yield* ProjectImport.Service
          return yield* importer.clone(ctx.payload.remote, ctx.payload.directory).pipe(mapWebServerError)
        }),
      )
      .handle("webServer.unzip", (ctx) =>
        Effect.gen(function* () {
          yield* requireWebServer()
          const importer = yield* ProjectImport.Service
          return yield* importer.unzip(ctx.payload, ctx.query.directory).pipe(mapWebServerError)
        }),
      )
      .handleRaw(
        "persistentPty.connect",
        Effect.fn("PersistentPtyHandler.connect")(function* (ctx) {
          if (!isAllowedRequestOrigin(ctx.request.headers.origin, ctx.request.headers.host, cors))
            return HttpServerResponse.empty({ status: 403 })

          const url = new URL(ctx.request.url, "http://localhost")
          const ticket = url.searchParams.get(PTY_CONNECT_TICKET_QUERY)
          if (ticket && !(yield* tickets.consume({ ticket, ptyID: ctx.params.ptyID })))
            return HttpServerResponse.empty({ status: 403 })

          const cursor = Number(url.searchParams.get("cursor") ?? "0")
          const role = url.searchParams.get("role") === "observer" ? "observer" : "controller"
          const framedInput = url.searchParams.get("input_protocol") === "1"
          const attachmentID = url.searchParams.get("attachment_id") ?? crypto.randomUUID()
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
                takeover: url.searchParams.get("takeover") === "true",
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
          })
          return HttpServerResponse.empty()
        }),
      )
  }),
)

const mapUnavailable = <A>(effect: Effect.Effect<A, PersistentPty.UnavailableError>) =>
  effect.pipe(Effect.catchTag("PersistentPty.UnavailableError", unavailable))

const requireWebServer = Effect.fn("WebServer.requireEnabled")(function* () {
  const flags = yield* Flag.Service
  if (!(yield* flags.enabled("web_server")))
    return yield* new InvalidRequestError({ message: "The web server feature is not enabled." })
})

const mapWebServerError = <A>(effect: Effect.Effect<A, WebServer.Error | ProjectImport.Error>) =>
  effect.pipe(Effect.mapError((error) => new InvalidRequestError({ message: error.message })))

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
