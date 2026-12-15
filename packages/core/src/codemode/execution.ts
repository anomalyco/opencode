export * as CodeModeExecution from "./execution.js"

import { Tool } from "@opencode/schema/tool"
import { Cause, Context, Deferred, Effect } from "effect"
import { Permission } from "../permission.js"

/** The `execute` call a Code Mode program runs under, so extensions can act for its session like a tool does. */
export class Service extends Context.Service<Service, Tool.Context & { signal: AbortSignal; runID?: string }>()(
  "@opencode/CodeModeExecution",
) {}

// A host call's failures normally become exceptions the script can catch. A permission decline must instead
// reach SessionModelRequest on the execute call itself. Interrupting the program also cleans up its other calls.
const Declined = Context.Reference<Deferred.Deferred<never> | undefined>("@opencode/CodeModeExecution/Declined", {
  defaultValue: () => undefined,
})

export const interruptOnDecline = <A, E, R>(program: Effect.Effect<A, E, R>) =>
  Effect.gen(function* () {
    const declined = yield* Deferred.make<never>()
    return yield* program.pipe(Effect.provideService(Declined, declined), Effect.raceFirst(Deferred.await(declined)))
  })

// Permission.assert raises a defect, but a Promise plugin may wrap it in a Tool.Error.
export const hostCall = <A, E, R>(call: Effect.Effect<A, E, R>) =>
  Effect.catchCause(call, (cause) => {
    const decline = cause.reasons
      .map((reason) => {
        if (Cause.isDieReason(reason)) return reason.defect
        if (Cause.isFailReason(reason) && reason.error instanceof Tool.Error) return reason.error.error
      })
      .find((error) => error instanceof Permission.DeclinedError)
    if (!decline) return Effect.failCause(cause)
    return Effect.flatMap(Declined, (declined) => {
      if (!declined) return Effect.failCause(cause)
      // Keep this call pending until the program stops so even a catch block cannot run another call.
      return Deferred.die(declined, decline).pipe(Effect.andThen(Effect.never))
    })
  })
