import type { ProxyEnv, Sender } from "./http-proxy.js"

// Workers do not expose Node proxy environment variables or undici dispatchers.
export function proxyEnv(): ProxyEnv | undefined {
  return undefined
}

export function sender(): Sender | undefined {
  return undefined
}

export * as HttpProxy from "./http-proxy.workerd.js"
