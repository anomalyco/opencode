export * as ConfigMCP from "./mcp.js"

import { Schema } from "effect"
import { Mcp } from "../mcp.js"
import { optional } from "../schema.js"

export const Timeout = Mcp.TimeoutConfig
export type Timeout = Mcp.TimeoutConfig
export const Local = Mcp.LocalConfig
export type Local = Mcp.LocalConfig
export const OAuth = Mcp.OAuthConfig
export type OAuth = Mcp.OAuthConfig
export const Remote = Mcp.RemoteConfig
export type Remote = Mcp.RemoteConfig
export const Disabled = Schema.Struct({
  disabled: Schema.Literal(true),
})
export const Server = Mcp.ServerConfig
// Keep Server first so full entries with `disabled: true` do not match Disabled and drop their fields.
export const Entry = Schema.Union([Server, Disabled])
export const Protocol = Mcp.Protocol
export type Protocol = Mcp.Protocol
export const Tls = Mcp.Tls
export type Tls = Mcp.Tls

export class Info extends Schema.Class<Info>("Config.MCP")({
  timeout: Timeout.pipe(optional),
  servers: Schema.Record(Schema.String, Entry).pipe(optional),
}) {}
