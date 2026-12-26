import { NodeHttpServerRequest } from "@effect/platform-node"
import { type WebSocket, WebSocketServer } from "@effect/platform-node-shared/NodeWS"
import { App } from "@opencode/core/app"
import { Config } from "@opencode/core/config"
import { Environment } from "@opencode/core/environment/index"
import { EnvironmentPath } from "@opencode/core/environment/path"
import { Environments } from "@opencode/core/environments"
import { Flag } from "@opencode/core/flag"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { describeRefusal, NotSent } from "@opencode/core/machine/driver"
import { Frames } from "@opencode/core/machine/frames"
import { Identity } from "@opencode/core/machine/identity"
import { Iroh } from "@opencode/core/machine/iroh"
import { ConfigFlag } from "@opencode/schema/config/flag"
import { Join } from "@opencode/core/machine/join"
import { Link } from "@opencode/core/machine/link"
import { Machines } from "@opencode/core/machine/machines"
import { AbsolutePath } from "@opencode/core/schema"
import { Workspace } from "@opencode/core/workspace"
import { WorkspaceDriver } from "@opencode/core/workspace/driver"
import {
  ConflictError,
  FileNotFoundError,
  ForbiddenError,
  InvalidRequestError,
  MachineNotFoundError,
  ServiceUnavailableError,
  UnauthorizedError,
} from "@opencode/protocol/errors"
import {
  isWebSocketUpgrade,
  MACHINE_FILE_READ_PATH,
  MACHINE_FILE_TICKET_QUERY,
} from "@opencode/protocol/groups/machine"
import type { Machine } from "@opencode/schema/machine"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { Clock, Context, Effect, Latch, Layer, Option, Schedule, Schema, Scope, Semaphore, Stream } from "effect"
import { HttpMiddleware, type HttpServerRequest, HttpServerResponse } from "effect/http"
import { HttpApiSchema } from "effect/http-api"
import { Socket } from "effect/socket"
import { IncomingMessage } from "node:http"
import { ServerAuth } from "../auth"
import { authorizedRequest } from "../middleware/authorization"
import { ContentHeaders } from "../content-headers"
import { serveFile } from "./fs"

/** Handshakes in progress across the server: what strangers can hold open at once, each for at most ten seconds. */
export const MAX_HANDSHAKES = 32
/** Noise's largest message, so nothing longer is ever a frame. */
export const MAX_FRAME = Frames.MAX_FRAME
/** Noise's authentication tag, which every frame ends with, so nothing shorter is ever a frame. */
export const MIN_FRAME = Frames.MIN_FRAME
/**
 * The most that may wait unread. The link holds at most the one message it is reassembling, so a message's worth
 * waiting behind that means the socket is not holding the peer back, and the carrier ends rather than keep it.
 */
const MAX_WAITING = Frames.MAX_MESSAGE
/** How long a send waits on a peer that takes none of what the socket already holds. */
const STALL = "60 seconds"
/** How often a served link is pinged. A peer not heard from since the last ping is gone, so within two of these. */
const PING = "30 seconds"
/** How long a machine that got past the handshake has to answer the home's close before its connection is dropped. */
const CLOSING = "5 seconds"
/** How long a stopping server gives every link at once to answer the close, so no peer can keep it from stopping. */
const STOPPING = "1 second"
/** How long a file read lost with its machine's link is asked again, every half second, before its response ends. */
const RESUME = Schedule.max([Schedule.spaced("500 millis"), Schedule.during("15 seconds")])
/**
 * The most bytes one file read has in flight on workerd, whose link drops once 8 MiB waits unread
 * (`WorkerClient`'s `MAX_WEBSOCKET_WAITING`). workerd names itself in `navigator.userAgent`; Node and Bun have no cap.
 */
const READ_IN_FLIGHT = globalThis.navigator?.userAgent === "Cloudflare-Workers" ? 4 * 1024 * 1024 : undefined
/**
 * Policy violation, the code RFC 6455 gives for hiding the reason. Every close the home makes carries it and no
 * reason: a refused handshake, a bad frame, a removed machine and a shutdown look the same.
 */
export const CLOSE = 1008

/**
 * Only for tests, as `Link.Fixed` is: called with the endpoint's `ws` server when it is made, so a test can count its
 * clients and watch a socket from the home's side. Production never sets it.
 */
