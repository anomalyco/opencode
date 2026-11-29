export * as SessionOutcome from "./outcome.js"

import type { SessionError } from "@opencode/schema/session-error"
import { Cause, Data, Exit } from "effect"

export type InterruptReason = "user" | "shutdown"

export type Outcome = Data.TaggedEnum<{
  Succeeded: {}
  Failed: { readonly error: SessionError.Error }
  Interrupted: {}
  Shutdown: {}
}>
export const Outcome = Data.taggedEnum<Outcome>()

export type Reportable = Exclude<Outcome, { readonly _tag: "Shutdown" }>

export function fromExit<A, E>(
  exit: Exit.Exit<A, E>,
  failure: (cause: Cause.Cause<E>) => SessionError.Error,
  reason?: InterruptReason,
): Outcome {
  if (Exit.isSuccess(exit)) return Outcome.Succeeded()
  // A failure or defect wins when an Exit contains both a work failure and an interruption.
  if (!Cause.hasInterruptsOnly(exit.cause)) return Outcome.Failed({ error: failure(exit.cause) })
  return reason === "user" ? Outcome.Interrupted() : Outcome.Shutdown()
}
