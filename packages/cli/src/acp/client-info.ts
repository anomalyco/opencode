import type { Session } from "@opencode/schema/session"
import { Option, Schema } from "effect"

const key = "opencode.acp.clientInfo"

// ACP's InitializeRequest.clientInfo (protocolVersion 1) carries at least name and version.
const Stored = Schema.Struct({ name: Schema.String, version: Schema.String })
const decodeStored = Schema.decodeUnknownOption(Stored)

export interface ClientInfo extends Schema.Schema.Type<typeof Stored> {}

// Builds the metadata entry for session.create, or undefined when there is nothing to stamp.
export function metadata(info: ClientInfo | undefined) {
  if (info === undefined) return undefined
  return { [key]: { name: info.name, version: info.version } }
}

export function read(session: Pick<Session.Info, "metadata">): ClientInfo | undefined {
  return Option.getOrUndefined(decodeStored(session.metadata?.[key]))
}

export * as ACPClientInfo from "./client-info"
