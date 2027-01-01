/**
 * Internal/experimental remote browser tunnel transport types and global limits.
 * Not a locked-in stable API; may change without compatibility guarantees.
 */
export * as BrowserTunnelHost from "./tunnel-host.js"

export const STREAM_CAPABILITY = "tunnel.ws.v1" as const
export const BROWSER_TUNNEL_PATH = "/api/experimental/browser/tunnel" as const
export const CLOSE_ATTACHMENT_CLOSED = 4001
export const CLOSE_ATTACHMENT_REPLACED = 4002

/** Minimal binary WebSocket transport handed from the server upgrade handler to the tunnel mux. */
export interface BinarySocket {
  readonly readyState: number
  readonly bufferedAmount: number
  send(data: Uint8Array, onWritten?: (error?: Error) => void): void
  ping?(): void
  close(code?: number, reason?: string): void
  terminate(): void
  onMessage(listener: (data: Uint8Array | string) => void): () => void
  onClose(listener: (code: number, reason: string) => void): () => void
  onError(listener: (error: Error) => void): () => void
  onPong?(listener: () => void): () => void
}

export interface IssuedTicket {
  readonly ticket: string
  readonly expiresIn: number
  readonly protocol: 1
  readonly path: typeof BROWSER_TUNNEL_PATH
}

export interface GlobalLimits {
  readonly maxStreams: number
  readonly maxPendingConnects: number
  readonly maxBufferedBytes: number
  tryAcquireStream(): boolean
  releaseStream(): void
  tryAcquirePendingConnect(): boolean
  releasePendingConnect(): void
  tryReserveBytes(bytes: number): boolean
  releaseBytes(bytes: number): void
}

export function createGlobalLimits(
  input: {
    readonly maxStreams?: number
    readonly maxPendingConnects?: number
    readonly maxBufferedBytes?: number
  } = {},
): GlobalLimits {
  const maxStreams = input.maxStreams ?? 512
  const maxPendingConnects = input.maxPendingConnects ?? 128
  const maxBufferedBytes = input.maxBufferedBytes ?? 64 * 1024 * 1024
  let streams = 0
  let pendingConnects = 0
  let bufferedBytes = 0

  return {
    maxStreams,
    maxPendingConnects,
    maxBufferedBytes,
    tryAcquireStream() {
      if (streams >= maxStreams) return false
      streams += 1
      return true
    },
    releaseStream() {
      streams = Math.max(0, streams - 1)
    },
    tryAcquirePendingConnect() {
      if (pendingConnects >= maxPendingConnects) return false
      pendingConnects += 1
      return true
    },
    releasePendingConnect() {
      pendingConnects = Math.max(0, pendingConnects - 1)
    },
    tryReserveBytes(bytes) {
      if (bytes <= 0) return true
      if (bufferedBytes + bytes > maxBufferedBytes) return false
      bufferedBytes += bytes
      return true
    },
    releaseBytes(bytes) {
      if (bytes <= 0) return
      bufferedBytes = Math.max(0, bufferedBytes - bytes)
    },
  }
}

export const defaultGlobalLimits = createGlobalLimits()
