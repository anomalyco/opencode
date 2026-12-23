export * as CrossSession from "./cross-session.js"

import { Permission } from "@opencode/schema/permission"
import type { Session } from "@opencode/schema/session"
import { Schema } from "effect"

const key = "$opencode_cross_session"
const decode = Schema.decodeUnknownSync(
  Schema.Struct({
    depth: Schema.Int.check(Schema.isGreaterThanOrEqualTo(0)),
    permissions: Schema.Array(Permission.Ruleset),
  }),
)

export function read(metadata: Session.Metadata | undefined) {
  const value = metadata?.[key]
  return value === undefined ? undefined : decode(value)
}

/** Keep each caller's ordered rules together so its allow exceptions stay local to that caller. */
export function create(session: Session.Info, agent: Permission.Ruleset, depth: number): Session.Metadata {
  return {
    [key]: {
      depth,
      permissions: [...(read(session.metadata)?.permissions ?? []), [...agent, ...(session.permissions ?? [])]],
    },
  }
}

/** Host metadata can be replaced independently of the session's inherited restrictions. */
export function preserve(metadata: Session.Metadata, previous: Session.Metadata | undefined): Session.Metadata {
  return previous?.[key] === undefined ? metadata : { ...metadata, [key]: previous[key] }
}
