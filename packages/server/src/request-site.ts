export * as RequestSite from "./request-site"

import { Effect } from "effect"
import { HttpMiddleware, HttpServerRequest, HttpServerResponse } from "effect/http"
import { type CorsOptions, isAllowedRequestOrigin } from "./cors"

// Artifact pages render in sandboxed frames, so their own subresource requests come from an opaque origin.
const ARTIFACT_VIEW = /^\/api\/experimental\/artifacts\/[^/]+\/view(\/|$)/

/**
 * API routes are called by scripts and native clients, not opened as pages from other sites. Browsers label requests
 * with Sec-Fetch-Site and Sec-Fetch-Mode; another site may call the API only from an allowed CORS origin. Clients that
 * send no Sec-Fetch headers (CLI, TUI, SDK, mobile) and same-origin or typed-in requests pass.
 */
export function rejected(request: HttpServerRequest.HttpServerRequest, options?: CorsOptions) {
  const site = request.headers["sec-fetch-site"]
  if (site !== "cross-site" && site !== "same-site") return false
  const pathname = requestPathname(request.url).toLowerCase()
  if (pathname !== "/api" && !pathname.startsWith("/api/")) return false
  if (request.headers["sec-fetch-mode"] === "navigate") return true
  const origin = request.headers.origin
  if (origin === "null" && ARTIFACT_VIEW.test(pathname) && !pathname.split("/").includes("..")) return false
  return origin !== undefined && !isAllowedRequestOrigin(origin, request.headers.host, options)
}

function requestPathname(url: string) {
  const withoutOrigin = url.startsWith("/") ? url : url.replace(/^[^/]*\/\/[^/]*/, "")
  const raw = withoutOrigin.split(/[?;#]/, 1)[0]
  try {
    return decodeURI(raw).replace(/\/+/g, "/")
  } catch {
    return raw.replace(/\/+/g, "/")
  }
}

export const middleware = (options?: CorsOptions) =>
  HttpMiddleware.make((app) =>
    Effect.gen(function* () {
      const request = yield* HttpServerRequest.HttpServerRequest
      if (!rejected(request, options)) return yield* app
      return HttpServerResponse.jsonUnsafe(
        { _tag: "ForbiddenError", message: "Cross-site requests to the API are not allowed" },
        { status: 403 },
      )
    }),
  )
