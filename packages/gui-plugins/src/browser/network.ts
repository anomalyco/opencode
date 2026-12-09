import { Duplex } from "node:stream"
import { net, session, type WebContents } from "electron"
import type { RpcClient } from "@opencode/client/effect/api"
import type { ServerEndpoint } from "@opencode/plugin/gui/main"
import type { Session } from "@opencode/schema/session"
import { Browser } from "@opencode/plugin-browser/rpc"
import { BrowserProxy } from "@opencode/plugin-browser/proxy"
import { BrowserTunnelHost, StreamMux } from "@opencode/plugin-browser/experimental/stream"
import { Effect, Predicate } from "effect"
import { Base64 } from "effect/encoding"
import {
  canGrantPrivateTarget,
  initialNetworkState,
  isStreamActive,
  networkModeLabel,
  transitionNetwork,
  type NetworkEffect,
  type NetworkEvent,
  type NetworkState,
} from "./network-machine"
import type { PageLogWrite } from "./page-log"
import { createTunnelLog } from "./tunnel-log"
import {
  classifyTicketFailure,
  openAuthenticatedWebSocket,
  PREWARM_WAIT_TIMEOUT_MS,
  TUNNEL_PROTOCOL_VERSION,
  TunnelUpgradeError,
  type TicketFailureInput,
} from "./tunnel-client"

export { resolveBrowserTunnelUrl, TunnelUpgradeError, type TunnelUpgradeFailureKind } from "./tunnel-client"

export type BrowserNetwork = {
  attach(contents: WebContents): () => void
  icon(url: string): Promise<{ mime: string; data: Buffer } | undefined>
  /** Activates negotiated tunnel mode once the server emits `attached`. */
  activate?(capabilities: readonly string[]): void
  /** Explicitly grants a private preview target for this attachment via trusted desktop RPC. */
  grantPrivateTarget?(url: string, extraPorts?: readonly number[]): Promise<void>
  /** Whether a prewarmed binary WebSocket stream currently owns this attachment's liveness. */
  streamActive?(): boolean
  /** Resolves once the liveness-owning binary WebSocket stream ends. */
  readonly streamEnded?: Promise<"closed" | "replaced">
}

