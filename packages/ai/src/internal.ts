import { httpFailure } from "./route/executor.js"

export { Api } from "./api.js"
export { Auth } from "./route/auth.js"
export { ProviderShared } from "./protocols/shared.js"
export { WebSocketTransport } from "./route/transport/index.js"
export { mergeTransport } from "./schema/index.js"
export type {
  ChannelCheckpoint,
  ChannelObservation,
  WebSocketChannelExchange,
  WebSocketChannelExecution,
  WebSocketChannelExecutor,
  WebSocketConnection,
  WebSocketConnector,
} from "./route/transport/index.js"

/** HTTP failure classification for the AI SDK bridge. */
export const RequestExecutor = { httpFailure }
