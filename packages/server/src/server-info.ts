import { Context, Layer } from "effect"
import { networkInterfaces } from "node:os"
import type { ServerOptions } from "./options"

export class Service extends Context.Service<
  Service,
  {
    readonly urls: () => ReadonlyArray<string>
    readonly app: NonNullable<ServerOptions["app"]>
    readonly paths: { readonly tmp: string; readonly home: string }
  }
>()("@opencode/server/ServerInfo") {}

export function layer(
  urls: () => ReadonlyArray<string>,
  global: { readonly tmp: string; readonly home: string },
  app: ServerOptions["app"] = {},
) {
  return Layer.succeed(Service, Service.of({ urls, app, paths: { tmp: global.tmp, home: global.home } }))
}

export function connectionURLs(value: string, requestedHostname?: string, interfaces = networkInterfaces) {
  const url = new URL(value)
  const hostname = requestedHostname ?? url.hostname
  const family = hostname === "0.0.0.0" ? "IPv4" : hostname === "::" || hostname === "[::]" ? "IPv6" : undefined
  if (family === undefined) return [value]

  // The extra URLs are best-effort; some hosts (e.g. glibc on Android) fail getifaddrs, so fall back to loopback only.
  const entries = (() => {
    try {
      return Object.values(interfaces()).flatMap((list) => list ?? [])
    } catch {
      return []
    }
  })()
  const loopback = new URL(value)
  loopback.hostname = family === "IPv6" ? "[::1]" : "127.0.0.1"
  return [
    ...new Set([
      loopback.toString().replace(/\/$/, ""),
      ...entries
        .filter((entry) => !entry.internal && entry.family === family)
        .map((entry) => {
          const result = new URL(value)
          result.hostname = family === "IPv6" ? `[${entry.address}]` : entry.address
          return result.toString().replace(/\/$/, "")
        }),
    ]),
  ]
}

export * as ServerInfo from "./server-info"
