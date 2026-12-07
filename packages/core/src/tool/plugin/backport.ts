export * as BackportTool from "./backport.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { AppProcess } from "@opencode/util/process"
import { Effect, Schema } from "effect"
import { createHash, randomUUID } from "node:crypto"
import path from "node:path"
import { KeyedMutex } from "../../effect/keyed-mutex.js"
import { Flag } from "../../flag.js"
import { Permission } from "../../permission.js"
import { BackportWorkflow } from "../../plugin/orchestrator/backport-workflow.js"
import { OrchestratorAgent } from "../../plugin/orchestrator/orchestrator.js"

const action = "backport"
const Commit = Schema.String.check(Schema.isPattern(/^(?:[0-9a-f]{40}|[0-9a-f]{64})$/i))
const RunID = Schema.String.check(Schema.isPattern(/^[0-9a-f-]{36}$/))
const Command = Schema.NonEmptyArray(Schema.String).annotate({
  description:
    'Executable followed by arguments, such as ["go", "test", "./pkg/example"]. Use a repository check, without shell syntax.',
})
const prepare = "backport_prepare"
const apply = "backport_apply"
const validate = "backport_validate"
const Validation = Schema.Struct({
  status: Schema.Literals([
    "needs_environment",
    "needs_review",
    "checkout_changed",
    "baseline_checked",
    "needs_tests",
    "validated",
  ]),
  finalPatch: Schema.optionalKey(Schema.String),
  checks: Schema.Array(
    Schema.Struct({
      phase: Schema.Literals(["build", "test"]),
      command: Command,
      exitCode: Schema.NullOr(Schema.Number),
      diagnostics: Schema.String,
    }),
  ),
})

export const Plugin = {
  id: "opencode.tool.backport",
  effect: Effect.fn("BackportTool.Plugin")(function* (ctx: Context) {
    const flags = yield* Flag.Service
    if (!(yield* flags.enabled("orchestrator"))) return
    const processes = yield* AppProcess.Service
    const fs = yield* FSUtil.Service
    const global = yield* Global.Service
    const permission = yield* Permission.Service
    const workflow = BackportWorkflow.make(processes, fs)
    const locks = KeyedMutex.makeUnsafe<string>()

    // A run ID can only resolve to a checkout owned by the calling session.
    const directory = (sessionID: string, runID: string) =>
      path.join(global.tmp, "backport", createHash("sha256").update(sessionID).digest("hex"), runID)
    const authorize = (context: Parameters<typeof Permission.invocation>[0], resource: string) =>
      context.agent !== OrchestratorAgent.id
        ? Effect.fail(new ToolFailure({ message: "Use the Orchestrator agent for backport tools" }))
        : permission.assert({ action, resources: [resource], save: [resource], ...Permission.invocation(context) })
    const result = <A extends object>(output: A) => ({ output, content: JSON.stringify(output), metadata: {} })
    const failed = (error: Error) => new ToolFailure({ message: error.message, error })

    yield* ctx.tool
      .transform((editor) => {
        editor.add({
          name: prepare,
          options: { codemode: false, permission: action },
          description:
            "Clone a repository into an isolated target checkout and extract the original patch. Requires repository and exact source-before, source-after, and target commit IDs.",
          input: Schema.Struct({
            repository: Schema.String.check(Schema.isMinLength(1)),
            sourceBefore: Commit,
            sourceAfter: Commit,
            target: Commit,
          }),
          output: Schema.Struct({
            runID: RunID,
            status: Schema.Literal("needs_environment"),
            worktree: Schema.String,
            sourceBefore: Commit,
            sourceAfter: Commit,
            target: Commit,
            originalPatch: Schema.String,
            files: Schema.Array(Schema.String),
            sourceMessage: Schema.String,
          }),
          execute: (input, context) =>
            Effect.gen(function* () {
              const repository = BackportWorkflow.repository(input.repository, ctx.location.directory)
              if (!repository)
                return yield* new ToolFailure({
                  message: "Supply a local Git path or an HTTPS repository URL without credentials",
                })
              yield* authorize(context, repository)
              yield* permission.assert({
                action: path.isAbsolute(repository) ? "external_directory" : "webfetch",
                resources: [repository],
                save: [repository],
                ...Permission.invocation(context),
              })
              const runID = randomUUID()
              const output = yield* workflow.prepare(directory(context.sessionID, runID), { ...input, repository })
              return result({ runID, ...output })
            }).pipe(Effect.mapError(failed)),
        })

        editor.add({
          name: apply,
          options: { codemode: false, permission: action },
          description:
            "Apply the original source patch to the clean target checkout after environment preparation. Returns needs_patch on a conflict.",
          input: Schema.Struct({ runID: RunID }),
          output: Schema.Struct({
            status: Schema.Literals(["needs_patch", "applied"]),
            worktree: Schema.String,
            diagnostics: Schema.optionalKey(Schema.String),
          }),
          execute: (input, context) =>
            Effect.gen(function* () {
              const run = directory(context.sessionID, input.runID)
              yield* authorize(context, run)
              return result(yield* locks.withLock(run)(workflow.apply(run)))
            }).pipe(Effect.mapError(failed)),
        })

        editor.add({
          name: validate,
          options: { codemode: false, permission: action },
          description:
            "Run the target repository's build and tests on an isolated candidate or clean baseline. Exports a final patch only for a candidate with passing tests.",
          input: Schema.Struct({
            runID: RunID,
            baseline: Schema.Boolean,
            build: Schema.optionalKey(Command),
            test: Schema.optionalKey(Command),
          }),
          output: Validation,
          execute: (input, context) =>
            Effect.gen(function* () {
              const run = directory(context.sessionID, input.runID)
              yield* authorize(context, run)
              const commands = [input.build, input.test].flatMap((command) => (command ? [command.join(" ")] : []))
              if (commands.length)
                yield* permission.assert({ action: "shell", resources: commands, ...Permission.invocation(context) })
              return result(yield* locks.withLock(run)(workflow.validate(run, input)))
            }).pipe(Effect.mapError(failed)),
        })
      })
      .pipe(Effect.orDie)

    yield* ctx.session.hook("context", (event) =>
      Effect.sync(() => {
        if (event.agent === OrchestratorAgent.id) return
        delete event.tools[prepare]
        delete event.tools[apply]
        delete event.tools[validate]
      }),
    )
  }),
}
