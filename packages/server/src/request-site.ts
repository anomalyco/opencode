export * as RequestSite from "./request-site"

import { Effect } from "effect"
import { HttpMiddleware, HttpServerRequest, HttpServerResponse } from "effect/http"
import { type CorsOptions, isAllowedRequestOrigin } from "./cors"

// Artifact pages render in sandboxed frames, so their own links, iframes and subresource requests come from an opaque
// origin and are labeled cross-site by browsers.
const ARTIFACT_VIEW = /^\/api\/experimental\/artifacts\/[^/]+\/view(\/|$)/

/**
 * API routes are called by scripts and native clients, not opened as pages from other sites. Browsers label requests
 * with Sec-Fetch-Site and Sec-Fetch-Mode; another site may call the API only from an allowed CORS origin. Artifact
 * views stay reachable for GET/HEAD requests without an explicit location so sandboxed multi-page artifacts can
 * navigate and load their own assets using the artifact's stored directory. Clients that send no Sec-Fetch headers
 * (CLI, TUI, SDK, mobile) and same-origin or typed-in requests pass.
 */
export function rejected(request: HttpServerRequest.HttpServerRequest, options?: CorsOptions) {
  const site = request.headers["sec-fetch-site"]
  if (site !== "cross-site" && site !== "same-site") return false
  const pathname = requestPathname(request.url).toLowerCase()
  if (pathname !== "/api" && !pathname.startsWith("/api/")) return false
  const origin = request.headers.origin
  const artifactView = ARTIFACT_VIEW.test(pathname) && !pathname.split("/").includes("..")
  const safeArtifactView =
    artifactView && (request.method === "GET" || request.method === "HEAD") && !hasExplicitLocation(request)
  if (request.headers["sec-fetch-mode"] === "navigate") {
    return !(safeArtifactView && (origin === undefined || origin === "null"))
  }
  if (origin === "null" && safeArtifactView) return false
  if (artifactView && !safeArtifactView && origin === undefined) return true
  return origin !== undefined && !isAllowedRequestOrigin(origin, request.headers.host, options)
}

function hasExplicitLocation(request: HttpServerRequest.HttpServerRequest) {
  if (request.headers["x-opencode-directory"] !== undefined) return true
  const start = request.url.indexOf("?")
  const end = request.url.indexOf("#")
  if (start === -1 || (end !== -1 && start > end)) return false
  const params = new URLSearchParams(request.url.slice(start, end === -1 ? undefined : end))
  return Array.from(params.keys()).some(
    (key) => key === "location" || key.startsWith("location[") || key.startsWith("location."),
  )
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
