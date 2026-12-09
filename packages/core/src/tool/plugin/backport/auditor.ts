export * as AuditorTool from "./auditor.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import { Effect, Schema } from "effect"
import { AuditorAgent } from "../../../plugin/backport/auditor.js"

export const name = "auto_auditor_validate"

/** Define the AutoAuditor-only validation tool and its future input and result contracts. */
export const Plugin = {
  id: "opencode.tool.auditor",
  /** Register the validation placeholder and keep it visible only in AutoAuditor sessions. */
  effect: Effect.fn("AuditorTool.Plugin")(function* (ctx: Context) {
    yield* ctx.tool
      .transform((editor) => {
        editor.add({
          name,
          options: { codemode: false, permission: "shell" },
          description:
            "TODO: Validate AutoAuditor's generated regression tests in its assigned source copy using AutoEnv's Docker command. Not implemented yet.",
          input: Schema.Struct({
            worktree: Schema.String.check(Schema.isMinLength(1)).annotate({
              description: "Path to AutoAuditor's assigned source repository copy containing its regression tests.",
            }),
            command: Schema.String.check(Schema.isMinLength(1)).annotate({
              description: "Path to AutoEnv's source docker_command.sh supplied by Orchestrator.",
            }),
          }),
          output: Schema.Struct({ exitCode: Schema.NullOr(Schema.Number), diagnostics: Schema.String }),
          /** Enforce AutoAuditor ownership and report that test execution is pending implementation. */
          execute: (_input, context) =>
            Effect.gen(function* () {
              if (context.agent !== AuditorAgent.id)
                return yield* new ToolFailure({ message: "Use the AutoAuditor agent for this tool" })

              // TODO: Request shell permission and run the supplied Docker command from the source copy
              // after AutoEnv's environment patch is applied. Return the test exit code and diagnostics.
              return yield* new ToolFailure({ message: "AutoAuditor validation is not implemented yet" })
            }),
        })
      })
      .pipe(Effect.orDie)

    // Visibility filtering complements the execution-time agent check inside the handler.
    yield* ctx.session.hook("context", (event) =>
      Effect.sync(() => {
        if (event.agent !== AuditorAgent.id) delete event.tools[name]
      }),
    )
  }),
}