export const createBrowserNetwork = Effect.fn("BrowserNetwork.create")(function* (input: {
  server: ServerEndpoint
  rpc: RpcClient<typeof Browser.Definition, unknown>
  attachment: { sessionID: Session.ID; connectionID: string }
  location: { directory: string; workspace?: string }
  partition: string
  log?: PageLogWrite
}) {
  const options = { location: input.location }
  const resetListeners = new Set<() => void>()
  const streamEnded = Promise.withResolvers<"closed" | "replaced">()
  const tunnelLog = input.log ? createTunnelLog(input.log, input.server.url) : undefined
  const prewarmAbort = new AbortController()
  let retryTimer: ReturnType<typeof setTimeout> | undefined
  let state: NetworkState = initialNetworkState()

  const notifyReset = () => {
    resetListeners.forEach((listener) => listener())
  }

  const clearRetryTimer = () => {
    if (!retryTimer) return

    clearTimeout(retryTimer)
    retryTimer = undefined
  }

  const dispatch = (event: NetworkEvent) => {
    const next = transitionNetwork(state, event)
    state = next.state
    next.effects.forEach(runEffect)
  }

  const runEffect = (effect: NetworkEffect) => {
    switch (effect.type) {
      case "prewarm": {
        void runPrewarmAttempt(effect.attempt)

        return
      }

      case "schedule-retry": {
        clearRetryTimer()
        retryTimer = setTimeout(() => {
          retryTimer = undefined
          dispatch({ type: "retry.due", attempt: effect.attempt })
        }, effect.delayMs)

        return
      }

      case "clear-retry": {
        clearRetryTimer()
        prewarmAbort.abort()

        return
      }

      case "resolve-ready": {
        effect.ready.resolve()

        return
      }

      case "reject-ready": {
        effect.ready.reject(effect.error)

        return
      }

      case "close-mux": {
        effect.mux.close(effect.code, effect.reason)

        return
      }

      case "reset-pools": {
        notifyReset()

        return
      }

      case "end-stream": {
        streamEnded.resolve(effect.outcome)

        return
      }

      case "log": {
        if (!tunnelLog) return

        if (effect.event === "prewarm.started" && effect.attempt !== undefined) {
          tunnelLog.prewarmStarted(effect.attempt)

          return
        }

        if (effect.event === "prewarm.succeeded" && effect.attempt !== undefined) {
          tunnelLog.prewarmSucceeded(effect.attempt)

          return
        }

        if (
          effect.event === "prewarm.retrying" &&
          effect.attempt !== undefined &&
          effect.delayMs !== undefined &&
          effect.error
        ) {
          tunnelLog.prewarmRetrying(effect.attempt, effect.delayMs, effect.error)

          return
        }

        if (effect.event === "prewarm.failed" && effect.attempt !== undefined && effect.error) {
          tunnelLog.prewarmFailed(effect.attempt, effect.error, effect.retryable ?? false)

          return
        }

        if (effect.event === "mux.closed" && effect.code !== undefined && effect.replaced !== undefined) {
          tunnelLog.muxClosed(effect.code, effect.replaced)
        }
      }
    }
  }

  const runPrewarmAttempt = async (attempt: number) => {
    try {
      const issued = await Effect.runPromise(
        input.rpc["tunnel.ticket"]({ ...input.attachment, protocol: TUNNEL_PROTOCOL_VERSION }, options).pipe(
          Effect.timeout(PREWARM_WAIT_TIMEOUT_MS),
        ),
        { signal: prewarmAbort.signal },
      ).catch((cause: TicketFailureInput) => {
        throw classifyTicketFailure(cause)
      })

      if (state.status !== "prewarming" || state.attempt !== attempt) return

      const socket = await openAuthenticatedWebSocket({
        server: input.server,
        location: input.location,
        attachment: input.attachment,
        ticket: issued.ticket,
        path: issued.path,
        protocol: issued.protocol,
        signal: prewarmAbort.signal,
      })

      if (state.status !== "prewarming" || state.attempt !== attempt) {
        socket.close(1000, "desktop detached")

        return
      }

      let mux: StreamMux.ClientMux

      try {
        mux = StreamMux.createClientMux(socket)
      } catch (error) {
        socket.close(1011, "mux init failed")

        throw error
      }

      dispatch({ type: "prewarm.succeeded", attempt, mux })
      void mux.closed.then((info) => {
        dispatch({ type: "mux.closed", code: info.code, replaced: info.replaced })
      })
    } catch (cause) {
      if (prewarmAbort.signal.aborted) return

      const error =
        cause instanceof TunnelUpgradeError
          ? cause
          : new TunnelUpgradeError("transport", cause instanceof Error ? cause.message : String(cause))

      dispatch({ type: "prewarm.failed", attempt, error })
    }
  }

  const legacyTransport: BrowserProxy.Transport = {
    open: (target, signal) =>
      Effect.runPromise(input.rpc["tunnel.open"]({ ...input.attachment, target }, options), { signal }),
    read: (tunnelID, signal) =>
      Effect.runPromise(input.rpc["tunnel.read"]({ ...input.attachment, tunnelID }, options), { signal }),
    write: (tunnelID, data, end, signal) => {
      const payload = { ...input.attachment, tunnelID, data: Base64.encode(data), end }

      return Effect.runPromise(input.rpc["tunnel.write"](payload, options), { signal })
    },
    close: (tunnelID) =>
      Effect.runPromise(
        input.rpc["tunnel.close"]({ ...input.attachment, tunnelID }, options).pipe(Effect.timeout("5 seconds")),
      ),
  }

  const streamTransport: BrowserProxy.StreamTransport = {
    async openStream(target, signal) {
      const readState = () => state
      const initial = readState()

      if (initial.status === "disposed") throw new Error("Browser attachment is closed.")

      if (initial.status === "pending" || initial.status === "prewarming" || initial.status === "retrying") {
        await waitWithAbort(initial.ready.promise, signal, PREWARM_WAIT_TIMEOUT_MS)
      }

      const after = readState()

      if (after.status === "disposed") throw new Error("Browser attachment is closed.")

      if (after.status === "stream") return after.mux.openStream(target, signal)

      if (after.status === "failed") throw after.error

      if (after.status === "legacy") return openLegacyDuplex(legacyTransport, target, signal)

      throw new Error("Browser tunnel did not become ready.")
    },
    onReset(listener) {
      resetListeners.add(listener)

      return () => {
        resetListeners.delete(listener)
      }
    },
  }

  const proxy = yield* Effect.acquireRelease(
    Effect.tryPromise(() =>
      BrowserProxy.make(streamTransport, {
        onRejected: (rejection) => {
          tunnelLog?.proxyRejected({
            method: rejection.method,
            host: rejection.host,
            port: rejection.port,
            mode: networkModeLabel(state),
            error: rejection.error,
          })
        },
      }),
    ),
    (value) =>
      Effect.sync(() => {
        tunnelLog?.flush()
        dispatch({ type: "disposed" })
      }).pipe(Effect.andThen(Effect.promise(() => value.close()))),
  )

  const partition = session.fromPartition(input.partition)
  yield* Effect.addFinalizer(() => Effect.promise(() => partition.closeAllConnections()))
  // This is the browser's private partition, not the app/API connection. Never
  // bypass localhost: it must resolve on the machine running the OC2 server.
  yield* Effect.tryPromise(() =>
    partition.setProxy({ mode: "fixed_servers", proxyRules: proxy.url, proxyBypassRules: "<-loopback>" }),
  )
  yield* Effect.tryPromise(() => partition.closeAllConnections())

  const network: BrowserNetwork = {
    activate(capabilities) {
      const advertised = capabilities.includes(BrowserTunnelHost.STREAM_CAPABILITY)
      const forcedLegacy = process.env.OPENCODE_BROWSER_TUNNEL_TRANSPORT?.trim().toLowerCase() === "legacy"
      dispatch({ type: "activated", advertised, forcedLegacy })
    },
    async grantPrivateTarget(url, extraPorts) {
      // Only send experimental private-target grants when this attachment advertised the stream tunnel experiment.
      if (!canGrantPrivateTarget(state)) return

      const parsed = URL.parse(url)

      if (!parsed || (parsed.protocol !== "http:" && parsed.protocol !== "https:")) return

      const host = parsed.hostname.replace(/^\[|\]$/g, "")

      if (!host) return

      const port = parsed.port ? Number(parsed.port) : parsed.protocol === "https:" ? 443 : 80

      if (!Number.isInteger(port) || port < 1 || port > 65_535) return

      const requestInput =
        extraPorts && extraPorts.length > 0
          ? { ...input.attachment, target: { host, port }, ports: [...extraPorts] }
          : { ...input.attachment, target: { host, port } }

      await Effect.runPromise(input.rpc["tunnel.grant"](requestInput, options).pipe(Effect.ignore))
    },
    streamActive: () => isStreamActive(state),
    streamEnded: streamEnded.promise,
    attach(contents: WebContents) {
      const login = (
        event: Electron.Event,
        _details: Electron.AuthenticationResponseDetails,
        auth: Electron.AuthInfo,
        callback: (username?: string, password?: string) => void,
      ) => {
        if (
          !auth.isProxy ||
          auth.scheme !== "basic" ||
          auth.host !== proxy.host ||
          auth.port !== proxy.port ||
          auth.realm !== "OpenCode Browser Proxy"
        )
          return
        event.preventDefault()
        callback(proxy.credentials.username, proxy.credentials.password)
      }

      contents.on("login", login)
      contents.setWebRTCIPHandlingPolicy("disable_non_proxied_udp")

      return () => void contents.off("login", login)
    },
    /** Fetches a page icon through the server's network, as the page loaded it. */
    icon: (url: string) =>
      fetchIcon(url, partition, (auth, callback) => {
        if (auth.isProxy && auth.host === proxy.host && auth.port === proxy.port)
          return callback(proxy.credentials.username, proxy.credentials.password)
        callback()
      }),
  }

  return network
})