export const Watch = Context.Reference<(sockets: WebSocketServer) => void>("@opencode/MachineLink/Watch", {
  defaultValue: () => () => {},
})

/** Whether a flag is on in the server's base configuration. */
const flagEnabled = (key: ConfigFlag.Key) =>
  Effect.gen(function* () {
    const global = yield* Global.Service
    const locations = yield* LocationServiceMap.Service
    return Flag.enabled(key).pipe(
      Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(global.config) }))),
      Effect.orElseSucceed(() => false),
    )
  })

const baseConfigMachinesEnabled = flagEnabled("machines")

const baseConfigMachineRelays = Effect.gen(function* () {
  const global = yield* Global.Service
  const locations = yield* LocationServiceMap.Service
  return Config.Service.use((config) =>
    Effect.map(
      config.entries(),
      (entries) =>
        entries.findLast(
          (entry): entry is Extract<typeof entry, { readonly type: "document" }> =>
            entry.type === "document" && entry.info.experimental?.machine_relays !== undefined,
        )?.info.experimental?.machine_relays,
    ),
  ).pipe(
    Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(global.config) }))),
    Effect.tapError((error) =>
      Effect.logWarning("Failed to read experimental.machine_relays config; using default relays", error),
    ),
    Effect.orElseSucceed(() => undefined),
  )
})

/**
 * Server-level machine flag provider. Defaults to reading the flags from the server's base configuration Location;
 * workerd replaces it with `MachinesFlag.inline` so waking a Durable Object with hibernated machine sockets never
 * boots a Location or arms `LocationActivity`'s sweep timer.
 */
export namespace MachinesFlag {
  export interface Interface {
    readonly enabled: Effect.Effect<boolean>
    readonly relay: Effect.Effect<boolean>
    readonly relays?: Effect.Effect<ReadonlyArray<string> | false | undefined>
  }

  export class Service extends Context.Service<Service, Interface>()("@opencode/MachineLink/MachinesFlag") {}

  export const node = makeGlobalNode({
    service: Service,
    layer: Layer.effect(
      Service,
      Effect.all([baseConfigMachinesEnabled, baseConfigMachineRelays, flagEnabled("machines_relay")]).pipe(
        Effect.map(([enabled, relays, relay]) => Service.of({ enabled, relays, relay })),
      ),
    ),
    deps: [Global.node, LocationServiceMap.node],
  })

  export const inline = (content?: string) =>
    makeGlobalNode({
      service: Service,
      layer: Layer.effect(
        Service,
        Effect.gen(function* () {
          const app = yield* App.Service
          const document = content !== undefined ? Config.parseInline(content) : Option.none()
          const entries = Option.isSome(document) ? [document.value] : []
          const relays = Option.isSome(document) ? document.value.info.experimental?.machine_relays : undefined
          return Service.of({
            enabled: Effect.map(
              Flag.Overrides,
              (overrides) => Flag.resolve({ entries, channel: app.channel, overrides }).machines.enabled,
            ),
            relay: Effect.map(
              Flag.Overrides,
              (overrides) => Flag.resolve({ entries, channel: app.channel, overrides }).machines_relay.enabled,
            ),
            relays: Effect.succeed(relays),
          })
        }),
      ),
      deps: [App.node],
    })
}

/** Whether the `machines` flag is on in the server's base configuration, where the video routes read theirs. */
export const machinesEnabled = Effect.gen(function* () {
  const flag = Option.getOrUndefined(yield* Effect.serviceOption(MachinesFlag.Service))
  if (flag) return flag.enabled
  return yield* baseConfigMachinesEnabled
})

/** Whether Iroh machine links may fall back to public relays. */
export const machinesRelayEnabled = Effect.gen(function* () {
  const flag = Option.getOrUndefined(yield* Effect.serviceOption(MachinesFlag.Service))
  if (flag) return flag.relay
  return yield* flagEnabled("machines_relay")
})

const machineRelays = Effect.gen(function* () {
  const flag = Option.getOrUndefined(yield* Effect.serviceOption(MachinesFlag.Service))
  if (flag?.relays) return flag.relays
  return yield* baseConfigMachineRelays
})

/** Sends the close and drops the connection at once, without the time a machine has to answer it. */
const drop = (socket: WebSocket) => {
  socket.close(CLOSE)
  socket.terminate()
}

