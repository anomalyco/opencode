import { networkInterfaces } from "node:os"

export type Fetch = (input: Request | string | URL, init?: RequestInit) => Promise<Response>

export interface FetchPool {
  readonly fetch: Fetch
  readonly close: () => void
}

export interface FetchPoolOptions {
  readonly interfaces?: typeof networkInterfaces
}

const isLinkLocal = (address: string) => address.startsWith("169.254.") || /^fe80:/i.test(address)

// Snapshot routable (non-internal, non-link-local) interface addresses so VPN tunnel
// connect/disconnect and network switches are detected without tripping on macOS
// link-local interfaces such as awdl0/llw0.
export function networkSignature(interfaces = networkInterfaces): string | undefined {
  // Best-effort; some hosts (e.g. restricted containers or Android glibc) fail getifaddrs.
  try {
    return Object.entries(interfaces())
      .flatMap(([name, entries]) =>
        (entries ?? [])
          .filter((entry) => !entry.internal && !isLinkLocal(entry.address))
          .map((entry) => `${name}:${entry.family}:${entry.address}/${entry.netmask}`),
      )
      .sort()
      .join("|")
  } catch {
    return undefined
  }
}
