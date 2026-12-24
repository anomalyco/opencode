export * as CodeModeApi from "./api.js"

import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Context, Effect, Layer } from "effect"

export interface Interface {
  readonly fetch: (request: Request) => Effect.Effect<Response, Error>
}

/** Sends a Code Mode `opencode://` request to this process's OpenCode API. The server provides the real one. */
export class Service extends Context.Service<Service, Interface>()("@opencode/CodeModeApi") {}

const failing = (message: string): Interface => ({ fetch: () => Effect.fail(new Error(message)) })

export const unavailable = failing("opencode:// URLs are unavailable in this environment.")

export const disabled = failing(
  'opencode:// URLs are off. In a local or dev build, enable them with OPENCODE_FLAGS=opencode_api or "experimental": { "opencode_api": true }.',
)

export const node = makeGlobalNode({
  service: Service,
  layer: Layer.succeed(Service, unavailable),
  deps: [],
})

export const origin = "http://opencode.local"

/**
 * The API path and query an `opencode:///api/...` URL names.
 * Only that form is accepted: no host (which keeps `opencode://<host>/` free for reaching another server later) and
 * nothing outside `/api/`.
 */
export function path(raw: string) {
  const rest = raw.slice("opencode://".length)
  // Parse under `http:` so normalization matches the `Request` sent to the server: `opencode:` is non-special in
  // WHATWG URL and keeps `\` literal, while `http:` turns `\` into `/` and collapses `..`. Reject `\` in the path (not
  // the query, which may hold Windows paths), and prepend `origin` so `opencode:////...` cannot supply a host.
  const parsed =
    raw.startsWith("opencode:///") && !rest.split(/[?#]/, 1)[0].includes("\\") ? URL.parse(`${origin}${rest}`) : null
  if (!parsed || parsed.origin !== origin || !parsed.pathname.startsWith("/api/"))
    return Effect.fail(
      new TypeError(`Invalid opencode URI "${raw}": use opencode:///api/..., for example "opencode:///api/session".`),
    )
  return Effect.succeed(`${parsed.pathname}${parsed.search}`)
}
