export * as SessionTab from "./session-tab.js"

import { Schema } from "effect"
import { Rpc } from "./rpc.js"
import { optional } from "./schema.js"

/**
 * The tab tools' RPC. `tools.opencode.tab.open`, `tools.opencode.tab.close` and `tools.opencode.session.create` emit
 * `open` and `close` in the calling Session's Location; every connected desktop window and TUI that shows tabs acts
 * on them, then answers through `opened` or `closed` in the event's Location. The schemas are Standard Schemas too,
 * so Promise clients can call it.
 */
export const Definition = Rpc.define({
  id: "opencode.tabs",
  methods: {
    /** A client opened the requested tab, or `error` says why it could not. */
    opened: {
      input: Schema.toStandardSchemaV1(Schema.Struct({ requestID: Schema.String, error: optional(Schema.String) })),
      output: Schema.toStandardSchemaV1(Schema.Null),
    },
    /** A client closed the requested tab. A client without one sends nothing. */
    closed: {
      input: Schema.toStandardSchemaV1(Schema.Struct({ requestID: Schema.String })),
      output: Schema.toStandardSchemaV1(Schema.Null),
    },
  },
  events: {
    /** Open the Session as a tab, in the background unless `focus` is true. */
    open: {
      schema: Schema.toStandardSchemaV1(
        Schema.Struct({ requestID: Schema.String, sessionID: Schema.String, focus: Schema.Boolean }),
      ),
    },
    /** Close the Session's tab. The conversation and any running agent stay. */
    close: {
      schema: Schema.toStandardSchemaV1(Schema.Struct({ requestID: Schema.String, sessionID: Schema.String })),
    },
  },
})
