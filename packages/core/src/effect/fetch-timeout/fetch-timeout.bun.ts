import type { Init } from "./fetch-timeout.js"

// Bun's fetch ends a request after five quiet minutes.
export const init: Init = { timeout: false }

export * as FetchTimeout from "./fetch-timeout.bun.js"
