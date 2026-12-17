export * as ShellCompletion from "./completion.js"

import { Schema } from "effect"
import { Session } from "@opencode/schema/session"
import { Bus } from "../bus.js"

/** A background shell command settled; `output` is present only when it completed. */
export const Ended = Bus.ephemeral({
  type: "shell.background.ended",
  schema: {
    sessionID: Session.ID,
    shellID: Schema.String,
    jobID: Schema.String,
    command: Schema.String,
    state: Schema.Literals(["completed", "error", "cancelled"]),
    output: Schema.optional(
      Schema.Struct({
        exitCode: Schema.NullOr(Schema.Number),
        output: Schema.String,
        timeout: Schema.optional(Schema.Boolean),
        signal: Schema.optional(Schema.String),
        killed: Schema.optional(Schema.Boolean),
      }),
    ),
  },
})
