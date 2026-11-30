const WS_TRANSPORT_PATH = "api/ws"
const DEFAULT_PING_INTERVAL_MS = 30_000

export interface WebSocketFetchOptions {
  /** Base HTTP(S) URL of the OpenCode server, or a direct WS(S) URL to `/api/ws`. */
  readonly url: string
  /** Optional headers (e.g. `Authorization: Basic ...`) used to authenticate the WebSocket upgrade. */
  readonly headers?: RequestInit["headers"]
  /** Custom WebSocket constructor. Defaults to `globalThis.WebSocket`. */
  readonly WebSocket?: typeof globalThis.WebSocket
  /** Automatically reopen the socket on the next request after a disconnect. Defaults to `true`. */
  readonly reconnect?: boolean
  /** Keepalive ping interval in milliseconds while connected (`0` disables). Defaults to `30000`. */
  readonly pingIntervalMs?: number
}

export interface WebSocketFetch {
  readonly fetch: typeof globalThis.fetch
  readonly close: () => void
  readonly readyState: () => number
}

interface PendingRequest {
  readonly resolve: (response: Response) => void
  readonly reject: (reason: unknown) => void
  readonly cleanup: () => void
  stream?: ReadableStreamDefaultController<Uint8Array>
}

const encoder = new TextEncoder()
const decoder = new TextDecoder()

function isNullBodyStatus(status: number): boolean {
  return status === 101 || status === 204 || status === 205 || status === 304
}

function encodeBase64(bytes: Uint8Array): string {
  const chunkSize = 0x8000
  let binary = ""
  for (let i = 0; i < bytes.length; i += chunkSize) {
    binary += String.fromCharCode(...bytes.subarray(i, i + chunkSize))
  }
  return btoa(binary)
}

function decodeBase64(input: string): Uint8Array<ArrayBuffer> {
  const binary = atob(input)
  const bytes = new Uint8Array(binary.length)
  for (let i = 0; i < binary.length; i++) {
    bytes[i] = binary.charCodeAt(i)
  }
  return bytes
}

function deriveWebSocketUrl(rawUrl: string, headers?: RequestInit["headers"]): string {
  const url = new URL(rawUrl)
  if (url.protocol === "http:") url.protocol = "ws:"
  else if (url.protocol === "https:") url.protocol = "wss:"
  if (!url.pathname.endsWith("/api/ws")) {
    if (!url.pathname.endsWith("/")) url.pathname += "/"
    url.pathname += WS_TRANSPORT_PATH
  }
  if (headers && !url.searchParams.has("auth_token")) {
    const auth = new Headers(headers).get("authorization")
    const match = auth ? /^Basic\s+(.+)$/i.exec(auth) : null
    if (match) url.searchParams.set("auth_token", match[1])
  }
  return url.toString()
}

function abortError(): Error {
  const error = new Error("The operation was aborted")
  error.name = "AbortError"
  return error
}

async function serializeBody(
  body: RequestInit["body"] | undefined,
): Promise<{ readonly body: string; readonly bodyEncoding: "utf8" | "base64" } | undefined> {
  if (body === undefined || body === null) return undefined
  if (typeof body === "string") return { body, bodyEncoding: "utf8" }
  if (body instanceof URLSearchParams) return { body: body.toString(), bodyEncoding: "utf8" }
  if (body instanceof Uint8Array) return { body: encodeBase64(body), bodyEncoding: "base64" }
  if (body instanceof ArrayBuffer) return { body: encodeBase64(new Uint8Array(body)), bodyEncoding: "base64" }
  if (ArrayBuffer.isView(body)) {
    return {
      body: encodeBase64(new Uint8Array(body.buffer, body.byteOffset, body.byteLength)),
      bodyEncoding: "base64",
    }
  }
  if (typeof Blob !== "undefined" && body instanceof Blob) {
    return { body: encodeBase64(new Uint8Array(await body.arrayBuffer())), bodyEncoding: "base64" }
  }
  throw new TypeError("Unsupported request body type for WebSocket transport")
}

/**
 * Creates a Web-standard `fetch` function multiplexed over a single persistent WebSocket
 * connection to the OpenCode server's `/api/ws` endpoint.
 */