async function waitWithAbort(promise: Promise<void>, signal: AbortSignal, timeoutMs: number) {
  if (signal.aborted) throw new Error("Browser tunnel open was cancelled.")

  let timer: ReturnType<typeof setTimeout> | undefined

  const gate = new Promise<never>((_resolve, reject) => {
    const onAbort = () => reject(new Error("Browser tunnel open was cancelled."))
    signal.addEventListener("abort", onAbort, { once: true })
    timer = setTimeout(() => {
      signal.removeEventListener("abort", onAbort)
      reject(new Error("Browser stream tunnel timed out while connecting."))
    }, timeoutMs)
  })

  try {
    await Promise.race([promise, gate])
  } finally {
    if (timer) clearTimeout(timer)
  }
}

async function openLegacyDuplex(
  transport: BrowserProxy.Transport,
  target: Browser.TunnelTarget,
  signal: AbortSignal,
): Promise<Duplex> {
  const id = await transport.open(target, signal)

  return new LegacyRpcDuplex(transport, id)
}

class LegacyRpcDuplex extends Duplex {
  readonly connecting = false
  private readonly abort = new AbortController()
  private reading = false
  private ended = false
  private idleTimer?: ReturnType<typeof setTimeout>

  constructor(
    private readonly transport: BrowserProxy.Transport,
    private readonly id: string,
  ) {
    super({ highWaterMark: Browser.TUNNEL_CHUNK_BYTES, allowHalfOpen: true })
    this.on("error", () => this.destroy())
  }

