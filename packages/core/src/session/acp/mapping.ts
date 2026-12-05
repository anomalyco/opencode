import { Schema } from "effect"

export const Mapping = Schema.Struct({
  sessionId: Schema.String,
  cursor: Schema.String,
})
export type Mapping = typeof Mapping.Type

// Kept outside the transcript so rewinding cannot make an older checkpoint current.
export const mappingKey = (sessionID: string) => `antigravity:${sessionID}`
