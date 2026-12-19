import type { Init } from "./fetch-timeout.js"

// Workers' fetch has no per-request deadline to lift.
export const init: Init = {}

export * as FetchTimeout from "./fetch-timeout.workerd.js"
