/** Resolved proxy environment variables, with loopback hosts included in `noProxy`. */
export interface ProxyEnv {
  readonly httpProxy?: string
  readonly httpsProxy?: string
  readonly noProxy: string
}

/** The `fetch` and request options that route HTTP requests through the configured proxy. */
export interface Sender {
  readonly fetch: typeof globalThis.fetch
  readonly init: Record<string, unknown>
}
