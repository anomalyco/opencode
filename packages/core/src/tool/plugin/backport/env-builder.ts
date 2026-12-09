export * as EnvBuilderTool from "./env-builder.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import { Effect, Schema } from "effect"
import { EnvBuilderAgent } from "../../../plugin/backport/env-builder.js"

export const name = "auto_env_validate"

/** Define the AutoEnv-only validation tool for a source or target Docker environment. */
export const Plugin = {
  id: "opencode.tool.env-builder",
  /** Register the validation placeholder and keep it visible only in AutoEnv sessions. */
  effect: Effect.fn("EnvBuilderTool.Plugin")(function* (ctx: Context) {
    yield* ctx.tool
      .transform((editor) => {
        editor.add({
          name,
          options: { codemode: false, permission: "shell" },
          description:
            "TODO: Run AutoEnv's Docker command in its assigned source or target copy to validate the environment. Not implemented yet.",
          input: Schema.Struct({
            worktree: Schema.String.check(Schema.isMinLength(1)).annotate({
              description:
                "Path to AutoEnv's assigned source or target repository copy containing its environment setup.",
            }),
            command: Schema.String.check(Schema.isMinLength(1)).annotate({
              description: "Path to the docker_command.sh created by AutoEnv for this repository version.",
            }),
          }),
          output: Schema.Struct({ exitCode: Schema.NullOr(Schema.Number), diagnostics: Schema.String }),
          /** Enforce AutoEnv ownership and report that Docker execution is pending implementation. */
          execute: (_input, context) =>
            Effect.gen(function* () {
              if (context.agent !== EnvBuilderAgent.id)
                return yield* new ToolFailure({ message: "Use the AutoEnv agent for this tool" })

              // TODO: Request shell permission and execute the supplied Docker command from the assigned copy
              // to build and run its environment. Return the process exit code and diagnostics.
              return yield* new ToolFailure({ message: "AutoEnv validation is not implemented yet" })
            }),
        })
      })
      .pipe(Effect.orDie)

    // Visibility filtering complements the execution-time agent check inside the handler.
    yield* ctx.session.hook("context", (event) =>
      Effect.sync(() => {
        if (event.agent !== EnvBuilderAgent.id) delete event.tools[name]
      }),
    )
  }),
}
