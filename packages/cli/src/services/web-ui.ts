import { FSUtil } from "@opencode/util/fs-util"
import { Effect, FileSystem } from "effect"
import { HttpServerError, HttpServerRequest, HttpServerResponse } from "effect/http"
import { createHash } from "node:crypto"
import { load, type AssetMap, type BrotliMap } from "../app-assets"

export const handler = Effect.fn("cli.web-ui.handler")(function* (options?: {
  readonly assets?: AssetMap
  readonly brotli?: BrotliMap
  readonly immutable?: boolean
}) {
  const fileSystem = yield* FileSystem.FileSystem
  const assets = options?.assets
    ? Effect.succeed({
        files: options.assets,
        brotli: options.brotli,
        immutable: options.immutable ?? options.brotli !== undefined,
      })
    : yield* Effect.cached(load().pipe(Effect.provideService(FileSystem.FileSystem, fileSystem)))
  const etags = new Map<string, string>()
  return <E, R>(api: Effect.Effect<HttpServerResponse.HttpServerResponse, E, R>) =>
    Effect.gen(function* () {
      const request = yield* HttpServerRequest.HttpServerRequest
      const url = URL.parse(request.url, "http://localhost")
      // Serve the web shell before API authentication so a signed-out browser gets the app's sign-in screen.
      if (
        !url ||
        request.url.startsWith("//") ||
        url.pathname === "/api" ||
        url.pathname.startsWith("/api/") ||
        url.pathname.startsWith("/auth/") ||
        url.pathname === "/openapi.json"
      )
        return yield* api.pipe(
          Effect.catchIf(isRouteNotFound, () => Effect.succeed(HttpServerResponse.empty({ status: 404 }))),
        )
      return yield* assets.pipe(
        Effect.flatMap((loaded) =>
          serveUI(request, url, loaded.files, loaded.brotli, loaded.immutable ? etags : undefined),
        ),
      )
    })
})

