import type { OpenCodeClient } from "@opencode/client"
import { EOL } from "node:os"
import { Effect, Schedule, Schema } from "effect"

export class PluginsNotLoadedError extends Schema.TaggedError<PluginsNotLoadedError>()("PluginsNotLoadedError", {
  directory: Schema.String,
}) {
  override get message() {
    return `Plugins did not finish loading in ${this.directory} within 5 seconds, so the result would be incomplete`
  }
}

// Catalog reads return whatever is loaded, and a cold Location lists no plugins until its first activation.
// One-shot commands read once and exit, so they give that activation a moment before reading, and fail rather than
// print a partial result when it doesn't finish in time.
export const waitForPlugins = (client: OpenCodeClient, directory: string) =>
  Effect.tryPromise((signal) => client.plugin.list({ location: { directory } }, { signal })).pipe(
    Effect.repeat({
      until: (plugins) => plugins.data.length > 0,
      schedule: Schedule.spaced("25 millis").pipe(Schedule.upTo({ duration: "5 seconds" })),
    }),
    // A failed request is left to the read that follows, which reports it.
    Effect.catch(() => Effect.succeed(undefined)),
    Effect.flatMap((plugins) =>
      plugins && plugins.data.length === 0 ? Effect.fail(new PluginsNotLoadedError({ directory })) : Effect.void,
    ),
  )

// For commands that print a catalog for scripts: report the timeout on stderr and exit non-zero instead of printing.
export const reportPluginsNotLoaded = (error: PluginsNotLoadedError) =>
  Effect.sync(() => {
    process.stderr.write(error.message + EOL)
    process.exitCode = 1
  })
