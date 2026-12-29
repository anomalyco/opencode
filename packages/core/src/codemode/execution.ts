export * as CodeModeExecution from "./execution.js"

import type { Context as ToolContext } from "@opencode/schema/tool"
import { Context, Effect } from "effect"

export type Row = {
  readonly tool: string
  readonly input: Record<string, string>
}

export type Track = <A, E, R>(row: Row, effect: Effect.Effect<A, E, R>) => Effect.Effect<A, E, R>

/** The `execute` call a Code Mode program runs under, so extensions can act for its session like a tool does. */
export class Service extends Context.Service<
  Service,
  ToolContext & { signal: AbortSignal; runID?: string; track?: Track }
>()("@opencode/CodeModeExecution") {}

/** Runs an extension handle's I/O with a progress row when the execute call records rows. */
export const track = <A, E, R>(row: Row, effect: Effect.Effect<A, E, R>) =>
  Effect.flatMap(Service, (execution) => (execution.track ? execution.track(row, effect) : effect))

// Returning the Effect inside a success hands the program a Promise instead of running it synchronously in the VM.
export const later =
  <Args extends ReadonlyArray<unknown>, A, E, R>(run: (...args: Args) => Effect.Effect<A, E, R>) =>
  (...args: Args) =>
    Effect.succeed(run(...args))
