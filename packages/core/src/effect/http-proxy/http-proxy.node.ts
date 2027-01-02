// The deep path keeps Vite, which runs under Bun where "undici" is a built-in, from leaving the import external.
import { EnvHttpProxyAgent, fetch } from "undici/index.js"
import type { ProxyEnv, Sender } from "./http-proxy.js"

const agents = new Map<string, EnvHttpProxyAgent>()

// Undici's EnvHttpProxyAgent does not implicitly bypass loopback addresses when NO_PROXY is unset.
const loopbackHosts = ["localhost", "127.0.0.1", "::1"]

export function proxyEnv(environment: Readonly<Record<string, string | undefined>> = process.env): ProxyEnv | undefined {
  const httpProxy = environment.http_proxy ?? environment.HTTP_PROXY
  const httpsProxy = environment.https_proxy ?? environment.HTTPS_PROXY
  if (!httpProxy && !httpsProxy) return undefined
  const configuredNoProxy = environment.no_proxy ?? environment.NO_PROXY
  const noProxy = [...loopbackHosts, configuredNoProxy].filter(Boolean).join(",")
  return { httpProxy, httpsProxy, noProxy }
}

export function sender(): Sender | undefined {
  const env = proxyEnv()
  if (!env) return undefined
  const id = JSON.stringify([env.httpProxy, env.httpsProxy, env.noProxy])
  const agent =
    agents.get(id) ??
    new EnvHttpProxyAgent({
      httpProxy: env.httpProxy,
      httpsProxy: env.httpsProxy,
      noProxy: env.noProxy,
    })
  agents.set(id, agent)
  // SAFETY: undici's fetch implements the WHATWG fetch contract that FetchHttpClient calls.
  return { fetch: fetch as unknown as typeof globalThis.fetch, init: { dispatcher: agent } }
}

export * as HttpProxy from "./http-proxy.node.js"
