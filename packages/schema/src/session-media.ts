export * as SessionMedia from "./session-media.js"

import { Schema } from "effect"
import { optional } from "./schema.js"
import { SessionMessage } from "./session-message.js"

export interface Item extends Schema.Schema.Type<typeof Item> {}
export const Item = Schema.Struct({
  id: Schema.String.annotate({
    description:
      "Stable for the same message and position: <messageID>:file:<index>, <messageID>:tool:<callID>:<index>, <messageID>:text:<part>:<mention> or <messageID>:generated.",
  }),
  messageID: SessionMessage.ID,
  kind: Schema.Literals(["image", "video"]),
  mime: Schema.String,
  name: Schema.String.pipe(optional),
  uri: Schema.String.annotate({
    description:
      "A media:<sha256> ref or a file:// URL on the server. Omitted for inline files: read them from the message, or from session.inbox.list while pending.",
  }).pipe(optional),
  source: Schema.String.annotate({
    description: "The file:// URL an attachment was read from.",
  }).pipe(optional),
  contentHash: Schema.String.annotate({
    description: "The lowercase hex SHA-256 of an inline file's bytes, the hash a media: ref would name.",
  }).pipe(optional),
  pending: Schema.Boolean.annotate({
    description: "True for a steered prompt the session has not delivered yet, so it is still in session.inbox.list.",
  }).pipe(optional),
}).annotate({ identifier: "SessionMedia.Item" })
