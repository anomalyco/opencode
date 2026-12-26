export * as CodeModeExecution from "./execution.js"

import type { Context as ToolContext } from "@opencode/schema/tool"
import { Context, Effect } from "effect"

/** The `execute` call a Code Mode program runs under, so extensions can act for its session like a tool does. */
export class Service extends Context.Service<Service, ToolContext & { signal: AbortSignal; runID?: string }>()(
  "@opencode/CodeModeExecution",
) {}

// Returning the Effect inside a success hands the program a Promise instead of running it synchronously in the VM.
export const later =
  <Args extends ReadonlyArray<unknown>, A, E, R>(run: (...args: Args) => Effect.Effect<A, E, R>) =>
  (...args: Args) =>
    Effect.succeed(run(...args))
