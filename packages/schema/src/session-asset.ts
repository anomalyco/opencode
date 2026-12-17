export * as SessionAsset from "./session-asset.js"

import { Schema } from "effect"
import { BlobStore } from "./blob-store.js"
import { ephemeral, inventory } from "./event.js"
import { optional, PositiveInt } from "./schema.js"
import { SessionID } from "./session-id.js"
import { SessionMessage } from "./session-message.js"

export const Type = Schema.Literals(["image", "video", "audio", "document"]).annotate({
  identifier: "SessionAsset.Type",
  description:
    "document is a PDF, office, iWork, OpenDocument, EPUB, RTF or ZIP file. Text files, as Markdown, plain text and code, are not assets.",
})
export type Type = typeof Type.Type

export const Source = Schema.Literals(["user", "tool", "generated", "reply", "written"]).annotate({
  identifier: "SessionAsset.Source",
  description:
    "Where it came from: a user attachment (inline, or sent as a path), a tool's output (a file it returned, or a document the read tool read), an image or video generation, a file a finished reply names, or a file the write tool wrote.",
})
export type Source = typeof Source.Type

export interface Info extends Schema.Schema.Type<typeof Info> {}
export const Info = Schema.Struct({
  id: Schema.String.annotate({
    description:
      "Stable for the same message and slot: <messageID>:file:<index>, <messageID>:attachment:<index>, <messageID>:tool:<callID>:<index>, <messageID>:read:<callID>, <messageID>:generated:<index>, <messageID>:text:<part>:<index> (counted from 0 among the reply's text parts and the files each names) or <messageID>:written:<callID>. Nested read and written slots append :<index> for the call within execute.",
  }),
  sessionID: SessionID,
  messageID: SessionMessage.ID,
  callID: Schema.String.annotate({ description: "The tool call that produced it." }).pipe(optional),
  source: Source,
  type: Type,
  mime: Schema.String,
  name: Schema.String.pipe(optional),
  key: Schema.String.annotate({
    description:
      "The same for every appearance of one file: file:<environmentID>:<path> for a file on disk, sha256:<hex> for bytes with no file behind them.",
  }),
  blobID: BlobStore.ID.annotateKey({
    description: "The blob holding its bytes; read them from /api/experimental/blob/:blobID/content.",
  }).pipe(optional),
  path: Schema.String.annotate({
    description:
      "The file's absolute path in its environment. When both are set, the file is current and blobID holds the bytes as they were shown.",
  }).pipe(optional),
  environmentID: Schema.String.annotate({
    description: "Where path is: local for the server's own disk, or a workspace or paired machine ID.",
  }).pipe(optional),
  bytes: Schema.Finite.pipe(optional),
  size: BlobStore.Size.pipe(optional),
  durationMs: Schema.Finite.pipe(optional),
  text: Schema.String.annotate({
    description: "How a reply named the file, as written, so a client can place it under the text that names it.",
  }).pipe(optional),
  time: Schema.Struct({
    created: Schema.Finite.annotate({ description: "When the message that shows it was created." }),
    updated: Schema.Finite.annotate({ description: "When the index last changed this row." }),
  }).annotate({ identifier: "SessionAsset.Time" }),
}).annotate({ identifier: "SessionAsset.Info" })

export const Order = Schema.Literals(["asc", "desc"]).annotate({ identifier: "SessionAsset.Order" })
export type Order = typeof Order.Type

export const Counts = Schema.Struct({
  image: Schema.Finite,
  video: Schema.Finite,
  audio: Schema.Finite,
  document: Schema.Finite,
}).annotate({ identifier: "SessionAsset.Counts" })
export type Counts = typeof Counts.Type

export const ListCursor = Schema.String.check(Schema.isPattern(/^\d+\.\d+$/)).pipe(
  Schema.brand("SessionAsset.ListCursor"),
  Schema.annotate({
    identifier: "SessionAsset.ListCursor",
    description: "Opaque pagination cursor returned as cursor.next in the previous response.",
  }),
)
export type ListCursor = typeof ListCursor.Type

export interface ListInput {
  readonly type?: ReadonlyArray<Type>
  readonly order?: Order
  readonly counts?: boolean
  readonly source?: Source
  readonly messageID?: SessionMessage.ID
  readonly distinct?: boolean
  readonly limit?: typeof PositiveInt.Type
  readonly cursor?: ListCursor
}

const Base = { sessionID: SessionID }

const Added = ephemeral({ type: "session.asset.added", schema: { ...Base, asset: Info } })
const Updated = ephemeral({ type: "session.asset.updated", schema: { ...Base, asset: Info } })
const Removed = ephemeral({ type: "session.asset.removed", schema: { ...Base, assetID: Schema.String } })

export const Event = { Added, Updated, Removed, Definitions: inventory(Added, Updated, Removed) }
