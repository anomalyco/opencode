import type { Sender, Tls } from "./client-tls.js"

const agents = new Map<string, Sender>()

/** The native Bun fetch only exposes HTTP connection reuse. Undici sets TCP keepalive on the socket. */
export function keepAliveSender(tls?: Tls) {
  const value = process.env.OPENCODE_MODEL_TCP_KEEPALIVE_SECONDS
  if (!value || value === "0") return undefined
  const seconds = Number(value)
  if (!Number.isInteger(seconds) || seconds < 1 || seconds > 32767) {
    throw new Error("OPENCODE_MODEL_TCP_KEEPALIVE_SECONDS must be an integer from 0 to 32767")
  }

  return sender(seconds, tls)
}

async function sender(seconds: number, tls?: Tls): Promise<Sender> {
  const { EnvHttpProxyAgent, fetch } = await import("undici/index.js")
  const key = JSON.stringify([seconds, tls?.cert, tls?.key, tls?.passphrase])
  const cached = agents.get(key)
  if (cached) return cached
  const probe = { keepAlive: true, keepAliveInitialDelay: seconds * 1000 }
  const connect = { ...probe, ...tls }
  const dispatcher = new EnvHttpProxyAgent({
    connect,
    proxyTls: probe,
    requestTls: connect,
    // OpenCode applies its own header and stream timeouts.
    headersTimeout: 0,
    bodyTimeout: 0,
  })
  // Undici and the runtime use different Request classes. Pass URL and init across that boundary.
  const send = fetch as unknown as Sender["fetch"]
  const sender = {
    init: { dispatcher },
    fetch: ((input, init) => {
      if (!(input instanceof Request)) return send(input, init)
      return send(input.url, {
        method: input.method,
        headers: input.headers,
        body: input.body,
        signal: input.signal,
        redirect: input.redirect,
        credentials: input.credentials,
        cache: input.cache,
        mode: input.mode,
        keepalive: input.keepalive,
        integrity: input.integrity,
        referrer: input.referrer,
        referrerPolicy: input.referrerPolicy,
        duplex: "half",
        ...init,
      } as RequestInit)
    }) as Sender["fetch"],
  }
  agents.set(key, sender)
  return sender
}
