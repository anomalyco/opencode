export * as SessionOutcome from "./outcome.js"

import type { SessionError } from "@opencode/schema/session-error"
import { Data } from "effect"

export type InterruptReason = "user" | "shutdown"

export type Outcome = Data.TaggedEnum<{
  Succeeded: {}
  Failed: { readonly error: SessionError.Error }
  Interrupted: {}
  Shutdown: {}
}>
export const Outcome = Data.taggedEnum<Outcome>()

export type Reportable = Exclude<Outcome, { readonly _tag: "Shutdown" }>
