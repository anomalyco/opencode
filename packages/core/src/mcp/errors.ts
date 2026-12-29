export * as McpError from "./errors.js"

import { Schema } from "effect"

// Kept free of the MCP SDK so modules that load at startup can match these errors without loading it.

export const toError = (error: unknown) => (error instanceof Error ? error : new Error(String(error)))

export class NeedsAuthError extends Schema.TaggedError<NeedsAuthError>()("MCP.NeedsAuthError", {
  server: Schema.String,
  message: Schema.String,
}) {}

/** A server's config can't be used as written, so it is never connected or offered for sign-in. */
export class InvalidConfigError extends Schema.TaggedError<InvalidConfigError>()("MCP.InvalidConfigError", {
  server: Schema.String,
  message: Schema.String,
}) {}

export class ConnectError extends Schema.TaggedError<ConnectError>()("MCP.ConnectError", {
  server: Schema.String,
  message: Schema.String,
  /**
   * Why connecting the same way again would fail the same way: `answered`, the server was reached but refused or broke
   * the handshake, so only different connect options might succeed; `missing`, the server isn't there (a local
   * command that doesn't exist, or a URL that answers 404 or 410).
   */
  refusal: Schema.optional(Schema.Literals(["answered", "missing"])),
}) {}

/** A legacy Streamable HTTP server no longer recognizes this connection's session; the lifecycle reconnects. */
export class SessionExpiredError extends Schema.TaggedError<SessionExpiredError>()("MCP.SessionExpiredError", {
  server: Schema.String,
}) {
  override get message() {
    return `MCP server session expired: ${this.server}`
  }
}

/**
 * A request still in flight when the reconnect after a session expiry closed its client. It had been sent, so unlike an
 * expiry the server may have acted on it.
 */
export class RequestInterruptedError extends Schema.TaggedError<RequestInterruptedError>()(
  "MCP.RequestInterruptedError",
  { server: Schema.String },
) {
  override get message() {
    return `MCP request to ${this.server} was interrupted when the connection was replaced`
  }
}

/**
 * A request whose response stream ended before its reply arrived, and which could not be resumed. It had been sent, so
 * the server may have acted on it, and another connection would not get the reply either.
 */
export class ReplyLostError extends Schema.TaggedError<ReplyLostError>()("MCP.ReplyLostError", {
  server: Schema.String,
}) {
  override get message() {
    return `MCP request to ${this.server} lost its reply: the response stream ended and could not be resumed`
  }
}

/** A skill file the server served doesn't match its entry: not listed, or a different size, digest or frontmatter. */
export class SkillMismatchError extends Schema.TaggedError<SkillMismatchError>()("McpClient.SkillMismatchError", {
  uri: Schema.String,
  check: Schema.Literals(["unlisted", "size", "digest", "frontmatter"]),
  message: Schema.String,
}) {}
