import type { FetchPool, FetchPoolOptions } from "./fetch-pool.js"

export function createFetchPool(_options: FetchPoolOptions = {}): FetchPool {
  return {
    fetch: globalThis.fetch,
    close: () => {},
  }
}
