import { OpenCode, withMediaRefs, type MediaRequestOptions } from "@opencode/client/promise"
import type { ServerConnection } from "@/runtime/server/registry"
import { decode64 } from "@/runtime/persistence/base64"
import { machineFileURL } from "@opencode/util/path"
import { requestHeaders } from "./headers"

export function authTokenFromCredentials(input: { password: string }) {
  return btoa(`opencode:${input.password}`)
}

export function authFromToken(token: string | null) {
  const decoded = decode64(token ?? undefined)

  if (!decoded) return
  const separator = decoded.indexOf(":")

  if (separator === -1) return

  return {
    password: decoded.slice(separator + 1),
  }
}

/** `mediaRefs: false` reads stored media as inline bytes, for callers such as export that need self-contained messages. */
export type ServerRequestOptions = MediaRequestOptions

/** Request headers for a server: the generated Basic auth first, then the saved headers, which win on a clash. */
export function serverRequestHeaders(server: Pick<ServerConnection.HttpBase, "password" | "headers">) {
  const headers: Record<string, string> = server.password
    ? {
        Authorization: `Basic ${authTokenFromCredentials({
          password: server.password,
        })}`,
      }
    : {}

  // A saved header wins even when it differs only in case, so `authorization` replaces the Basic one instead of being
  // sent beside it.
  for (const [name, value] of requestHeaders(server.headers)) {
    for (const existing of Object.keys(headers)) {
      if (existing.toLowerCase() === name.toLowerCase()) delete headers[existing]
    }

    headers[name] = value
  }

  return headers
}

export function createApiForServer(input: { server: ServerConnection.HttpBase; fetch?: typeof globalThis.fetch }) {
  return withMediaRefs(
    OpenCode.make({
      baseUrl: input.server.url,
      fetch: input.fetch,
      headers: serverRequestHeaders(input.server),
    }),
  )
}

/**
 * The server's ranged read of one file, for media elements. They cannot send request headers, and a credential never
 * goes in a DOM URL, so a server that needs a password or custom headers has none: its media downloads through the API
 * instead. A machine file has a ticketed URL for that (see `machineFileStreamUrl`).
 */
export function fileStreamUrl(server: ServerConnection.HttpBase, input: { path: string; directory: string }) {
  if (server.password || server.headers?.some((header) => header.name.trim())) return

  const url = new URL(
    `api/fs/read/${input.path.split("/").map(encodeURIComponent).join("/")}`,
    server.url.endsWith("/") ? server.url : `${server.url}/`,
  )

  url.searchParams.set("location[directory]", input.directory)

  return url.href
}

/**
 * The ranged read of a file on a paired machine, for media elements; none with a password or custom headers, as
 * `fileStreamUrl`. A server with a password issues a URL carrying a ticket for that one path instead
 * (`machine.file.ticket`).
 */
export function machineFileStreamUrl(server: ServerConnection.HttpBase, path: string) {
  if (server.password || server.headers?.some((header) => header.name.trim())) return

  return machineFileURL(server.url, path)
}

/** A server-relative URL the server returned, such as a ticketed machine file read, under the server's base path. */
export function serverRelativeUrl(server: ServerConnection.HttpBase, path: string) {
  return new URL(path.replace(/^\/+/, ""), server.url.endsWith("/") ? server.url : `${server.url}/`).href
}

export type ServerApi = ReturnType<typeof createApiForServer>
