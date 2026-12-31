export * as ServerProcess from "./process"

import { NodeHttpServer } from "@effect/platform-node"
import { NodeHttpCompression, NodeStream } from "@effect/platform-node-shared"
import { BrowserTunnelGateway } from "@opencode/core/experimental/browser-tunnel/index"
import { Bus } from "@opencode/core/bus"
import { SessionRestart } from "@opencode/core/session/execution/restart"
import { Automation } from "@opencode/core/automation"
import { SessionSearchBuild } from "@opencode/core/session/search-build"
import { InstallationEvent } from "@opencode/schema/installation-event"
import { hasPtyConnectTicketURL } from "@opencode/protocol/groups/pty"
import { hasPersistentPtyConnectTicketURL } from "@opencode/protocol/groups/persistent-pty"
import { hasBrowserTunnelUpgrade } from "@opencode/protocol/groups/experimental/browser-tunnel"
import { hasMcpClientTicketURL } from "@opencode/protocol/groups/mcp"
import { hasMachineFileTicketURL, isMachineLinkUpgrade } from "@opencode/protocol/groups/machine"
import { isPairingConnectURL } from "@opencode/protocol/groups/server"
import { Global } from "@opencode/util/global"
import { Cause, Context, Effect, Exit, Latch, Layer, Option, Ref, Scope } from "effect"
import { HttpBody, HttpMiddleware, HttpRouter, HttpServerRequest, HttpServerResponse, UrlParams } from "effect/http"
import { NetAddress } from "effect/net"
import { createServer } from "node:http"
import { ServerAuth } from "./auth"
import { isAllowedCorsOrigin } from "./cors"
import { machinesEnabled } from "./handlers/machine"
import { authorizedRequest, unauthorizedResponse } from "./middleware/authorization"
import { etagMiddleware } from "./middleware/etag"
import { hasPairingCode, REDACTED_URL_PARAMS, redactPairingCode, withoutParentSpan } from "./request-tracing"
import { RemoteAccess } from "./remote-access"
import { RequestSite } from "./request-site"
import { createRoutes } from "./routes"
import { ServerInfo } from "./server-info"
import { Status } from "./service-status"
import type { ServerOptions } from "./options"

export interface Lifecycle<E = never, R = never> {
  readonly onListen: (
    address: NetAddress.SocketAddress,
    shutdown: Effect.Effect<void>,
  ) => Effect.Effect<Effect.Effect<void>, E, R>
}

type App = Effect.Effect<
  HttpServerResponse.HttpServerResponse,
  unknown,
  HttpServerRequest.HttpServerRequest | Scope.Scope
>

export type Transform = (app: App) => App

const errorResponseLogger = HttpMiddleware.make((app) => {
  const errorsOnly = Effect.tap(app, (response) =>
    response.status < 400 ? HttpMiddleware.withLoggerDisabled(Effect.void) : Effect.void,
  )
  return HttpServerRequest.HttpServerRequest.use((request) => {
    const url = redactPairingCode(request.url)
    if (url === request.url) return HttpMiddleware.logger(errorsOnly)
    // The logger records the URL of the request in context: give it the redacted one, and the app the original.
    return HttpMiddleware.logger(Effect.provideService(errorsOnly, HttpServerRequest.HttpServerRequest, request)).pipe(
      Effect.provideService(HttpServerRequest.HttpServerRequest, request.modify({ url })),
    )
  })
})

// Extends Effect's default compressible set with application/x-tar so plugin GUI bundles compress over the wire.
const COMPRESSIBLE_TYPES = new Set([
  "application/json",
  "application/javascript",
  "application/xml",
  "image/svg+xml",
  "application/wasm",
  "application/x-tar",
])

function isCompressible(contentType: string) {
  const semi = contentType.indexOf(";")
  const media = (semi === -1 ? contentType : contentType.slice(0, semi)).trim().toLowerCase()
  return media.startsWith("text/") || COMPRESSIBLE_TYPES.has(media) || media.endsWith("+json") || media.endsWith("+xml")
}

