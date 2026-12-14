export * as SessionTransfer from "./session-transfer.js"

import { Schema } from "effect"
import { optional } from "./schema.js"
import { Session } from "./session.js"
import { SessionMessage } from "./session-message.js"

export interface Data extends Schema.Schema.Type<typeof Data> {}
export const Data = Schema.Struct({
  info: Session.Info,
  messages: Schema.Array(SessionMessage.Info),
  next: SessionMessage.ID.pipe(optional).annotateKey({
    description: "Pass as after to continue a paged export, even if this page contained no settled messages.",
  }),
  systemPrompts: Schema.Array(
    Schema.Struct({
      messageID: SessionMessage.ID,
      parts: Schema.Array(Schema.String),
    }),
  )
    .pipe(optional)
    .annotateKey({
      description:
        "Recorded system text parts at the first captured assistant message and each change, in order. Omitted from sanitized exports.",
    }),
}).annotate({ identifier: "SessionTransfer.Data" })
