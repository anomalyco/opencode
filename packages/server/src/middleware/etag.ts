import { createHash } from "node:crypto"
import { Effect } from "effect"
import { HttpMiddleware, HttpServerRequest, HttpServerResponse } from "effect/http"

const MAX_ETAG_BYTES = 2 * 1024 * 1024
const NO_STORE = /(?:^|[\s,])no-store(?:$|[\s,=;])/i
const VARY_HEADERS = ["Accept-Encoding", "Authorization", "X-OpenCode-Directory"] as const

const CACHEABLE_PATHS = new Set([
  "/api/config",
  "/api/config/shell",
  "/api/model",
  "/api/provider",
  "/api/agent",
  "/api/skill",
  "/api/project",
  "/api/location",
])

function requestPathname(url: string) {
  const withoutOrigin = url.startsWith("/") ? url : url.replace(/^[^/]*\/\/[^/]*/, "")
  return withoutOrigin.split(/[?#]/, 1)[0]
}

function isJsonContentType(contentType: string | undefined) {
  if (contentType === undefined) return false
  const semi = contentType.indexOf(";")
  const media = (semi === -1 ? contentType : contentType.slice(0, semi)).trim().toLowerCase()
  return media === "application/json" || media.endsWith("+json")
}

function stripWeak(tag: string) {
  const trimmed = tag.trim()
  return trimmed.startsWith("W/") || trimmed.startsWith("w/") ? trimmed.slice(2) : trimmed
}

export function matchesIfNoneMatch(header: string | undefined, etag: string) {
  if (header === undefined) return false
  const trimmed = header.trim()
  if (trimmed === "*") return true
  const target = stripWeak(etag)
  let matched = false
  let i = 0
  while (i < trimmed.length) {
    while (i < trimmed.length && (trimmed[i] === " " || trimmed[i] === "\t" || trimmed[i] === ",")) i++
    if (i >= trimmed.length) break
    if ((trimmed[i] === "W" || trimmed[i] === "w") && trimmed[i + 1] === "/") i += 2
    if (trimmed[i] !== '"') return false
    const close = trimmed.indexOf('"', i + 1)
    if (close === -1) return false
    if (trimmed.slice(i, close + 1) === target) matched = true
    i = close + 1
    while (i < trimmed.length && (trimmed[i] === " " || trimmed[i] === "\t")) i++
    if (i < trimmed.length) {
      if (trimmed[i] !== ",") return false
      i++
    }
  }
  return matched
}

function mergeVary(existing: string | undefined) {
  if (existing === undefined || existing.trim() === "") return VARY_HEADERS.join(", ")
  const tokens = existing
    .split(",")
    .map((token) => token.trim())
    .filter((token) => token.length > 0)
  const seen = new Set(tokens.map((token) => token.toLowerCase()))
  if (seen.has("*")) return "*"
  for (const header of VARY_HEADERS) {
    const lower = header.toLowerCase()
    if (!seen.has(lower)) {
      tokens.push(header)
      seen.add(lower)
    }
  }
  return tokens.join(", ")
}

/**
 * Adds weak `ETag` (`W/"<sha256-base64url>"`) and RFC 9110 weak `If-None-Match` (`304`) handling
 * for buffered JSON catalog `GET`/`HEAD` responses (`<= 2 MiB`). Place before
 * `HttpMiddleware.compression()` so validators hash uncompressed bytes and `304` skips compression.
 */
export const etagMiddleware = HttpMiddleware.make((app) =>
  Effect.gen(function* () {
    const request = yield* HttpServerRequest.HttpServerRequest
    const response = yield* app
    if (request.method !== "GET" && request.method !== "HEAD") return response
    if (!CACHEABLE_PATHS.has(requestPathname(request.url))) return response
    if (response.status !== 200) return response
    if (response.headers["etag"] !== undefined) return response
    if (response.headers["content-encoding"] !== undefined) return response
    const cacheControl = response.headers["cache-control"]
    if (cacheControl !== undefined && NO_STORE.test(cacheControl)) return response
    const body = response.body
    if (body._tag !== "Uint8Array") return response
    const contentType = response.headers["content-type"] ?? body.contentType
    if (!isJsonContentType(contentType)) return response
    if (body.contentLength !== undefined && body.contentLength > MAX_ETAG_BYTES) return response
    const bytes = body.body
    if (bytes.byteLength > MAX_ETAG_BYTES) return response

    const etag = `W/"${createHash("sha256").update(bytes).digest("base64url")}"`
    const headers = {
      etag,
      "cache-control": cacheControl ?? "no-cache",
      vary: mergeVary(response.headers["vary"]),
    }
    if (matchesIfNoneMatch(request.headers["if-none-match"], etag)) {
      return HttpServerResponse.empty({ status: 304, headers })
    }
    return HttpServerResponse.setHeaders(response, headers)
  }),
)
