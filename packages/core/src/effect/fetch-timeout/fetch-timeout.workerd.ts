import type { Init } from "./fetch-timeout.js"

// Workers' fetch takes no per-request deadline option.
export const init: Init = {}

export * as FetchTimeout from "./fetch-timeout.workerd.js"
