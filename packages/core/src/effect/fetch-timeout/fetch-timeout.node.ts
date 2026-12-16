import type { Init } from "./fetch-timeout.js"

interface Dispatcher {
  dispatch(options: object, handler: unknown): boolean
}

// Node's fetch reads its dispatcher from this global; undici's `setGlobalDispatcher` writes it, and Node's fetch sets it
// on first use.
const global = Symbol.for("undici.globalDispatcher.1")

// Node's fetch ends a request when headers or a body chunk take five minutes (undici's `headersTimeout` and
// `bodyTimeout`), before provider routes' own header and chunk timeouts. This dispatcher lifts both per request and
// forwards to the global one, so an embedder's proxy or agent still carries the request.
const dispatcher: Dispatcher = {
  dispatch: (options, handler) =>
    (globalThis as unknown as Record<symbol, Dispatcher>)[global].dispatch(
      { ...options, headersTimeout: 0, bodyTimeout: 0 },
      handler,
    ),
}

export const init: Init = { dispatcher }

export * as FetchTimeout from "./fetch-timeout.node.js"
