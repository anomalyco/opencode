export * as ShellOutputTool from "./shell-output.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import { ID } from "@opencode/schema/shell"
import { Effect, Schema } from "effect"
import { NonNegativeInt } from "../../schema.js"
import { Shell } from "../../shell.js"

export const name = "shell_output"

export const Input = Schema.Struct({
  id: Schema.String.annotate({
    description: "The shell id from the call that started the command, while it runs or after it exits.",
  }),
  cursor: Schema.optionalKey(NonNegativeInt).annotate({
    description: "Byte offset to read from, such as the cursor of the previous page. Defaults to 0.",
  }),
  limit: Schema.optionalKey(NonNegativeInt).annotate({
    description: "Maximum number of bytes to return. Defaults to 65536.",
  }),
})

export const Output = Schema.Struct({
  output: Schema.String.annotate({ description: "The bytes captured since the cursor, as text." }),
  cursor: Schema.Number.annotate({
    description: "Absolute cursor after this page; pass it back to read the next page.",
  }),
  size: Schema.Number.annotate({ description: "Total bytes captured so far." }),
  truncated: Schema.Boolean.annotate({ description: "Whether this page stopped at the byte limit." }),
  status: Schema.String.annotate({ description: "The command's status: running, exited, timeout or killed." }),
  command: Schema.String.annotate({ description: "The command being read." }),
  exit: Schema.optionalKey(Schema.Number).annotate({ description: "The exit code, once the command has ended." }),
})
export type Output = typeof Output.Type

export const Plugin = {
  id: "opencode.tool.shell_output",
  effect: Effect.fn("ShellOutputTool.Plugin")(function* (ctx: Context) {
    const shells = yield* Shell.Service

    yield* ctx.tool
      .transform((editor) => {
        editor.add({
          name,
          description:
            "Read a shell command's captured output, including one still running in the background. Page through it with the cursor: pass the previous page's cursor back to read the next page. The result says whether the command is still running.",
          input: Input,
          output: Output,
          options: { codemode: true },
          execute: (input, _context) =>
            Effect.gen(function* () {
              const id = ID.make(input.id)
              const gone = () =>
                new ToolFailure({
                  message: `Shell ${input.id} is no longer available. It may have been lost with the process daemon that ran it.`,
                })
              const info = yield* shells.get(id).pipe(Effect.mapError(gone))
              const page = yield* shells
                .output(id, {
                  ...(input.cursor !== undefined ? { cursor: input.cursor } : {}),
                  ...(input.limit !== undefined ? { limit: input.limit } : {}),
                })
                .pipe(Effect.mapError(gone))
              const caught = page.cursor >= page.size
              return {
                output: {
                  output: page.output,
                  cursor: page.cursor,
                  size: page.size,
                  truncated: page.truncated,
                  status: info.status,
                  command: info.command,
                  ...(info.exit !== undefined ? { exit: info.exit } : {}),
                },
                content:
                  `Shell ${input.id} (${info.status}): ${page.output.length} byte(s) from cursor ${input.cursor ?? 0}.` +
                  (caught
                    ? page.size > 0
                      ? " Fully caught up."
                      : " Nothing captured yet."
                    : ` More output is available; pass cursor ${page.cursor} to read the next page.`),
              }
            }),
        })
      })
      .pipe(Effect.orDie)
  }),
}