/**
 * Upgrades a request the HTTP server took off its parser, on the endpoint's own `ws` server, and gives its `ws` socket
 * for the scope. Closing the scope sends the close and waits until the connection is gone, dropping it if the peer has
 * not answered within `CLOSING`: the HTTP response the route returns afterwards must find nothing to be written to.
 */
export const upgrade = (sockets: WebSocketServer, request: IncomingMessage) =>
  Effect.acquireRelease(
    Effect.callback<WebSocket, Link.Closed>((resume) => {
      // `ws` answers a handshake it refuses itself and never calls back: the connection closing is all there is.
      const refused = () => resume(Effect.fail(new Link.Closed()))
      if (request.socket.destroyed) return refused()
      request.socket.once("close", refused)
      // No head: the bytes that arrived with the request are not kept for a route, and a WebSocket client sends none
      // until it has read the 101. One that did would lose them, and the link's handshake would run out of time.
      sockets.handleUpgrade(request, request.socket, Buffer.alloc(0), (socket) => {
        request.socket.off("close", refused)
        // The reader stops reading on the bytes that wait, and frames of none would wait without end. This hears a
        // message before the reader does and drops the connection on one too short to be a frame, so the reader is
        // handed that one and nothing after it.
        socket.on("message", (data) => {
          if ([data].flat().reduce((bytes, part) => bytes + part.byteLength, 0) < MIN_FRAME) drop(socket)
        })
        resume(Effect.succeed(socket))
      })
    }),
    (socket) =>
      Effect.gen(function* () {
        const gone = Effect.callback<void>((resume) => {
          if (socket.readyState === socket.CLOSED) return resume(Effect.void)
          socket.once("close", () => resume(Effect.void))
        })
        socket.close(CLOSE)
        if (Option.isNone(yield* Effect.timeoutOption(gone, CLOSING))) socket.terminate()
      }),
  )

/** What the carrier and the keepalive use of a `ws` socket. */
export interface Transport {
  readonly bufferedAmount: number
  /** Whether reading is stopped because enough already waits unread. Nothing the peer sends is seen meanwhile. */
  readonly isPaused: boolean
  /** Calls back once the socket has taken the message, or cannot. */
  send(message: Uint8Array, taken: () => void): void
  ping(): void
  on(event: "pong" | "ping" | "message", listener: () => void): unknown
  off(event: "pong" | "ping" | "message", listener: () => void): unknown
  /** Drops the connection at once, sending nothing more. */
  terminate(): void
}

/**
 * A `ws` socket as the link's carrier, read through Effect's reader. A text message ends it like a closed socket, before
 * anything is decrypted: the caller closes the socket. Inbound memory is bounded by the socket: `ws` refuses a message
 * over `MAX_FRAME` before buffering it, `upgrade` drops the connection on one under `MIN_FRAME`, and the reader stops
 * reading once 64 KiB waits, so what is held is that and what one read of the connection brings, and a read that still
 * brings more than `MAX_WAITING` ends the carrier. `send` returns once the socket has taken the message, so the link's
 * one writer never has more than a frame waiting behind a slow peer, and it drops a socket that takes nothing at all
 * for `STALL`.
 */
export const carrier = (reader: Socket.Reader, transport: Transport): Link.Carrier => {
  const waiting: Array<Uint8Array | string> = []
  return {
    describe: () => ({ type: "websocket" }),
    send: (message) =>
      Effect.gen(function* () {
        const taken = Latch.makeUnsafe()
        transport.send(message, () => taken.openUnsafe())
        while (true) {
          const held = transport.bufferedAmount
          if (Option.isSome(yield* Effect.timeoutOption(taken.await, STALL))) return
          // A close frame would wait behind what the peer is not reading. The reader sees this as the socket closing.
          if (transport.bufferedAmount >= held) return transport.terminate()
        }
      }),
    receive: Effect.gen(function* () {
      if (waiting.length === 0) {
        const read = yield* reader.pull
        if (read.reduce((bytes, message) => bytes + message.length, 0) > MAX_WAITING) return yield* new Link.Closed()
        waiting.push(...read)
      }
      const message = waiting.shift()
      if (message === undefined || typeof message === "string") return yield* new Link.Closed()
      return message
    }).pipe(Effect.mapError(() => new Link.Closed())),
  }
}

