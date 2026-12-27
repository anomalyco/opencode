import { connectStdio, connectWebSocket, dialWebSocketConnection } from "./promise"
import type {
  DialWebSocketInput,
  Driver,
  FromStdioInput,
  FromWebSocketInput,
  HostIdentity,
  WebSocketLike,
} from "./promise-types"

export type { DialWebSocketInput, Driver, FromStdioInput, FromWebSocketInput, HostIdentity, WebSocketLike }

export const fromWebSocket: (input: FromWebSocketInput) => Promise<Driver> = connectWebSocket
export const dialWebSocket: (input: DialWebSocketInput) => Promise<Driver> = dialWebSocketConnection
export const fromStdio: (input: FromStdioInput) => Promise<Driver> = connectStdio
