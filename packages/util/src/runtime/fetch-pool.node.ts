import type { FetchPool, FetchPoolOptions } from "./fetch-pool.js"

// Node's global fetch does not expose a session-scoped connection pool without pulling
// in undici, so fall back to globalThis.fetch.
export function createFetchPool(_options: FetchPoolOptions = {}): FetchPool {
  return {
    fetch: globalThis.fetch,
    close: () => {},
  }
}
