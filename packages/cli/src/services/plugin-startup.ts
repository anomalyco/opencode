import type { OpenCodeClient } from "@opencode/client"
import { EOL } from "node:os"
import { Duration, Effect, Schedule, Schema } from "effect"

export class PluginsNotLoadedError extends Schema.TaggedError<PluginsNotLoadedError>()("PluginsNotLoadedError", {
  directory: Schema.String,
  timeout: Schema.String,
}) {
  override get message() {
    return `No plugins were active in ${this.directory} after ${this.timeout}, so the result would be incomplete`
  }
}

// Catalog reads return whatever is loaded, and a cold Location lists no plugins until its first activation.
// One-shot commands read once and exit, so they give that first activation a moment before reading, and fail rather
// than print a result from a Location with nothing active yet. This only detects the cold case: once anything is
// active (local plugins apply before package installs finish), the list is non-empty and the wait ends.
export const waitForPlugins = (client: OpenCodeClient, directory?: string, timeout: Duration.Input = "5 seconds") =>
  Effect.tryPromise((signal) => client.plugin.list(directory ? { location: { directory } } : {}, { signal })).pipe(
    Effect.repeat({
      until: (plugins) => plugins.data.length > 0,
      schedule: Schedule.spaced("25 millis").pipe(Schedule.upTo({ duration: timeout })),
    }),
    // A failed request is left to the read that follows, which reports it.
    Effect.orElseSucceed(() => undefined),
    Effect.flatMap((plugins) =>
      plugins && plugins.data.length === 0
        ? Effect.fail(
            new PluginsNotLoadedError({
              directory: directory ?? "the default location",
              timeout: Duration.format(Duration.fromInputUnsafe(timeout)),
            }),
          )
        : Effect.void,
    ),
  )

// For commands that print a catalog for scripts: report the timeout on stderr and exit non-zero instead of printing.
export const reportPluginsNotLoaded = (error: PluginsNotLoadedError) =>
  Effect.sync(() => {
    process.stderr.write(error.message + EOL)
    process.exitCode = 1
  })