const acceptEncodingMember = /^([a-z0-9!#$%&'*+.^_`|~-]+)(?:;q=(0(?:\.[0-9]{0,3})?|1(?:\.0{0,3})?))?$/

function acceptsExplicitGzip(header: string | undefined) {
  if (header === undefined) return false
  let quality: number | undefined
  for (const part of header.split(",")) {
    const member = part.trim().toLowerCase().replace(/[ \t]*;[ \t]*/g, ";")
    if (member === "") continue
    const match = acceptEncodingMember.exec(member)
    if (match === null) return false
    if (match[1] === "gzip") quality = match[2] === undefined ? 1 : Number(match[2])
  }
  return quality !== undefined && quality > 0
}

function varyWithAcceptEncoding(vary: string | undefined) {
  if (vary === undefined) return "Accept-Encoding"
  const members = vary.split(",").map((member) => member.trim().toLowerCase())
  return members.includes("*") || members.includes("accept-encoding") ? vary : `${vary}, Accept-Encoding`
}

function isEventStream(contentType: string | undefined) {
  if (contentType === undefined) return false
  const semi = contentType.indexOf(";")
  return (semi === -1 ? contentType : contentType.slice(0, semi)).trim().toLowerCase() === "text/event-stream"
}

// `/api/event` sets `Cache-Control: no-transform` so proxies do not buffer it, which also causes
// `HttpMiddleware.compression()` to skip it. Compress explicitly with gzip + `Z_SYNC_FLUSH` (only
// when the client explicitly accepts `gzip`, never `*` or `br` alone) while preserving `no-transform`.
const compressEventStream = HttpMiddleware.make((app) =>
  Effect.gen(function* () {
    const request = yield* HttpServerRequest.HttpServerRequest
    const response = yield* app
    if (request.method !== "GET" || rawRequestURL(request.url)?.pathname !== "/api/event") return response
    const body = response.body
    if (response.status !== 200 || body._tag !== "Stream") return response
    if (response.headers["content-encoding"] !== undefined) return response
    const contentType = response.headers["content-type"] ?? body.contentType
    if (!isEventStream(contentType)) return response
    const vary = varyWithAcceptEncoding(response.headers["vary"])
    if (!acceptsExplicitGzip(request.headers["accept-encoding"])) {
      return HttpServerResponse.setHeader(response, "vary", vary)
    }
    const compressed = HttpBody.stream(
      NodeStream.pipeThroughDuplex(body.stream, {
        evaluate: () => NodeHttpCompression.compressTransform("gzip", { level: 6 }),
      }),
      contentType,
    )
    return HttpServerResponse.setHeaders(
      HttpServerResponse.removeHeader(HttpServerResponse.setBody(response, compressed), "content-length"),
      {
        "content-encoding": "gzip",
        vary,
      },
    )
  }),
)

export const start = Effect.fn("ServerProcess.start")(function* <E, R>(
  options: ServerOptions,
  lifecycle?: Lifecycle<E, R>,
  transform?: Transform,
  remoteURLs?: () => ReadonlyArray<string>,
) {
  const password = options.password
  if (!password) return yield* Effect.fail(new Error("Missing server password"))
  const hostname = options.hostname ?? "127.0.0.1"
  const port = Option.fromNullishOr(options.port)
  const shutdown = yield* Latch.make()
  const status = yield* Status.make()
  const bound = yield* listen({ hostname, port })
  const localURLs = () => {
    const address = bound.server.address()
    if (address === null || typeof address === "string") return []
    const host = address.family === "IPv6" ? `[${address.address}]` : address.address
    return ServerInfo.connectionURLs(`http://${host}:${address.port}`, hostname)
  }
  const urls = () => [...localURLs(), ...(remoteURLs?.() ?? [])]
  const application = yield* Ref.make(Option.none<App>())
  // Off until the routes are up, which is when the flag can be read.
  const machinesFlag = yield* Ref.make(Effect.succeed(false))
  const app = dispatch(
    password,
    status,
    application,
    machinesFlag,
    options.app?.version ?? "unknown",
    urls,
    Global.Path.tmp,
  )
  // Request fibers may continue inbound trace context, but must not inherit the server startup parent.
  yield* bound.http
    .serve(
      (transform ? transform(app) : app).pipe(
        RequestSite.middleware(options),
        compressEventStream,
        etagMiddleware,
        HttpMiddleware.compression({ compressible: isCompressible }),
        HttpMiddleware.cors({
          allowedOrigins: (origin) => isAllowedCorsOrigin(origin, options),
          exposedHeaders: ["etag", "vary"],
          maxAge: 86_400,
        }),
      ),
      errorResponseLogger,
    )
    .pipe(
      Effect.provide(NodeHttpServer.layerHttpServices),
      Effect.provideService(UrlParams.CurrentRedactedNames, REDACTED_URL_PARAMS),
      Effect.provideService(HttpMiddleware.TracerDisabledWhen, (request) => hasPairingCode(request.url)),
      withoutParentSpan,
    )
  if (lifecycle)
    yield* lifecycle.onListen(bound.http.address, shutdown.open.pipe(Effect.asVoid)).pipe(
      Effect.flatMap((cleanup) =>
        Effect.addFinalizer(() => Scope.close(bound.scope, Exit.void).pipe(Effect.andThen(cleanup))),
      ),
      Effect.uninterruptible,
    )

  const parentScope = yield* Scope.Scope
  const applicationScope = yield* Scope.fork(parentScope)
  yield* Effect.addFinalizer(() =>
    status.beginStopping.pipe(
      Effect.andThen(Ref.set(application, Option.none())),
      Effect.andThen(Effect.sync(() => bound.server.closeAllConnections())),
    ),
  )

  // Built without the startup span: route handlers and background fibers capture this context, and would
  // otherwise nest every request and session turn for the life of the process under one trace.
  const boot = Effect.gen(function* () {
    const context = yield* Layer.buildWithScope(
      createRoutes(
        {
          ...options,
          password,
        },
        urls,
      ).pipe(Layer.provideMerge(NodeHttpServer.layerHttpServices)),
      applicationScope,
    )
    if (lifecycle) {
      yield* installRestartContinuity(context).pipe(Effect.provideService(Scope.Scope, applicationScope))
    }
    // Automations run from any server process (`service`, `opencode serve`, or `--standalone`); the table holds all their state.
    yield* Effect.forkIn(Context.get(context, Automation.Service).run, applicationScope)
    // Likewise the one-time session search build, once a location has sqlite_fts on.
    yield* Effect.forkIn(Context.get(context, SessionSearchBuild.Service).run, applicationScope)
    const boundAddress = bound.server.address()
    if (boundAddress && typeof boundAddress !== "string") {
      const gateway = Context.get(context, BrowserTunnelGateway.Service)
      yield* gateway.addReservedLocalPort(boundAddress.port)
      yield* Scope.addFinalizer(applicationScope, gateway.removeReservedLocalPort(boundAddress.port))
    }
    yield* Ref.set(machinesFlag, yield* machinesEnabled.pipe(Effect.provide(context)))
    yield* Ref.set(application, Option.some(Context.get(context, HttpRouter.HttpRouter).asHttpEffect()))
    yield* status.ready
    const bus = Context.get(context, Bus.Service)
    return {
      address: bound.http.address,
      shutdown: shutdown.await,
      /** Why managed policy turns off remote access, if it does. */
      remoteAccessDenied: yield* RemoteAccess.make.pipe(Effect.provide(context)),
      updateAvailable: (version: string) =>
        bus.publish(InstallationEvent.UpdateAvailable, { version }).pipe(Effect.asVoid),
      updated: (version: string) => bus.publish(InstallationEvent.Updated, { version }).pipe(Effect.asVoid),
    }
  }).pipe(
    withoutParentSpan,
    Effect.catchCause((cause) => {
      if (!lifecycle || Cause.hasInterruptsOnly(cause)) return Effect.failCause(cause)
      return status.fail.pipe(
        Effect.andThen(
          Scope.close(applicationScope, Exit.failCause(cause)).pipe(
            Effect.catchCause((cleanupCause) =>
              Effect.logError("failed to clean up background service boot", { cause: cleanupCause }),
            ),
          ),
        ),
        Effect.andThen(Effect.logError("background service boot failed", { cause })),
        Effect.andThen(Effect.never),
      )
    }),
  )
  if (!lifecycle) return yield* boot
  return yield* Effect.raceFirst(boot, shutdown.await.pipe(Effect.andThen(Effect.interrupt)))
})

function listen(options: { readonly hostname: string; readonly port: Option.Option<number> }) {
  if (Option.isSome(options.port)) return bind(options.hostname, options.port.value)
  const next = (port: number): ReturnType<typeof bind> =>
    bind(options.hostname, port).pipe(
      Effect.catch((error) => (port < 65_535 && addressInUse(error) ? next(port + 1) : Effect.fail(error))),
    )
  return next(4096)
}

function bind(hostname: string, port: number) {
  return Effect.gen(function* () {
    const parentScope = yield* Scope.Scope
    const serverScope = yield* Scope.fork(parentScope)
    const server = createServer()
    // Both Bun and Node default to 5 s, causing TCP/TLS churn on relayed links; keep headersTimeout strictly higher.
    server.keepAliveTimeout = 60_000
    server.headersTimeout = 65_000
    return yield* Effect.gen(function* () {
      const http = yield* NodeHttpServer.make(() => server, { port, host: hostname })
      yield* Effect.addFinalizer(() => Effect.sync(() => server.closeAllConnections()))
      return { http, server, scope: serverScope }
    }).pipe(
      Effect.provideService(Scope.Scope, serverScope),
      Effect.onError((cause) => Scope.close(serverScope, Exit.failCause(cause))),
    )
  })
}

function addressInUse(error: unknown) {
  if (typeof error !== "object" || error === null || !("cause" in error)) return false
  const cause = error.cause
  return typeof cause === "object" && cause !== null && "code" in cause && cause.code === "EADDRINUSE"
}

function dispatch(
  password: string,
  status: Status.Interface,
  application: Ref.Ref<Option.Option<App>>,
  machinesFlag: Ref.Ref<Effect.Effect<boolean>>,
  version: string,
  urls: () => ReadonlyArray<string>,
  tmp: string,
): App {
  const auth = ServerAuth.Config.of({ password: Option.some(password), username: "opencode" })
  return Effect.gen(function* () {
    const request = yield* HttpServerRequest.HttpServerRequest
    const url = rawRequestURL(request.url)
    const state = yield* status.current
    const app = yield* Ref.get(application)
    const machines = yield* Ref.get(machinesFlag)
    const ready = state.type === "ready" && Option.isSome(app)
    if (request.method === "GET" && url?.pathname === "/api/info" && !ready) {
      if (!(yield* authorizedRequest(request, auth))) return unauthorizedResponse(request)
      return yield* infoResponse(status, version, urls, tmp)
    }
    const ticket =
      url !== undefined &&
      ((request.method === "GET" &&
        (hasPtyConnectTicketURL(url) ||
          hasPersistentPtyConnectTicketURL(url) ||
          hasMcpClientTicketURL(url))) ||
        ((request.method === "GET" || request.method === "HEAD") && hasMachineFileTicketURL(url)))
    if (
      !(url !== undefined && isPairingConnectURL(url)) &&
      (!ready ||
        (!ticket &&
          !hasBrowserTunnelUpgrade(request) &&
          // With machines off the link's path is an unknown route, and gets this 401 like one.
          !(isMachineLinkUpgrade(request) && (yield* machines)))) &&
      !(yield* authorizedRequest(request, auth))
    )
      return unauthorizedResponse(request)
    if (ready) return yield* app.value
    return unavailable(state)
  })
}

// Pre-router URL parsing must not normalize `..` or `//host`, nor allow `;` / `#` in the path portion before `?`,
// where FindMyWay splits query parameters differently from WHATWG URL.
function rawRequestURL(raw: string) {
  if (!raw.startsWith("/") || raw.startsWith("//")) return undefined
  const query = raw.indexOf("?")
  const pathname = query === -1 ? raw : raw.slice(0, query)
  if (/[;#\\]/.test(pathname) || pathname.split("/").some((segment) => /^(?:\.|%2e){1,2}$/i.test(segment)))
    return undefined
  return URL.parse(raw, "http://localhost") ?? undefined
}

const infoResponse = Effect.fnUntraced(function* (
  status: Status.Interface,
  version: string,
  urls: () => ReadonlyArray<string>,
  tmp: string,
) {
  const state = yield* status.current
  return HttpServerResponse.jsonUnsafe(
    { version, pid: process.pid, urls: urls(), paths: { tmp } },
    {
      status: state.type === "ready" ? 200 : state.type === "failed" ? 500 : 503,
      headers: state.type === "starting" || state.type === "stopping" ? { "retry-after": "1" } : undefined,
    },
  )
})

function unavailable(status: Status.State) {
  if (status.type === "failed")
    return HttpServerResponse.jsonUnsafe(
      {
        code: "service_failed",
        message: "The background service could not start.",
        action: "Run `opencode service restart` after checking the service logs.",
      },
      { status: 503 },
    )
  return HttpServerResponse.jsonUnsafe(
    { code: status.type === "stopping" ? "service_stopping" : "service_starting" },
    { status: 503, headers: { "retry-after": "1" } },
  )
}

/**
 * The managed server owns restart continuity: at boot it resumes Sessions whose execution claim was
 * never released. Claims are written when execution starts (see SessionExecution), so recovery covers
 * graceful restarts and unclean deaths alike — no shutdown hook participates.
 */
const installRestartContinuity = Effect.fnUntraced(function* (context: Context.Context<SessionRestart.Service>) {
  yield* Context.get(context, SessionRestart.Service).resumeSuspendedSessions.pipe(
    Effect.provideContext(context),
    withoutParentSpan,
    Effect.forkScoped,
  )
})