/**
 * The idle limit of a served link: pings the peer every `PING` and drops the connection once a whole interval passes
 * with nothing from it. Its answer counts, and so does anything else it sent. While reading is paused none of that can
 * be seen, so an interval is held against the peer only if reading was paused at neither end of it. That covers a
 * pause in between as well: reading pauses on a message, and a message is the peer heard.
 */
export const keepalive = (transport: Transport) =>
  Effect.gen(function* () {
    const interval = { heard: true, paused: false }
    const heard = () => {
      interval.heard = true
    }
    const events = ["pong", "ping", "message"] as const
    events.forEach((event) => transport.on(event, heard))
    yield* Effect.addFinalizer(() => Effect.sync(() => events.forEach((event) => transport.off(event, heard))))
    while (interval.heard || interval.paused || transport.isPaused) {
      interval.heard = false
      interval.paused = transport.isPaused
      transport.ping()
      yield* Effect.sleep(PING)
    }
    transport.terminate()
  }).pipe(Effect.scoped)

/**
 * `machine.link` in the `server.experimental` group: the WebSocket where a machine's link lands. Anyone who can reach
 * the server can open it, and only the link's handshake gets past it. One scope per connection holds the socket and the
 * link's fibers, and closing it is the only way a connection ends, whatever ended it. The first request shaped like a
 * link upgrade reads the flag from the server's base configuration, which loads that configuration once even when the
 * flag is off; only a GET WebSocket upgrade to exactly this path does.
 */
export const makeMachineLink = Effect.gen(function* () {
  const enabled = yield* machinesEnabled
  const services = yield* Effect.context<Machines.Service | Identity.Service>()
  const handshakes = Semaphore.makeUnsafe(MAX_HANDSHAKES)
  const scope = yield* Effect.scope
  const watch = yield* Watch
  // The endpoint's own `ws` server. The socket Effect makes of an upgraded request cannot say what waits unsent, ping
  // or drop the connection, and the server behind it takes messages of 100 MiB. This one refuses a message over
  // `MAX_FRAME` before it is buffered, which `ws` closes with 1009.
  //
  // It is made for the first request that gets past every check below, as Effect's HTTP server makes its own, and not
  // with the routes: those are also built where there is no Node, whose `ws` has no server, and no request there
  // gets that far.
  //
  // The routes' scope closes as the server begins to stop, and stopping waits on no peer: every link is sent the close,
  // `ws` refuses any upgrade from here on, and what is still connected after `STOPPING` is dropped. Left open, one
  // link would hold the server for the twenty seconds it gives open connections.
  const server = yield* Effect.cached(
    Effect.acquireRelease(
      Effect.sync(() => {
        const sockets = new WebSocketServer({ noServer: true, maxPayload: MAX_FRAME })
        watch(sockets)
        return sockets
      }),
      (sockets) =>
        Effect.gen(function* () {
          sockets.clients.forEach((socket) => socket.close(CLOSE))
          const empty = Effect.callback<void>((resume) => sockets.close(() => resume(Effect.void)))
          if (Option.isNone(yield* Effect.timeoutOption(empty, STOPPING)))
            sockets.clients.forEach((socket) => socket.terminate())
        }),
    ).pipe(Scope.provide(scope)),
  )
  return Effect.fn("MachineLink.serve")(function* (request: HttpServerRequest.HttpServerRequest) {
    const incoming = NodeHttpServerRequest.toIncomingMessage(request)
    // Without the flag, or for anything but the upgrade, this is the answer an unknown route gets. HTTP/2 has no
    // upgrade, and `request.upgrade` fails unless the server took the request off its HTTP parser to be upgraded; the
    // socket Effect would make of it is not used.
    if (
      !(incoming instanceof IncomingMessage) ||
      !isWebSocketUpgrade(request) ||
      Option.isNone(yield* Effect.option(request.upgrade)) ||
      !(yield* enabled)
    )
      return HttpServerResponse.empty({ status: 404 })
    return yield* Effect.gen(function* () {
      // A place is taken before the upgrade and held until the handshake has ended, so no more strangers than there
      // are places are ever WebSockets. With none free the request is answered as HTTP, as `ws` answers an upgrade
      // once the server is stopping.
      const sockets = yield* server
      const admitted = yield* handshakes.withPermitsIfAvailable(1)(
        Effect.gen(function* () {
          const transport = yield* upgrade(sockets, incoming)
          // The request ended as a WebSocket: the HTTP server would otherwise log every link the home closes as aborted.
          yield* HttpMiddleware.withLoggerDisabled(Effect.void)
          const socket = yield* Socket.fromWebSocket(Effect.succeed(transport))
          const state = { helloRefused: false }
          const link = yield* Link.serve(
            carrier(yield* socket.reader, transport),
            {},
            {
              helloRefused: () => {
                state.helloRefused = true
              },
            },
          ).pipe(
            // A stranger gives up its place with its connection: the time to answer a close is for machines, and for a
            // paired worker reading `hello-refused`.
            Effect.onError(() => (state.helloRefused ? Effect.void : Effect.sync(() => drop(transport)))),
          )
          return { transport, link }
        }),
      )
      if (Option.isNone(admitted)) return HttpServerResponse.empty({ status: 503 })
      yield* Effect.forkScoped(keepalive(admitted.value.transport))
      const machines = yield* Machines.Service
      yield* machines.connect(admitted.value.link.machine, admitted.value.link.connection)
      return HttpServerResponse.empty()
    }).pipe(
      Effect.scoped,
      // A WebSocket handshake `ws` refused, a refused link and a machine removed since it: one quiet close.
      Effect.orElseSucceed(() => HttpServerResponse.empty()),
      Effect.provide(services),
    )
  })
})

