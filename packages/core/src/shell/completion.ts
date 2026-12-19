export * as ShellCompletion from "./completion.js"

import { Schema } from "effect"
import { Session } from "@opencode/schema/session"
import { Bus } from "../bus.js"

/** A background shell command exited 0 without a timeout, signal or kill notice. */
export const Succeeded = Bus.ephemeral({
  type: "shell.background.succeeded",
  schema: { sessionID: Session.ID, command: Schema.String, output: Schema.String },
})
