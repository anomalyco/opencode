// The deep path keeps Vite, which runs under Bun where "undici" is a built-in, from leaving the import external.
import { Agent, EnvHttpProxyAgent, fetch } from "undici/index.js"
import { proxyEnv } from "../http-proxy/http-proxy.node.js"
import type { Sender, Tls } from "./client-tls.js"

// Node's fetch only takes a client certificate through an undici dispatcher, and a dispatcher from the npm package
// only works with that package's own fetch, not Node's bundled one. One agent per certificate and proxy config keeps
// its connections.
const agents = new Map<string, Agent | EnvHttpProxyAgent>()

export function sender(tls: Tls): Sender | undefined {
  const proxy = proxyEnv()
  const id = JSON.stringify([tls.cert, tls.key, tls.passphrase, proxy?.httpProxy, proxy?.httpsProxy, proxy?.noProxy])
  const tlsOptions = { cert: tls.cert, key: tls.key, passphrase: tls.passphrase }
  const agent =
    agents.get(id) ??
    (proxy
      ? new EnvHttpProxyAgent({
          httpProxy: proxy.httpProxy,
          httpsProxy: proxy.httpsProxy,
          noProxy: proxy.noProxy,
          connect: tlsOptions,
          requestTls: tlsOptions,
        })
      : new Agent({ connect: tlsOptions }))
  agents.set(id, agent)
  // SAFETY: undici's fetch implements the WHATWG fetch contract that FetchHttpClient and the AI SDK call.
  return { fetch: fetch as unknown as typeof globalThis.fetch, init: { dispatcher: agent } }
}

export * as ClientTls from "./client-tls.node.js"
