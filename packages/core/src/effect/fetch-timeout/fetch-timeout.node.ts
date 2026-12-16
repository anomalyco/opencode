// The deep path keeps Vite, which runs under Bun where "undici" is a built-in, from leaving the import external.
import { Predicate } from "effect"
import { getGlobalDispatcher } from "undici/index.js"
import type { Init } from "./fetch-timeout.js"

interface Dispatcher {
  dispatch(options: object, handler: unknown): boolean
}

// Node's fetch reads its dispatcher from this global. Every undici release's `setGlobalDispatcher` writes it, while
// undici 7.28+ keeps its own copy under `.2`, which older releases never update.
const global = Symbol.for("undici.globalDispatcher.1")

const isDispatcher = (value: unknown): value is Dispatcher =>
  Predicate.hasProperty(value, "dispatch") && Predicate.isFunction(value.dispatch)

const current = (): Dispatcher => {
  const root: object = globalThis
  const value = Predicate.hasProperty(root, global) ? root[global] : undefined
  return isDispatcher(value) ? value : getGlobalDispatcher()
}

// Node's fetch ends requests that go five minutes without headers or between body chunks (undici's `headersTimeout`
// and `bodyTimeout`), before provider routes' own timeouts fire. This dispatcher lifts both per request and forwards to
// the one Node's fetch would use, so embedders' proxies and agents still carry the requests.
const dispatcher: Dispatcher = {
  dispatch: (options, handler) => current().dispatch({ ...options, headersTimeout: 0, bodyTimeout: 0 }, handler),
}

export const init: Init = { dispatcher }

export * as FetchTimeout from "./fetch-timeout.node.js"
