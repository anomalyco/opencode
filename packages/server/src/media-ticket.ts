export * as MediaTicket from "./media-ticket"

import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { AbsolutePath } from "@opencode/core/schema"
import { MEDIA_TICKET_QUERY } from "@opencode/protocol/groups/media"
import type { HttpServerRequest } from "effect/http"
import type { ServerAuth } from "./auth"

/** The routes a ticket may cover, by the path Effect matched, so authorization and dispatch agree exactly. */
const ROUTE_TARGETS = new Map<string, ServerAuth.MediaTicketTarget["route"]>([
  ["/api/fs/read/*", "fs.read"],
  ["/api/experimental/blob/:blobID/content", "blob.content"],
  ["/api/experimental/media/:hash", "media.get"],
])

const BLOB_CONTENT_PATH = /^\/api\/experimental\/blob\/([^/]+)\/content$/
const MEDIA_HASH_PATH = /^\/api\/experimental\/media\/([0-9a-f]{64})$/
const FS_READ_PREFIX = "/api/fs/read/"

/**
 * Reads a relative media URL into the exact target it names, or nothing when it is not one of the media read routes.
 * Both minting and verification use this, so a ticket always covers the bytes the URL will actually request.
 */
export function parseMediaTicketUrl(rawUrl: string): ServerAuth.MediaTicketTarget | undefined {
  if (!rawUrl.startsWith("/") || rawUrl.startsWith("//")) return undefined
  if (/[\r\n\0]/.test(rawUrl)) return undefined
  const url = URL.parse(rawUrl, "http://localhost")
  if (!url || url.origin !== "http://localhost") return undefined

  if (url.pathname.startsWith(FS_READ_PREFIX)) {
    const rawPath = url.pathname.slice(FS_READ_PREFIX.length)
    if (rawPath.length === 0) return undefined
    const path = decodePath(rawPath)
    if (path === undefined) return undefined
    // Browser media elements cannot send x-opencode-directory, so fs.read URLs must carry location[directory] explicitly.
    const directory = url.searchParams.get("location[directory]")
    if (!directory) return undefined
    return { route: "fs.read", path, directory: canonicalDirectory(directory) }
  }

  const blob = BLOB_CONTENT_PATH.exec(url.pathname)
  if (blob) {
    const id = decodePath(blob[1])
    if (id === undefined || id.length === 0 || id.includes("/") || id.includes("\\") || id.includes(".."))
      return undefined
    return { route: "blob.content", id }
  }

  const media = MEDIA_HASH_PATH.exec(url.pathname)
  if (media) return { route: "media.get", hash: media[1] }

  return undefined
}

/** Whether an inbound GET/HEAD carries a query ticket for a media read route so outer dispatch lets authorization check it. */
export function hasMediaTicketRequest(request: HttpServerRequest.HttpServerRequest): boolean {
  if (request.method !== "GET" && request.method !== "HEAD") return false
  const url = URL.parse(request.url, "http://localhost")
  if (!url || !url.searchParams.get(MEDIA_TICKET_QUERY)) return false
  return parseMediaTicketUrl(request.url) !== undefined
}

/**
 * The target a ticket would need to authorize this request. Uses the path Effect matched rather than a raw URL prefix,
 * so a request can never be authorized for one route and dispatched to another, and only GET and HEAD can carry one.
 */
export function mediaTicketTargetFromRequest(
  routePath: string,
  request: HttpServerRequest.HttpServerRequest,
): ServerAuth.MediaTicketTarget | undefined {
  if (request.method !== "GET" && request.method !== "HEAD") return undefined
  const expected = ROUTE_TARGETS.get(routePath)
  if (expected === undefined) return undefined
  const target = parseMediaTicketUrl(request.url)
  if (target?.route !== expected) return undefined
  return target
}

function canonicalDirectory(directory: string) {
  return LocationServiceMap.canonical(Location.Ref.make({ directory: AbsolutePath.make(directory) })).directory
}

function decodePath(value: string) {
  try {
    return decodeURIComponent(value)
  } catch {
    return undefined
  }
}
