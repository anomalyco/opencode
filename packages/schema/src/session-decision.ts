export * as SessionDecision from "./session-decision.js"

import { Option, Schema } from "effect"
import type { SessionMetadata } from "./session-metadata.js"

/**
 * A host convention, not a core concept: clients read `metadata.decisionInbox` to list a session as a decision a
 * person answers, as the "Done for you" digest, or to hide an agent's own long-running session from session lists.
 * Core stores it like any other metadata. See `specs/decision-inbox.md`.
 */
export const KEY = "decisionInbox"

export const Choice = Schema.Struct({
  label: Schema.String,
  /** Sent into the session as the person's reply. Defaults to the label. */
  reply: Schema.String.pipe(Schema.optional),
}).annotate({ identifier: "SessionDecision.Choice" })
export type Choice = typeof Choice.Type

export const Link = Schema.Struct({ label: Schema.String, url: Schema.String }).annotate({
  identifier: "SessionDecision.Link",
})
export type Link = typeof Link.Type

export const Status = Schema.Literals(["open", "answered", "snoozed"])
export type Status = typeof Status.Type

export const Decision = Schema.Struct({
  kind: Schema.Literal("decision"),
  /** Higher comes first. */
  priority: Schema.Finite,
  /** Omitted means open. */
  status: Status.pipe(Schema.optional),
  /** What needs doing, in one line. */
  summary: Schema.String.pipe(Schema.optional),
  recommendation: Schema.String.pipe(Schema.optional),
  // Mutable, so a decoded item can go back into a client's session metadata, which takes mutable JSON.
  options: Schema.mutable(Schema.Array(Choice)).pipe(Schema.optional),
  links: Schema.mutable(Schema.Array(Link)).pipe(Schema.optional),
  /** Epoch milliseconds a snoozed item comes back. */
  snoozedUntil: Schema.Finite.pipe(Schema.optional),
  /** The option the person picked, by position, once answered. */
  answer: Schema.Finite.pipe(Schema.optional),
}).annotate({ identifier: "SessionDecision.Decision" })
export type Decision = typeof Decision.Type

/** The pinned "Done for you" item: what agents finished without needing a decision. */
export const Digest = Schema.Struct({
  kind: Schema.Literal("digest"),
  summary: Schema.String.pipe(Schema.optional),
  links: Schema.mutable(Schema.Array(Link)).pipe(Schema.optional),
}).annotate({ identifier: "SessionDecision.Digest" })
export type Digest = typeof Digest.Type

/** A lead or overseer agent's own session, which session lists hide. */
export const Agent = Schema.Struct({ kind: Schema.Literal("agent") }).annotate({
  identifier: "SessionDecision.Agent",
})
export type Agent = typeof Agent.Type

export const Info = Schema.Union([Decision, Digest, Agent]).annotate({ identifier: "SessionDecision.Info" })
export type Info = typeof Info.Type

const decode = Schema.decodeUnknownOption(Info)

/** The session's decision inbox entry, or undefined when it has none or it does not match the convention. */
export function read(metadata: SessionMetadata | undefined) {
  return Option.getOrUndefined(decode(metadata?.[KEY]))
}

/** Open, or snoozed until a time that has passed. */
export function pending(decision: Decision, now: number) {
  if (decision.status === "answered") return false
  if (decision.status === "snoozed") return decision.snoozedUntil !== undefined && decision.snoozedUntil <= now
  return true
}