export function createWebSocketFetch(options: WebSocketFetchOptions): WebSocketFetch {
  const WebSocketCtor = options.WebSocket ?? globalThis.WebSocket
  const wsUrl = deriveWebSocketUrl(options.url, options.headers)
  const reconnect = options.reconnect ?? true
  const pingIntervalMs = options.pingIntervalMs ?? DEFAULT_PING_INTERVAL_MS

  let socket: WebSocket | undefined
  let manuallyClosed = false
  let nextId = 1
  let pingTimer: ReturnType<typeof setInterval> | undefined
  const pending = new Map<string, PendingRequest>()
  const queue: Array<string> = []

  const stopPing = () => {
    if (pingTimer !== undefined) {
      clearInterval(pingTimer)
      pingTimer = undefined
    }
  }

  const startPing = (ws: WebSocket) => {
    stopPing()
    if (pingIntervalMs <= 0) return
    pingTimer = setInterval(() => {
      if (ws.readyState === WebSocketCtor.OPEN) {
        try {
          ws.send(JSON.stringify({ type: "ping" }))
        } catch {}
      }
    }, pingIntervalMs)
  }

  const sendRaw = (payload: string) => {
    if (socket && socket.readyState === WebSocketCtor.OPEN) {
      socket.send(payload)
      return
    }
    queue.push(payload)
  }

  const sendCancel = (id: string) => {
    if (socket && socket.readyState === WebSocketCtor.OPEN) {
      try {
        socket.send(JSON.stringify({ type: "cancel", id }))
      } catch {}
    }
  }

  const failAll = (reason: Error) => {
    queue.length = 0
    const entries = Array.from(pending.values())
    pending.clear()
    for (const entry of entries) {
      entry.cleanup()
      if (entry.stream) {
        try {
          entry.stream.error(reason)
        } catch {}
      } else {
        entry.reject(reason)
      }
    }
  }

  const handleMessage = (raw: unknown) => {
    const text =
      typeof raw === "string"
        ? raw
        : raw instanceof ArrayBuffer
          ? decoder.decode(new Uint8Array(raw))
          : ArrayBuffer.isView(raw)
            ? decoder.decode(new Uint8Array(raw.buffer, raw.byteOffset, raw.byteLength))
            : undefined
    if (!text) return

    let frame: Record<string, unknown>
    try {
      const parsed: unknown = JSON.parse(text)
      if (typeof parsed !== "object" || parsed === null) return
      frame = parsed as Record<string, unknown>
    } catch {
      return
    }

    const type = frame.type
    if (type === "pong") return
    const id = typeof frame.id === "string" ? frame.id : undefined
    if (!id) return
    const entry = pending.get(id)
    if (!entry) return

    if (type === "res") {
      pending.delete(id)
      entry.cleanup()
      const status = typeof frame.status === "number" ? frame.status : 500
      const headers = new Headers(
        typeof frame.headers === "object" && frame.headers !== null
          ? (frame.headers as Record<string, string>)
          : undefined,
      )
      if (isNullBodyStatus(status) || frame.body === undefined) {
        entry.resolve(new Response(null, { status, headers }))
        return
      }
      const body =
        frame.bodyEncoding === "base64" ? decodeBase64(String(frame.body)) : String(frame.body)
      entry.resolve(new Response(body, { status, headers }))
      return
    }

    if (type === "res.head") {
      const status = typeof frame.status === "number" ? frame.status : 200
      const headers = new Headers(
        typeof frame.headers === "object" && frame.headers !== null
          ? (frame.headers as Record<string, string>)
          : undefined,
      )
      const stream = new ReadableStream<Uint8Array>({
        start(controller) {
          entry.stream = controller
        },
        cancel() {
          if (pending.delete(id)) {
            entry.cleanup()
            sendCancel(id)
          }
        },
      })
      entry.resolve(new Response(stream, { status, headers }))
      return
    }

    if (type === "res.chunk") {
      if (!entry.stream || typeof frame.data !== "string") return
      const bytes = frame.encoding === "base64" ? decodeBase64(frame.data) : encoder.encode(frame.data)
      try {
        entry.stream.enqueue(bytes)
      } catch {}
      return
    }

    if (type === "res.end") {
      pending.delete(id)
      entry.cleanup()
      if (!entry.stream) return
      if (typeof frame.error === "string") {
        try {
          entry.stream.error(new Error(frame.error))
        } catch {}
      } else {
        try {
          entry.stream.close()
        } catch {}
      }
      return
    }

    if (type === "res.error") {
      pending.delete(id)
      entry.cleanup()
      const error = new Error(typeof frame.message === "string" ? frame.message : "WebSocket transport error")
      if (entry.stream) {
        try {
          entry.stream.error(error)
        } catch {}
      } else {
        entry.reject(error)
      }
    }
  }

  const ensureSocket = (): WebSocket => {
    if (manuallyClosed) throw new Error("WebSocket transport has been closed")
    if (socket && (socket.readyState === WebSocketCtor.OPEN || socket.readyState === WebSocketCtor.CONNECTING)) {
      return socket
    }
    if (socket && !reconnect) throw new Error("WebSocket transport is disconnected")

    const ws = new WebSocketCtor(wsUrl)
    ws.binaryType = "arraybuffer"
    socket = ws

    ws.addEventListener("open", () => {
      if (socket !== ws) return
      startPing(ws)
      while (queue.length > 0 && ws.readyState === WebSocketCtor.OPEN) {
        const next = queue.shift()
        if (next !== undefined) ws.send(next)
      }
    })

    ws.addEventListener("message", (event) => {
      if (socket !== ws) return
      handleMessage(event.data)
    })

    ws.addEventListener("close", (event) => {
      if (socket !== ws) return
      stopPing()
      if (reconnect && !manuallyClosed) socket = undefined
      failAll(new Error(`WebSocket closed (${event.code}${event.reason ? `: ${event.reason}` : ""})`))
    })

    ws.addEventListener("error", () => {
      // The close event always follows an error and fails in-flight requests cleanly.
    })

    return ws
  }

  const wsFetch = (async (input: string | URL | Request, init?: RequestInit): Promise<Response> => {
    const request = input instanceof Request ? input : undefined
    const rawUrl: string = request ? request.url : input instanceof URL ? input.toString() : String(input)
    const method = (init?.method ?? request?.method ?? "GET").toUpperCase()
    const signal = init?.signal ?? request?.signal

    if (signal?.aborted) throw abortError()

    const parsedUrl = new URL(rawUrl, options.url)
    const path = `${parsedUrl.pathname}${parsedUrl.search}`

    const mergedHeaders = new Headers(options.headers)
    if (request) {
      request.headers.forEach((value, key) => mergedHeaders.set(key, value))
    }
    if (init?.headers) {
      new Headers(init.headers).forEach((value, key) => mergedHeaders.set(key, value))
    }
    const headersRecord: Record<string, string> = {}
    mergedHeaders.forEach((value, key) => {
      headersRecord[key] = value
    })

    let encodedBody: { readonly body: string; readonly bodyEncoding: "utf8" | "base64" } | undefined
    if (init?.body !== undefined) {
      encodedBody = await serializeBody(init.body)
    } else if (request && method !== "GET" && method !== "HEAD" && request.body !== null) {
      const bytes = new Uint8Array(await request.arrayBuffer())
      if (bytes.byteLength > 0) encodedBody = { body: encodeBase64(bytes), bodyEncoding: "base64" }
    }

    if (signal?.aborted) throw abortError()

    ensureSocket()

    const id = String(nextId++)
    return new Promise<Response>((resolve, reject) => {
      const onAbort = () => {
        const entry = pending.get(id)
        if (!entry) return
        pending.delete(id)
        sendCancel(id)
        const error = abortError()
        if (entry.stream) {
          try {
            entry.stream.error(error)
          } catch {}
        } else {
          reject(error)
        }
      }

      const cleanup = () => {
        signal?.removeEventListener("abort", onAbort)
      }

      signal?.addEventListener("abort", onAbort, { once: true })
      pending.set(id, { resolve, reject, cleanup })

      const frame: Record<string, unknown> = {
        type: "req",
        id,
        method,
        path,
        headers: headersRecord,
      }
      if (encodedBody) {
        frame.body = encodedBody.body
        frame.bodyEncoding = encodedBody.bodyEncoding
      }

      try {
        sendRaw(JSON.stringify(frame))
      } catch (error) {
        pending.delete(id)
        cleanup()
        reject(error)
      }
    })
  }) as typeof globalThis.fetch

  return {
    fetch: wsFetch,
    close: () => {
      manuallyClosed = true
      stopPing()
      const current = socket
      socket = undefined
      if (current && (current.readyState === WebSocketCtor.OPEN || current.readyState === WebSocketCtor.CONNECTING)) {
        try {
          current.close(1000, "client closed")
        } catch {}
      }
      failAll(new Error("WebSocket transport closed"))
    },
    readyState: () => socket?.readyState ?? WebSocketCtor.CLOSED,
  }
}
