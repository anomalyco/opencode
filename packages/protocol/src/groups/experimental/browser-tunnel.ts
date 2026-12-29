/**
 * Internal/experimental remote browser tunnel routes (not a locked-in stable API).
 * Experimental: may change without compatibility guarantees.
 */
import { Schema } from "effect"
import { HttpApiEndpoint, HttpApiSchema, OpenApi } from "effect/http-api"
import { ForbiddenError, ServiceUnavailableError } from "../../errors.js"
import { isWebSocketUpgrade } from "../machine.js"
import { PTY_CONNECT_TOKEN_HEADER, PTY_CONNECT_TOKEN_HEADER_VALUE } from "../pty.js"

export const BROWSER_TUNNEL_PATH = "/api/experimental/browser/tunnel"
export const BROWSER_TUNNEL_TOKEN_PATH = "/api/experimental/browser/tunnel/token"
export const BROWSER_TUNNEL_GRANT_PATH = "/api/experimental/browser/tunnel/grant"
export const BROWSER_TUNNEL_TICKET_HEADER = "x-opencode-browser-ticket"
export const BROWSER_TUNNEL_CONNECTION_HEADER = "x-opencode-browser-connection"
export const BROWSER_TUNNEL_PROTOCOL_HEADER = "x-opencode-browser-protocol"
export const BROWSER_TUNNEL_PROTOCOL_VERSION = 1 as const

const ConnectionID = Schema.String.check(
  Schema.isMinLength(1),
  Schema.isMaxLength(128),
  Schema.isPattern(/^[a-zA-Z0-9._:-]+$/),
)

const PortNumber = Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 65_535 }))

export const BrowserTunnelTarget = Schema.Struct({
  host: Schema.String.check(Schema.isMinLength(1), Schema.isMaxLength(253), Schema.isPattern(/^[a-zA-Z0-9._:%-]+$/u)),
  port: PortNumber,
}).annotate({ identifier: "BrowserTunnel.Target" })

export const BrowserTunnelToken = Schema.Struct({
  ticket: Schema.String,
  expiresIn: Schema.Int,
  protocol: Schema.Literal(BROWSER_TUNNEL_PROTOCOL_VERSION),
  path: Schema.Literal(BROWSER_TUNNEL_PATH),
}).annotate({ identifier: "BrowserTunnel.Token" })

/**
 * Whether a request targets the browser stream tunnel upgrade with a non-empty ticket header.
 * Compares the raw request path before any query string so URL normalization cannot alias another route.
 */
export function hasBrowserTunnelUpgrade(request: {
  readonly method: string
  readonly url: string
  readonly headers: Readonly<Record<string, string | undefined>>
}) {
  return (
    request.url.split("?", 1)[0] === BROWSER_TUNNEL_PATH &&
    isWebSocketUpgrade(request) &&
    !!request.headers[BROWSER_TUNNEL_TICKET_HEADER]?.trim()
  )
}

/** Lives in the `server.experimental` group (see `groups/experimental.ts`). */
export const BrowserTunnelTokenEndpoint = HttpApiEndpoint.post("browser.tunnelToken", BROWSER_TUNNEL_TOKEN_PATH, {
  headers: Schema.Struct({
    [PTY_CONNECT_TOKEN_HEADER]: Schema.optional(Schema.String).annotateKey({
      description: `Must be ${PTY_CONNECT_TOKEN_HEADER_VALUE}; requests without it are refused.`,
    }),
  }),
  payload: Schema.Struct({
    connectionID: ConnectionID.annotateKey({
      description: "Client-chosen identifier for one desktop browser tunnel connection on this server.",
    }),
    protocol: Schema.Literal(BROWSER_TUNNEL_PROTOCOL_VERSION).annotateKey({
      description: "Binary stream tunnel protocol version.",
    }),
  }),
  success: BrowserTunnelToken,
  error: [ForbiddenError, ServiceUnavailableError],
}).annotateMerge(
  OpenApi.annotations({
    identifier: "experimental.browser.tunnel.token",
    summary: "Create browser tunnel WebSocket token",
    description:
      "Create a short-lived, single-use, connection-bound ticket for opening a remote desktop browser binary stream tunnel WebSocket. Requires the browser_stream_tunnel flag and the x-opencode-ticket header. Experimental: may change without compatibility guarantees.",
    transform: (operation) => ({ ...operation, tags: ["experimental"] }),
  }),
)

/** Lives in the `server.experimental` group (see `groups/experimental.ts`). */
export const BrowserTunnelGrantEndpoint = HttpApiEndpoint.post("browser.tunnelGrant", BROWSER_TUNNEL_GRANT_PATH, {
  payload: Schema.Struct({
    connectionID: ConnectionID.annotateKey({
      description: "Active or pending browser tunnel connection to grant the target to.",
    }),
    target: BrowserTunnelTarget.annotateKey({
      description: "Private or custom-loopback preview host and port to authorize for this connection.",
    }),
    ports: Schema.optional(Schema.Array(PortNumber)).annotateKey({
      description: "Optional additional ports on the same host (for example HMR).",
    }),
  }),
  success: HttpApiSchema.NoContent,
  error: [ForbiddenError],
}).annotateMerge(
  OpenApi.annotations({
    identifier: "experimental.browser.tunnel.grant",
    summary: "Grant browser tunnel egress target",
    description:
      "Authorize an explicit private or custom-loopback preview host and port (plus optional extra ports) on one active or pending browser tunnel connection. Metadata hosts, reserved addresses, management ports, and the server's own port remain refused. Requires the browser_stream_tunnel flag. Experimental: may change without compatibility guarantees.",
    transform: (operation) => ({ ...operation, tags: ["experimental"] }),
  }),
)

/** Lives in the `server.experimental` group (see `groups/experimental.ts`). */
export const BrowserTunnelEndpoint = HttpApiEndpoint.get("browser.tunnel", BROWSER_TUNNEL_PATH, {
  success: Schema.Boolean,
  error: [ForbiddenError],
}).annotateMerge(
  OpenApi.annotations({
    identifier: "experimental.browser.tunnel",
    summary: "Open a browser binary stream tunnel",
    description:
      "Upgrade to a binary WebSocket carrying multiplexed TCP streams for one desktop browser tunnel connection. Requires a short-lived, single-use connection-bound ticket in the x-opencode-browser-ticket header minted via experimental.browser.tunnel.token, plus matching x-opencode-browser-connection and x-opencode-browser-protocol headers. Experimental: may change without compatibility guarantees.",
    transform: (operation) => ({ ...operation, "x-websocket": true, tags: ["experimental"] }),
  }),
)

export const BrowserTunnelEndpoints = [
  BrowserTunnelTokenEndpoint,
  BrowserTunnelGrantEndpoint,
  BrowserTunnelEndpoint,
] as const
