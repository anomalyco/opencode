import { httpFailure } from "./route/executor.js"

export { Api } from "./api.js"
export { Auth } from "./route/auth.js"
export { Endpoint } from "./route/endpoint.js"
export { ProviderPackage } from "./provider-package.js"
export { ProviderShared } from "./protocols/shared.js"
export { WebSocketTransport } from "./route/transport/index.js"
export { classifyProviderFailure } from "./provider-error.js"
export { emptyInputJsonSchema } from "./tool.js"
export { mergeTransport } from "./schema/index.js"
export type { CompactionOperations, StreamOptions } from "./route/client.js"
export type { HttpMiddleware } from "./route/executor.js"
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
