import { reachableURLs } from "@opencode/util/pairing-link"

/**
 * The origin another device opens to reach this machine from anywhere, or undefined while the server advertises none.
 * The server itself listens over plain HTTP, so the HTTPS address among its URLs is its remote access tunnel.
 */
export function remoteAddress(urls: readonly string[]) {
  return reachableURLs(urls).find((url) => url.startsWith("https://"))
}

/**
 * Every address another device can reach, with the remote access tunnel first when the server advertises one so
 * copied links and saved servers keep working away from this network, followed by LAN and tailnet addresses so
 * devices on the same network still pair when the tunnel is slow or blocked.
 */
export function pairingAddresses(urls: readonly string[]) {
  const reachable = reachableURLs(urls)
  const tunnel = reachable.find((url) => url.startsWith("https://"))

  if (!tunnel) return reachable

  return [tunnel, ...reachable.filter((url) => url !== tunnel)]
}

/**
 * Reads optional metadata alongside `server.pair()` under its own short timeout so a slow `server.info()` call never
 * stalls or wastes a freshly minted single-use pairing code.
 */
export function readOptionalInfo<T>(
  read: (options: { signal: AbortSignal }) => Promise<T>,
  signal: AbortSignal,
  timeoutMs: number,
): Promise<T | undefined> {
  if (signal.aborted) return Promise.resolve(undefined)

  return new Promise((resolve) => {
    const controller = new AbortController()

    const done = (value?: T) => {
      clearTimeout(timer)
      signal.removeEventListener("abort", stop)
      resolve(value)
    }

    const stop = () => {
      controller.abort()
      done()
    }

    const timer = setTimeout(stop, timeoutMs)

    signal.addEventListener("abort", stop, { once: true })
    read({ signal: AbortSignal.any([signal, controller.signal]) }).then(done, () => done())
  })
}
