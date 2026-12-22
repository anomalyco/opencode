import { Effect } from "effect"
import { HttpRouter, HttpServerRequest, HttpServerResponse } from "effect/unstable/http"
import { isIP } from "node:net"
import { isAllowedRequestOrigin, type CorsOptions } from "@/server/cors"

// Kompas hardening: blocks cross-site and DNS-rebinding requests to the local
// server. CORS only hides responses from other origins; the handler still ran,
// so a webpage could fire a "simple" request (no preflight) at /pty, /mcp,
// /global/upgrade, ... and execute commands. This guard rejects those requests
// before any handler runs.

const safeMethods = new Set(["GET", "HEAD", "OPTIONS"])

function hostname(host: string) {
  if (host.startsWith("[")) return host.slice(1, host.indexOf("]"))
  const colon = host.lastIndexOf(":")
  return (colon === -1 ? host : host.slice(0, colon)).toLowerCase()
}

// DNS rebinding needs an attacker-controlled DNS name that resolves to us, so
// IP literals and names that never resolve publicly are safe to accept.
export function isAllowedHost(host: string | undefined, opts?: CorsOptions) {
  if (!host) return true
  const name = hostname(host)
  if (isIP(name)) return true
  if (name === "localhost" || name.endsWith(".localhost")) return true
  if (name === "opencode.internal") return true // in-process TUI/run transport
  if (name.endsWith(".local")) return true // mDNS
  return (opts?.cors ?? []).some((origin) => {
    try {
      return new URL(origin).hostname.toLowerCase() === name
    } catch {
      return false
    }
  })
}

export function rejectReason(
  req: { method: string; url?: string; headers: Record<string, string | undefined> },
  opts?: CorsOptions,
): { status: number; message: string } | undefined {
  const h = req.headers
  if (!isAllowedHost(h["host"], opts)) return { status: 421, message: "Host not allowed" }

  // Backport of upstream's GHSA-6rrh hardening: another site (including another
  // localhost port, which browsers treat as same-site) must not be able to open
  // API responses as a top-level page.
  const site = h["sec-fetch-site"]
  if (
    h["sec-fetch-mode"] === "navigate" &&
    (site === "cross-site" || site === "same-site") &&
    new URL(req.url ?? "/", "http://localhost").pathname.startsWith("/api/")
  )
    return { status: 403, message: "Cross-site navigation not allowed" }

  const upgrade = h["upgrade"]?.toLowerCase() === "websocket"
  if (safeMethods.has(req.method.toUpperCase()) && !upgrade) return undefined

  const origin = h["origin"]
  // "null" is sent by sandboxed iframes, data: URLs and file:// pages.
  if (origin !== undefined && (origin === "null" || !isAllowedRequestOrigin(origin, h["host"], opts)))
    return { status: 403, message: "Origin not allowed" }
  if (origin === undefined && h["sec-fetch-site"] === "cross-site")
    return { status: 403, message: "Cross-site request not allowed" }

  // A body with no Content-Type (Blob without a type, sendBeacon) is treated as
  // JSON by the payload decoder, which turns it into a preflight-free JSON POST.
  const hasBody = Number(h["content-length"] ?? 0) > 0 || h["transfer-encoding"] !== undefined
  if (!upgrade && hasBody && !h["content-type"]) return { status: 415, message: "Content-Type required" }
  return undefined
}

export const originGuard = (opts?: CorsOptions) =>
  HttpRouter.middleware(
    (effect) =>
      Effect.gen(function* () {
        const request = yield* HttpServerRequest.HttpServerRequest
        const reason = rejectReason(request, opts)
        if (reason) return HttpServerResponse.text(reason.message, { status: reason.status })
        return yield* effect
      }),
    { global: true },
  )
