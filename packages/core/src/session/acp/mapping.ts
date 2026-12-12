import { Provider } from "@opencode/schema/provider"
import { Schema } from "effect"
import type { SessionMessage } from "../message.js"

export const Mapping = Schema.Struct({
  sessionId: Schema.String,
  cursor: Schema.String,
})
export type Mapping = typeof Mapping.Type

export const Checkpoint = Schema.Struct({
  sessionId: Schema.String,
  openCodeSessionID: Schema.String,
  cwd: Schema.String,
  legacy: Schema.Boolean,
  prefix: Schema.String,
  reply: Schema.String,
  cursor: Schema.String,
})

export const backendOf = (message: SessionMessage.Assistant) => {
  const backend = message.native?.acpBackend ?? message.metadata?.acpBackend
  if (typeof backend === "string") return backend
  if (message.model.providerID === Provider.ID.antigravity && Schema.is(Checkpoint)(message.native?.acp))
    return Provider.ID.antigravity
}

export const mappingPrefix = (sessionID: string) => `acp:${JSON.stringify(sessionID)}:`
export const legacyMappingKey = (sessionID: string) => `${Provider.ID.antigravity}:${sessionID}`

// Kept outside the transcript so rewinding cannot make an older checkpoint current.
export const mappingKey = (sessionID: string, backend: string) =>
  backend === Provider.ID.antigravity ? legacyMappingKey(sessionID) : `${mappingPrefix(sessionID)}${backend}`
