export * as MessageOrigin from "./message-origin.js"

import { Option, Schema } from "effect"
import { NonNegativeInt, optional } from "./schema.js"
import { SessionID } from "./session-id.js"

/**
 * The `metadata` key a message's origin is stored under. Experimental and additive: every row written before it
 * carries no origin, and a client that does not read it still sees the message as the user's own.
 */
export const Key = "origin" as const

/** A message another Session sent into this one, such as a parent prompting its subagent. */
export interface Session extends Schema.Schema.Type<typeof Session> {}
export const Session = Schema.Struct({ type: Schema.tag("session"), sessionID: SessionID }).annotate({
  identifier: "Message.Origin.Session",
})

/** A prompt an Automation sent while its user was away. */
export interface Automation extends Schema.Schema.Type<typeof Automation> {}
export const Automation = Schema.Struct({
  type: Schema.tag("automation"),
  automationID: Schema.String,
  /** Which run sent it, counting from one. */
  run: optional(NonNegativeInt),
}).annotate({ identifier: "Message.Origin.Automation" })

/** Words the user spoke, with the transcript they were read from when a client still has it. */
export interface Voice extends Schema.Schema.Type<typeof Voice> {}
export const Voice = Schema.Struct({
  type: Schema.tag("voice"),
  label: optional(Schema.String),
  transcript: optional(Schema.String),
}).annotate({ identifier: "Message.Origin.Voice" })

/** Input that came from outside this machine, such as a watched thread waking the Session. */
export interface External extends Schema.Schema.Type<typeof External> {}
export const External = Schema.Struct({
  type: Schema.tag("external"),
  label: Schema.String,
  /** Not always safe to link: pass it through {@link safeUrl} first. */
  url: optional(Schema.String),
}).annotate({ identifier: "Message.Origin.External" })

export const Origin = Schema.Union([Session, Automation, Voice, External]).pipe(
  Schema.toTaggedUnion("type"),
  Schema.annotate({ identifier: "Message.Origin" }),
)
export type Origin = typeof Origin.Type

/** The `metadata.automation` marker written before origins existed, read only so old rows render cleanly. */
const LegacyAutomation = Schema.Struct({ id: Schema.String, run: optional(NonNegativeInt) })

const decodeOrigin = Schema.decodeUnknownOption(Origin)
const decodeLegacyAutomation = Schema.decodeUnknownOption(LegacyAutomation)

/**
 * The {@link Origin} `metadata` describes, or `undefined` when it carries none. Reads `metadata.origin` first and
 * falls back to the legacy `metadata.automation` marker, so a Session written before origins existed needs no
 * migration. Malformed input reads as no origin rather than throwing.
 */
export const read = (metadata: Record<string, unknown> | undefined): Origin | undefined => {
  if (metadata === undefined) return undefined
  const origin = Option.getOrUndefined(decodeOrigin(metadata[Key]))
  if (origin !== undefined) return origin
  const legacy = Option.getOrUndefined(decodeLegacyAutomation(metadata.automation))
  if (legacy === undefined) return undefined
  return { type: "automation", automationID: legacy.id, ...(legacy.run === undefined ? {} : { run: legacy.run }) }
}

/**
 * `url` when it is an absolute `http:` or `https:` address, so metadata can never make a link that runs script or
 * reads a local file; `undefined` for anything else, including relative paths and malformed input.
 */
export const safeUrl = (url: string | undefined): string | undefined => {
  if (url === undefined) return undefined
  try {
    const parsed = new URL(url)
    return parsed.protocol === "http:" || parsed.protocol === "https:" ? url : undefined
  } catch {
    return undefined
  }
}