function serveUI(
  request: HttpServerRequest.HttpServerRequest,
  url: URL,
  assets: AssetMap,
  brotli: BrotliMap | undefined,
  etags: Map<string, string> | undefined,
) {
  const key = url.pathname.replace(/^\//, "")
  // A browser that takes brotli gets the embedded bytes as they are, so the server decompresses nothing. The HTML stays
  // decoded so CSP inspection (if any) can read the document directly.
  const encoded = key !== "index.html" && acceptsBrotli(request.headers["accept-encoding"]) ? brotli?.[key] : undefined
  const requested = encoded ?? assets[key]
  if (isStaticAssetPath(key) && requested === undefined)
    return Effect.succeed(HttpServerResponse.empty({ status: 404, headers: { "cache-control": "no-store" } }))
  const name = requested !== undefined ? key : "index.html"
  const page = requested ?? assets["index.html"]
  if (page === undefined) return Effect.succeed(HttpServerResponse.empty({ status: 404 }))
  // Any other path is one of the app's routes (`/settings`, `/server/<base64>/session/<id>`): the page, with a relative
  // `<base>` back to the folder it's mounted in (which a proxy may have stripped), so its relative URLs load from there.
  const depth = requested === undefined ? key.split("/").length - 1 : 0
  const file = depth > 0 ? withBase(page, "../".repeat(depth)) : page
  if (request.method !== "GET" && request.method !== "HEAD")
    return Effect.succeed(HttpServerResponse.empty({ status: 405 }))
  const html = name === "index.html"
  const etag = etagFor(etags, depth > 0 ? `${name}#${depth}` : name, file, encoded !== undefined)
  const headers = {
    "content-type": contentType(name),
    // Rune Web filenames are unhashed (app.js, app_bg.wasm, boot.js), so every response revalidates via ETag.
    "cache-control": "no-cache",
    etag,
    "content-security-policy": html
      ? cspForHtml(typeof file === "string" ? file : Buffer.from(file).toString())
      : csp(),
    "x-content-type-options": "nosniff",
    ...(!html && brotli?.[name] !== undefined ? { vary: "accept-encoding" } : {}),
    ...(encoded ? { "content-encoding": "br" } : {}),
  }
  if (matchesIfNoneMatch(request.headers["if-none-match"], etag))
    return Effect.succeed(HttpServerResponse.empty({ status: 304, headers }))
  return Effect.succeed(
    request.method === "HEAD"
      ? HttpServerResponse.empty({ status: 200, headers })
      : HttpServerResponse.raw(file, { headers, contentType: headers["content-type"] }),
  )
}

function withBase(page: string | Uint8Array, href: string) {
  const html = typeof page === "string" ? page : Buffer.from(page).toString()
  if (/<base\b/i.test(html)) return html
  const base = `<base href="${href}">`
  const charset = html.match(/<meta\s+charset[^>]*>/i)
  return charset ? html.replace(charset[0], `${charset[0]}${base}`) : `${base}${html}`
}

const STATIC_ASSET_PREFIXES = [
  "_assets/",
  "assets/",
  "fonts/",
  "i18n/",
  "icons/",
  "math/",
  "plugins/",
  "snippets/",
  "sounds/",
  "spell/",
] as const

const STATIC_ASSET_FILES = new Set([
  "LICENSE",
  "THIRD_PARTY_NOTICES.md",
  "app.js",
  "app_bg.wasm",
  "boot.js",
  "chunk-loader.js",
  "highlights.wasm",
  "manifest.webmanifest",
  "mermaid.wasm",
  "spell.wasm",
  "split-manifest.json",
  "sw.js",
  "terminal.wasm",
  "themes.json",
  "warm.js",
])

const SPLIT_CHUNK_WASM = /^[a-z0-9][a-z0-9_-]*(?:\.[a-z0-9][a-z0-9_-]*)?\.[0-9a-f]{12}\.wasm$/

function isStaticAssetPath(key: string) {
  return (
    STATIC_ASSET_FILES.has(key) ||
    SPLIT_CHUNK_WASM.test(key) ||
    STATIC_ASSET_PREFIXES.some((prefix) => key.startsWith(prefix))
  )
}

function contentType(name: string) {
  if (name.endsWith(".svg.body")) return "image/svg+xml; charset=utf-8"
  if (name.endsWith(".dic") || name.endsWith(".aff")) return "text/plain; charset=utf-8"
  if (name.endsWith(".psbcpack")) return "application/octet-stream"
  return FSUtil.mimeType(name)
}

function etagFor(
  cache: Map<string, string> | undefined,
  name: string,
  file: string | Uint8Array,
  brotli: boolean,
) {
  const cacheKey = `${name}\0${brotli ? "br" : "raw"}`
  const cached = cache?.get(cacheKey)
  if (cached !== undefined) return cached
  const digest = createHash("sha256").update(file).digest("base64url").slice(0, 16)
  const tag = `"${digest}${brotli ? "-br" : ""}"`
  cache?.set(cacheKey, tag)
  return tag
}

function stripWeak(tag: string) {
  return tag.startsWith("W/") ? tag.slice(2) : tag
}

function matchesIfNoneMatch(header: string | undefined, etag: string) {
  if (!header) return false
  const trimmed = header.trim()
  if (trimmed === "*") return true
  const target = stripWeak(etag)
  for (const match of trimmed.matchAll(/(?:W\/)?"[^"]*"/g)) {
    if (stripWeak(match[0]) === target) return true
  }
  return false
}

function acceptsBrotli(header: string | undefined) {
  return (header ?? "").split(",").some((entry) => {
    const parts = entry.split(";").map((part) => part.trim().toLowerCase())
    return parts[0] === "br" && !parts.slice(1).some((part) => /^q=0(?:\.0*)?$/.test(part))
  })
}

function isRouteNotFound(error: unknown) {
  return error instanceof HttpServerError.HttpServerError && error.reason._tag === "RouteNotFound"
}

// Rune Web compiles Wasm (`'wasm-unsafe-eval'`) and runs warming / QR workers from blob: URLs (`worker-src 'self' blob:`).
// Artifact previews render HTML and PDF files from blob: URLs; without frame-src and object-src they fall back to
// default-src 'self' and are blocked. On password-protected servers media elements cannot carry the Authorization
// header, so video and audio load through the authenticated API into blob: URLs and need media-src blob:.
function csp(hash = "") {
  return `default-src 'self'; script-src 'self' 'wasm-unsafe-eval'${hash ? ` 'sha256-${hash}'` : ""}; style-src 'self' 'unsafe-inline'; img-src 'self' data: https: blob:; font-src 'self' data:; media-src 'self' data: blob:; connect-src * data: blob:; worker-src 'self' blob:; frame-src 'self' blob:; object-src 'self' blob:`
}

function cspForHtml(body: string) {
  const match = body.match(
    /<script\b(?![^>]*\bsrc\s*=)[^>]*\bid=(["'])oc-theme-preload-script\1[^>]*>([\s\S]*?)<\/script>/i,
  )
  return csp(match ? createHash("sha256").update(match[2]).digest("base64") : "")
}

export * as WebUi from "./web-ui"
