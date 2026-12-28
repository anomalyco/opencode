import { networkInterfaces } from "node:os"
import { networkSignature, type FetchPool, type FetchPoolOptions } from "./fetch-pool.js"

// Reusing a pooled keep-alive socket across a VPN connect/disconnect keeps sending
// requests over the pre-VPN interface instead of the new tunnel, causing repeated
// IP/geo 403s until restart. Replacing the FetchSession when routable network
// interfaces change closes idle sockets on the old session while letting in-flight
// requests finish cleanly.
export function createFetchPool(options: FetchPoolOptions = {}): FetchPool {
  const interfaces = options.interfaces ?? networkInterfaces
  let session = new Bun.FetchSession()
  let signature = networkSignature(interfaces)

  const refresh = () => {
    const current = networkSignature(interfaces)
    if (current === undefined || current === signature) return
    signature = current
    const previous = session
    session = new Bun.FetchSession()
    previous.close()
  }

  return {
    fetch: (input, init) => {
      refresh()
      return session.fetch(input, init)
    },
    close: () => {
      session.close()
    },
  }
}
