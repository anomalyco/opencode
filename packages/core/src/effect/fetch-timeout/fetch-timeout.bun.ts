import type { Init } from "./fetch-timeout.js"

// Bun's fetch drops requests that go five minutes without data unless `timeout` is false.
export const init: Init = { timeout: false }

export * as FetchTimeout from "./fetch-timeout.bun.js"