/**
 * `machine.*` HTTP routes in the `server.experimental` group. Every route needs the `machines` flag.
 *
 * The home's Iroh endpoint is bound the first time it is needed and kept for the routes' scope: when a join string is
 * made, and at start when the flag is on and there are machines to come back. Until then the binding is not imported.
 * Without it, logged once, join strings carry only their URLs.
 */
export const makeMachine = Effect.gen(function* () {
  const enabled = yield* machinesEnabled
  const relay = yield* machinesRelayEnabled
  const relays = yield* machineRelays
  const machines = yield* Machines.Service
  const environments = yield* Environments.Service
  const auth = yield* ServerAuth.Config
  const requireEnabled = Effect.gen(function* () {
    if (yield* enabled) return
    return yield* new ForbiddenError({ message: "Machines are disabled; enable experimental.machines" })
  })
  const iroh = yield* Effect.cached(
    Effect.flatMap(relays, (configured) =>
      Effect.flatMap(relay, (relayOn) =>
        Iroh.listen(enabled, { relays: configured, relay: relayOn }).pipe(
          Effect.map((endpoint) => ({
            endpoint,
            relays: Array.isArray(configured) && configured.length > 0 ? configured : undefined,
          })),
        ),
      ),
    ).pipe(
      Effect.tapError((error) =>
        Effect.logWarning("Machines connect over WebSockets only: Iroh is unavailable", error),
      ),
      Effect.option,
      Scope.provide(yield* Effect.scope),
      Effect.provide(yield* Effect.context<Machines.Service | Identity.Service>()),
    ),
  )
  // Check known machines before forking so a freshly started empty server never races with later adds and boots Iroh.
  if ((yield* machines.list()).length > 0) {
    yield* Effect.forkScoped(
      Effect.gen(function* () {
        const on = yield* enabled
        if (on) yield* iroh
      }),
    )
  }

  const offline = (machine: string, error?: NotSent) =>
    new ServiceUnavailableError({
      message:
        error?.offline._tag === "Refused"
          ? `machine ${machine} is offline: ${describeRefusal(error.offline.reason)}`
          : `machine ${machine} is offline`,
      service: machine,
    })

  // A workspace whose provider could not wake it, or is no longer registered.
  const unavailable = (workspace: string, cause?: unknown) =>
    new ServiceUnavailableError({
      message: `workspace ${workspace} is unavailable${cause instanceof Error && cause.message ? `: ${cause.message}` : ""}`,
      service: workspace,
    })

  // A machine or workspace path's environment and the path as written there, before anything is asked of it.
  const parse = Effect.fnUntraced(function* (text: string) {
    yield* requireEnabled
    const parsed = EnvironmentPath.parse(text)
    if (
      !parsed ||
      !(Workspace.isID(parsed.environment) || Schema.is(Machines.Name)(parsed.environment)) ||
      text.includes("\u0000")
    )
      return yield* new InvalidRequestError({
        message: `Not a machine path: ${JSON.stringify(text)}. Write <machine>:/… or <machine>:~/…`,
        field: "path",
      })
    return { machine: parsed.environment, written: parsed.path }
  })

  // A paired machine, ready to take work.
  const machineEnvironment = Effect.fnUntraced(function* (machine: Environment.ID) {
    yield* machines.ready(machine).pipe(
      Effect.catchTags({
        "Machines.NotFound": (error) => Effect.fail(new MachineNotFoundError({ machine, message: error.message })),
        "Machine.NotSent": (error) => Effect.fail(offline(machine, error)),
      }),
    )
    return yield* machines
      .get(machine)
      .pipe(
        Effect.catchTag("Machines.NotFound", (error) =>
          Effect.fail(new MachineNotFoundError({ machine, message: error.message })),
        ),
      )
  })

  // A workspace that exists, without waking it: its first file call does.
  const workspaceEnvironment = (workspace: Environment.ID) =>
    environments
      .lookup(workspace)
      .pipe(Effect.mapError((error) => new MachineNotFoundError({ machine: workspace, message: error.message })))

  // A machine or workspace path's environment and its absolute path there, by that environment's own rules (see
  // FileAccess.place).
  const locate = Effect.fnUntraced(function* (text: string) {
    const parsed = yield* parse(text)
    const workspace = Workspace.isID(parsed.machine)
    const environment = workspace
      ? yield* workspaceEnvironment(parsed.machine)
      : yield* machineEnvironment(parsed.machine)
    const absolute = yield* EnvironmentPath.resolvePrefixed({
      machine: parsed.machine,
      written: parsed.written,
      text,
      rules: environment.path,
      home: environment.home?.pipe(
        Effect.mapError((cause) => (workspace ? unavailable(parsed.machine, cause) : offline(parsed.machine))),
      ),
      rejectWindowsShare: true,
    }).pipe(
      Effect.catchTags({
        "Machine.WindowsShareNotAllowed": (error) =>
          Effect.fail(new InvalidRequestError({ message: error.message, field: "path" })),
        "Machine.NotAbsolute": (error) =>
          Effect.fail(new InvalidRequestError({ message: error.message, field: "path" })),
      }),
    )
    return { machine: parsed.machine, environment, absolute }
  })

  const fileErrors = <A>(
    effect: Effect.Effect<A, Environment.NotFound | Environment.WrongKind | Environment.Failed>,
    machine: string,
    text: string,
    kind: string,
  ) =>
    effect.pipe(
      Effect.catchTags({
        "Environment.NotFound": () =>
          Effect.fail(new FileNotFoundError({ path: text, message: `${kind} not found: ${text}` })),
        "Environment.WrongKind": () =>
          Effect.fail(new FileNotFoundError({ path: text, message: `${kind} not found: ${text}` })),
        "Environment.Failed": (error) => {
          // A workspace is woken by its first file call, so its provider's failure to connect surfaces here.
          if (error.cause instanceof WorkspaceDriver.Error || error.cause instanceof WorkspaceDriver.ProviderNotFound)
            return Effect.fail(unavailable(machine, error.cause))
          if (error.cause instanceof Workspace.NotFound)
            return Effect.fail(new MachineNotFoundError({ machine, message: error.cause.message }))
          if (error.transient || error.cause instanceof NotSent)
            return Effect.fail(offline(machine, error.cause instanceof NotSent ? error.cause : undefined))
          // The machine answered and refused, such as a file it may not open or a listing too large to send.
          const reason = error.cause instanceof Error ? error.cause.message : String(error.cause)
          const message = `${machine} could not serve ${text}: ${reason}`
          return Effect.fail(
            /EACCES|EPERM|permission denied|access is denied/i.test(reason)
              ? new ForbiddenError({ message })
              : new ConflictError({ message, resource: text }),
          )
        },
      }),
    )

  return {
    fileTicket: Effect.fn("MachineHandler.fileTicket")(function* (text: string) {
      yield* parse(text)
      // Without a password the read takes no credentials, so the URL needs no ticket.
      const issued = ServerAuth.required(auth) ? ServerAuth.issueFileTicket(auth, text) : undefined
      if (!issued) return { data: { url: `${MACHINE_FILE_READ_PATH}?${new URLSearchParams({ path: text })}` } }
      const query = new URLSearchParams({ path: text, [MACHINE_FILE_TICKET_QUERY]: issued.ticket })
      return { data: { url: `${MACHINE_FILE_READ_PATH}?${query}`, expires: issued.expires } }
    }),
    fileRead: Effect.fn("MachineHandler.fileRead")(function* (
      text: string,
      request: HttpServerRequest.HttpServerRequest,
      ticket: string | undefined,
    ) {
      if (ServerAuth.required(auth)) {
        if (ticket && !ServerAuth.verifyFileTicket(ticket, text, auth))
          return yield* new UnauthorizedError({ message: "File ticket is invalid, expired or for another path" })
        if (!ticket && !(yield* authorizedRequest(request, auth)))
          return yield* new UnauthorizedError({ message: "Authentication required" })
      }
      const file = yield* locate(text)
      // A one-byte read follows symlinks, checks the kind, size and mtime, and opens the file, so a file the machine may
      // not open is refused before any header is sent. A zero-byte read skips opening it.
      const probe = yield* fileErrors(
        file.environment.files.read(file.absolute, { offset: 0, length: 1 }),
        file.machine,
        text,
        "File",
      )
      const name = file.environment.path.basename(file.absolute)
      const mime = FSUtil.mimeType(name)
      return serveFile(
        request,
        {
          mime,
          size: probe.info.size,
          mtime: probe.info.mtimeMs > 0 ? Option.some(new Date(probe.info.mtimeMs)) : Option.none(),
          // Headers are sent by then: a read lost with the link is asked again once the machine is back, for up to
          // RESUME, and a file that changed since the probe or a machine still gone ends the response short.
          stream: (options) =>
            Environment.readAhead(
              options,
              (offset, length) =>
                file.environment.files.read(file.absolute, { offset, length }).pipe(
                  Effect.retry({
                    while: (error) => error._tag === "Environment.Failed" && error.transient === true,
                    schedule: RESUME,
                  }),
                  Effect.flatMap((result) =>
                    result.info.size === probe.info.size && result.info.mtimeMs === probe.info.mtimeMs
                      ? Effect.succeed(result.bytes)
                      : Effect.die(new Error(`${text} changed while it was read`)),
                  ),
                ),
              READ_IN_FLIGHT,
            ).pipe(Stream.orDie),
        },
        ContentHeaders.download({ path: name, mime }),
      )
    }),
    fileList: Effect.fn("MachineHandler.fileList")(function* (text: string) {
      const file = yield* locate(text)
      const rules = file.environment.path
      const items = yield* fileErrors(
        file.environment.files.list(file.absolute).pipe(
          // file.read follows a symlink, so the list shows one as what it points to. A zero-byte read finds that in
          // one round trip; a dangling link, or one whose target the machine refuses, is left out.
          Effect.flatMap((items) =>
            Effect.forEach(
              items,
              (item) =>
                item.type !== "symlink"
                  ? Effect.succeed(item)
                  : file.environment.files.read(rules.join(file.absolute, item.name), { offset: 0, length: 0 }).pipe(
                      Effect.map((result) => ({ name: item.name, type: result.info.type })),
                      Effect.catchTag("Environment.WrongKind", (error) =>
                        Effect.succeed({ name: item.name, type: error.actual }),
                      ),
                      Effect.catchIf(
                        (error) =>
                          error._tag === "Environment.NotFound" || !(error.transient || error.cause instanceof NotSent),
                        () => Effect.succeed(undefined),
                      ),
                    ),
              { concurrency: 8 },
            ),
          ),
        ),
        file.machine,
        text,
        "Directory",
      )
      return {
        data: items
          .flatMap((item) =>
            item?.type === "file" || item?.type === "directory"
              ? [
                  {
                    path: EnvironmentPath.resource(file.machine, rules.join(file.absolute, item.name), rules),
                    type: item.type,
                  },
                ]
              : [],
          )
          .sort((a, b) => (a.type === b.type ? a.path.localeCompare(b.path) : a.type === "directory" ? -1 : 1)),
      }
    }),
    list: Effect.fn("MachineHandler.list")(function* () {
      yield* requireEnabled
      return { data: yield* machines.list() }
    }),
    add: Effect.fn("MachineHandler.add")(function* (payload: Machine.AddPayload) {
      yield* requireEnabled
      // Validate name and payload reach before `iroh` imports the native binding and binds a listener.
      if (!Schema.is(Machines.Name)(payload.name))
        return yield* new InvalidRequestError({
          message: new Machines.InvalidName({ name: payload.name }).message,
          kind: "invalid_name",
          field: "name",
        })
      const expires = (yield* Clock.currentTimeMillis) + Machines.INVITE_TTL
      const ensureJoinFits = (candidate: ReadonlyArray<Machine.InviteReach>) => {
        const length = Join.encodedLength(candidate, expires)
        if (length <= Join.MAX_LENGTH) return Effect.void
        return Effect.fail(
          new InvalidRequestError({
            message: new Machines.JoinTooLong({ length }).message,
            kind: "join_too_long",
            field: "reach",
          }),
        )
      }
      yield* ensureJoinFits(payload.reach)
      // Explicit URLs come first (direct LAN/tunnel/wss) with Iroh appended; roaming laptops don't hang on stale LAN
      // URLs because opencode-worker's dial() opens all candidates concurrently in FuturesUnordered.
      const bound = yield* iroh
      const reach = Option.isSome(bound)
        ? [...payload.reach, { type: "iroh" as const, ...(bound.value.relays ? { relays: bound.value.relays } : {}) }]
        : payload.reach
      if (reach !== payload.reach) yield* ensureJoinFits(reach)
      const id = yield* machines.add(payload.name).pipe(
        Effect.catchTag("Machines.AlreadyExists", (error) => Effect.succeed(error.machine)),
        Effect.catchTag("Machines.InvalidName", (error) =>
          Effect.fail(new InvalidRequestError({ message: error.message, kind: "invalid_name", field: "name" })),
        ),
      )
      const join = yield* machines.invite(id, { reach, replace: payload.replace }).pipe(
        Effect.catchTags({
          "Machines.AlreadyPaired": (error) =>
            Effect.fail(new ConflictError({ message: error.message, resource: error.machine })),
          "Machines.JoinTooLong": (error) =>
            Effect.fail(new InvalidRequestError({ message: error.message, kind: "join_too_long", field: "reach" })),
          "Machines.NotFound": (error) =>
            Effect.fail(new MachineNotFoundError({ machine: error.machine, message: error.message })),
          "Identity.InvalidKey": (error) => Effect.die(error),
        }),
      )
      const decoded = Option.getOrUndefined(Join.decode(join))
      if (!decoded) return yield* Effect.die(new Error("Server produced an unreadable join string"))
      return { data: { name: id, join, expires: decoded.expires, reach: decoded.reach } }
    }),
    remove: Effect.fn("MachineHandler.remove")(function* (name: string) {
      yield* requireEnabled
      if (!(yield* machines.remove(Environment.ID.make(name))))
        return yield* new MachineNotFoundError({ machine: name, message: `No machine named ${JSON.stringify(name)}.` })
      return HttpApiSchema.NoContent.make()
    }),
    update: Effect.fn("MachineHandler.update")(function* (name: string, payload: Machine.UpdatePayload) {
      yield* requireEnabled
      const result = yield* machines.update(Environment.ID.make(name), payload).pipe(
        Effect.catchTags({
          "Machines.NotFound": (error) =>
            Effect.fail(new MachineNotFoundError({ machine: error.machine, message: error.message })),
          "Machine.InvalidVersion": (error) =>
            Effect.fail(new InvalidRequestError({ message: error.message, kind: "invalid_version", field: "version" })),
          "Machine.NotSent": (error) =>
            Effect.fail(
              new ServiceUnavailableError({
                message:
                  error.offline._tag === "Refused"
                    ? `${name} is offline: ${describeRefusal(error.offline.reason)}`
                    : `${name} is offline; its worker updates once it reconnects and is asked again.`,
                service: name,
              }),
            ),
          "Machine.Unknown": () =>
            Effect.fail(
              new ServiceUnavailableError({
                message: `Lost connection to ${name}; the update may or may not have started.`,
                service: name,
              }),
            ),
          "Machine.UpdateTimeout": (error) =>
            Effect.fail(new ServiceUnavailableError({ message: error.message, service: name })),
          "Machine.UpdateFailed": (error) => Effect.fail(new ConflictError({ message: error.message, resource: name })),
        }),
      )
      return { data: { machine: name, ...result } }
    }),
  }
})
