import { Schema } from "effect"
import { descending } from "./identifier.js"
import { statics } from "./schema.js"

export const SessionID = Schema.String.check(Schema.isStartingWith("ses")).pipe(
  Schema.brand("SessionID"),
  Schema.annotate({ identifier: "Session.ID" }),
  statics((schema) => ({
    create: () => schema.make("ses_" + descending()),
    // Keep legacy IDs decodable; reject unsafe characters when creating new sessions.
    hasUnsafeCharacters: (id: string) => /[\s\p{Cc}]/u.test(id),
  })),
)
export type SessionID = typeof SessionID.Type
