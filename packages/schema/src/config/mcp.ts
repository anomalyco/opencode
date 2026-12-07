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
export const Server = Mcp.ServerConfig
export const Protocol = Mcp.Protocol
export type Protocol = Mcp.Protocol

export class Info extends Schema.Class<Info>("Config.MCP")({
  timeout: Timeout.pipe(optional),
  servers: Schema.Record(Schema.String, Server).pipe(optional),
  /**
   * Named sets of server names, in sidebar order. A group only groups the servers it lists; every server stays
   * configured on its own, so removing a group never changes what connects.
   */
  groups: Schema.Record(Schema.String, Schema.Array(Schema.String)).pipe(optional),
}) {}
