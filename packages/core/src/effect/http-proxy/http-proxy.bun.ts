import type { ProxyEnv, Sender } from "./http-proxy.js"

// Bun's fetch handles HTTP_PROXY, HTTPS_PROXY, and NO_PROXY natively.
export function proxyEnv(): ProxyEnv | undefined {
  return undefined
}

export function sender(): Sender | undefined {
  return undefined
}

export * as HttpProxy from "./http-proxy.bun.js"