  override _read() {
    if (this.reading || this.ended || this.destroyed) return

    this.reading = true
    void this.transport.read(this.id, this.abort.signal).then(
      (result) => {
        this.reading = false

        if (this.destroyed) return

        if (result.eof) {
          this.ended = true
          this.push(null)

          return
        }

        if (this.push(result.data)) this._read()
      },
      (error: Error) => {
        this.reading = false
        this.destroy(error)
      },
    )
  }

  override _write(chunk: Buffer | string, encoding: BufferEncoding, callback: (error?: Error | null) => void) {
    const data = Predicate.isString(chunk) ? Buffer.from(chunk, encoding) : chunk
    void (async () => {
      for (let offset = 0; offset < data.byteLength; offset += Browser.TUNNEL_CHUNK_BYTES) {
        await this.transport.write(
          this.id,
          data.subarray(offset, offset + Browser.TUNNEL_CHUNK_BYTES),
          false,
          this.abort.signal,
        )
      }
    })().then(
      () => callback(),
      (error: Error) => callback(error),
    )
  }

  override _final(callback: (error?: Error | null) => void) {
    void this.transport.write(this.id, new Uint8Array(), true, this.abort.signal).then(
      () => callback(),
      (error: Error) => callback(error),
    )
  }

  override _destroy(error: Error | null, callback: (error?: Error | null) => void) {
    if (this.idleTimer) {
      clearTimeout(this.idleTimer)
      this.idleTimer = undefined
    }

    this.ended = true
    this.abort.abort()
    void this.transport
      .close(this.id)
      .catch(() => undefined)
      .then(() => callback(error))
  }

  setKeepAlive() {
    return this
  }

  setNoDelay() {
    return this
  }

  setTimeout(timeout: number, callback?: () => void) {
    if (this.idleTimer) {
      clearTimeout(this.idleTimer)
      this.idleTimer = undefined
    }

    if (timeout === 0) {
      if (callback) this.off("timeout", callback)

      return this
    }

    if (callback) this.once("timeout", callback)

    this.idleTimer = setTimeout(() => {
      this.idleTimer = undefined
      this.emit("timeout")
    }, timeout)
    this.idleTimer.unref?.()

    return this
  }

  ref() {
    return this
  }

  unref() {
    return this
  }
}

/**
 * The network of a server on this machine: the same one this desktop has, so pages load directly in the partition,
 * with the system's proxy settings, rather than through the server's tunnel.
 */
export function createDirectNetwork(partition: Electron.Session): BrowserNetwork {
  return {
    attach: () => () => undefined,
    icon: (url) => fetchIcon(url, partition, (_auth, callback) => callback()),
  }
}

/**
 * Resolves undefined for anything but a small image: a failure, a timeout, another content type, or more than
 * `MAX_ICON_BYTES`.
 */
function fetchIcon(
  url: string,
  partition: Electron.Session,
  login: (auth: Electron.AuthInfo, callback: (username?: string, password?: string) => void) => void,
) {
  return new Promise<{ mime: string; data: Buffer } | undefined>((resolve) => {
    // The page supplies this URL. The browser chrome must not turn an icon into a credentialed navigation.
    const request = net.request({
      url,
      session: partition,
      useSessionCookies: false,
      credentials: "omit",
      redirect: "follow",
    })

    const chunks: Buffer[] = []

    const finish = (value?: { mime: string; data: Buffer }) => {
      clearTimeout(timeout)
      resolve(value)
    }

    const fail = () => {
      request.abort()
      finish()
    }

    const timeout = setTimeout(fail, 5_000)

    request.on("login", login)
    request.on("response", (response) => {
      const header = response.headers["content-type"]
      const mime = (Array.isArray(header) ? header[0] : header)?.split(";")[0]?.trim().toLowerCase() ?? ""

      if (response.statusCode !== 200 || !mime.startsWith("image/")) return fail()

      response.on("data", (chunk) => {
        chunks.push(chunk)

        if (chunks.reduce((size, item) => size + item.length, 0) > MAX_ICON_BYTES) fail()
      })
      response.on("end", () => finish({ mime, data: Buffer.concat(chunks) }))
      response.on("error", fail)
    })
    request.on("error", fail)
    request.end()
  })
}

/** Icons larger than this are not worth reducing; sites list a favicon of a few kilobytes. */
const MAX_ICON_BYTES = 256 * 1024
