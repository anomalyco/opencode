export * as TextGenerateTool from "./text-generate.js"

import { AI, ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import { Clock, Effect, Result, Schema } from "effect"
import { Agent } from "../../agent.js"
import { Bus } from "../../bus.js"
import { CodeModeAgents } from "../../codemode/agents.js"
import { Generate } from "../../generate.js"
import { Model } from "../../model.js"
import { Permission } from "../../permission.js"
import { Session } from "../../session.js"
import { SessionContext } from "../../session/context.js"
import { SessionEvent } from "../../session/event.js"
import { toSessionError } from "../../session/to-session-error.js"
import { SessionUsage } from "../../session/usage.js"
import { toolFailure } from "../runtime.js"
import { resolveModelRef } from "./subagent.js"

export const name = "generate_text"
const SCHEMA_ATTEMPTS = 3

export const description =
  "Stateless model call (no tools or history). Returns text, or the validated value when schema is set."

export const Input = Schema.Struct({
  prompt: Schema.String.check(Schema.isMinLength(1)),
  system: Schema.optionalKey(Schema.String),
  schema: Schema.optionalKey(Schema.Record(Schema.String, Schema.Unknown)).annotate({
    description: "JSON Schema for the return value.",
  }),
  model: Schema.optionalKey(Schema.String).annotate({
    description:
      '"providerID/modelID[#variant]". Defaults to the session model; prefers low, minimal, then none without a variant.',
  }),
})

const CodeModeInput = Schema.Struct({
  ...Input.fields,
  metrics: Schema.optionalKey(Schema.Boolean).annotate({
    description:
      "Return { value, tokens, durationMs } instead of the bare result. tokens is { input, output, reasoning, cache: { read, write } } across attempts in this execution; durationMs is elapsed ms.",
  }),
})

export const Output = Schema.Unknown

export const Plugin = {
  id: "opencode.tool.text-generate",
  effect: Effect.fn("TextGenerateTool.Plugin")(function* (ctx: Context) {
    const sessions = yield* Session.Service
    const sessionContext = yield* SessionContext.Service
    const ai = yield* AI.Service
    const bus = yield* Bus.Service
    const models = yield* Model.Service
    const permission = yield* Permission.Service

    yield* ctx.tool
      .transform((editor) => {
        editor.namespace({
          name: "generate",
          description: "Generate text, or generate and edit images and videos",
        })
        editor.add({
          name: "text",
          options: { namespace: "generate", codemode: { pinned: true, idempotent: true, input: CodeModeInput } },
          description,
          input: Input,
          output: Output,
          execute: (input, toolContext) =>
            Effect.gen(function* () {
              if (input.prompt.trim() === "") return yield* new ToolFailure({ message: "prompt must not be empty." })
              const output =
                input.schema === undefined
                  ? undefined
                  : yield* Result.match(CodeModeAgents.output(input.schema), {
                      onFailure: (message) => Effect.fail(new ToolFailure({ message })),
                      onSuccess: Effect.succeed,
                    })
              const parent = yield* sessions.get(toolContext.sessionID)
              const model = yield* lowVariant(
                models,
                input.model === undefined ? inherited(parent.model) : yield* resolveModelRef(models, input.model),
              )
              const agent = parent.agent ?? Agent.defaultID
              const selected = yield* sessionContext.resolveModel(model === undefined ? parent : { ...parent, model }, {
                kind: "generate",
                agent,
              })
              const modelLabel = `${selected.ref.providerID}/${selected.ref.id}`
              const ref = selected.ref.variant ? `${modelLabel}#${selected.ref.variant}` : modelLabel
              yield* permission
                .assert(
                  {
                    action: name,
                    resources: [ref],
                    save: ["*"],
                    metadata: { ...input, model: ref },
                    ...Permission.invocation(toolContext),
                  },
                  // lowVariant may add a variant, so rules naming only providerID/modelID must still match.
                  ref === modelLabel ? undefined : { aliases: { [ref]: [modelLabel] } },
                )
                .pipe(Effect.mapError(toolFailure("Unable to generate text")))
              const run = Effect.fnUntraced(function* (prompt: string) {
                const result = yield* Generate.text(ai, selected, {
                  prompt,
                  system: input.system,
                  output: output?.json,
                  // Providers need the parent ID for auth and routing. Keep it out of the stateless request headers.
                  prepare: (request) =>
                    sessionContext.request.provider(
                      { sessionID: parent.id, agent, model: selected.ref, kind: "generate" },
                      parent.projectID,
                      request,
                    ),
                })
                const recorded = SessionUsage.record(result.usage, selected.cost)
                yield* bus.publish(SessionEvent.UsageRecorded, {
                  sessionID: parent.id,
                  source: "generate",
                  ...recorded,
                })
                if (result.finish.reason === "content-filter") {
                  const raw = result.finish.raw ?? result.finish.detail ?? "content-filter"
                  return yield* new ToolFailure({
                    message: `generate.text response from ${modelLabel} was withheld by a content filter (${raw}).`,
                  })
                }
                if (result.finish.reason === "length") {
                  const state =
                    result.text.trim() === "" && result.output === undefined ? "no output text" : "response truncated"
                  return yield* new ToolFailure({
                    message: `generate.text hit the output token limit on ${modelLabel} (${state}; output=${recorded.tokens.output}, reasoning=${recorded.tokens.reasoning}).`,
                  })
                }
                if (result.finish.reason === "error") {
                  const detail = result.finish.detail ?? result.finish.raw ?? "error"
                  return yield* new ToolFailure({
                    message: `generate.text response from ${modelLabel} ended with an error (${detail}).`,
                  })
                }
                return { ...result, recorded }
              })
              // Start after permission.assert so approval waits do not count as call duration.
              const startedAt =
                "metrics" in input && input.metrics === true ? yield* Clock.currentTimeMillis : undefined
              const respond = (value: unknown, recorded: SessionUsage.Recorded) =>
                Effect.gen(function* () {
                  const content = typeof value === "string" ? value : JSON.stringify(value)
                  const metadata = { model: modelLabel }
                  if (startedAt === undefined) return { output: value, content, metadata }
                  const durationMs = Math.max(0, (yield* Clock.currentTimeMillis) - startedAt)
                  return { output: { value, tokens: recorded.tokens, durationMs }, content, metadata }
                })
              if (output === undefined) {
                const result = yield* run(input.prompt)
                if (result.text.trim() === "")
                  return yield* new ToolFailure({
                    message: `generate.text returned an empty response from ${modelLabel} (finish=${result.finish.reason}, output=${result.recorded.tokens.output}, reasoning=${result.recorded.tokens.reasoning}).`,
                  })
                return yield* respond(result.text, result.recorded)
              }
              // Each attempt tells the model what was wrong with the last answer.
              const attempt = (
                issues: string | undefined,
                remaining: number,
                total?: SessionUsage.Recorded,
              ): Effect.Effect<{ readonly value: unknown; readonly recorded: SessionUsage.Recorded }, unknown> =>
                Effect.gen(function* () {
                  const result = yield* run(
                    issues === undefined
                      ? input.prompt
                      : `${input.prompt}\n\nYour previous answer did not match the required schema:\n${issues}\nAnswer again, fixing these.`,
                  )
                  const recorded = total ? SessionUsage.add(total, result.recorded) : result.recorded
                  const checked =
                    result.output === undefined
                      ? Result.fail("- the answer did not use the required output tool")
                      : CodeModeAgents.check(output, result.output)
                  if (Result.isSuccess(checked)) return { value: checked.success, recorded }
                  if (remaining > 1) return yield* attempt(checked.failure, remaining - 1, recorded)
                  return yield* new ToolFailure({
                    message: `generate.text did not return a value that matches the schema after ${SCHEMA_ATTEMPTS} attempts:\n${checked.failure}`,
                  })
                })
              const done = yield* attempt(undefined, SCHEMA_ATTEMPTS)
              return yield* respond(done.value, done.recorded)
            }).pipe(
              Effect.mapError((error) =>
                error instanceof ToolFailure
                  ? error
                  : new ToolFailure({ message: toSessionError(error).message, error }),
              ),
            ),
        })
      })
      .pipe(Effect.orDie)
  }),
}

// Sessions read a missing variant back as "default", which would otherwise count as an explicit choice.
const inherited = (ref: Model.Ref | undefined) =>
  ref?.variant === "default" ? Model.Ref.make({ providerID: ref.providerID, id: ref.id }) : ref

// Prefers the model's low variant (else minimal/none) unless the ref already has one, so fast calls don't burn heavy reasoning tokens.
const lowVariant = Effect.fn("TextGenerateTool.lowVariant")(function* (
  models: Model.Interface,
  ref: Model.Ref | undefined,
) {
  if (ref === undefined || ref.variant !== undefined) return ref
  const info = yield* models.get(ref.providerID, ref.id)
  const pick = (["low", "minimal", "none"] as const).find((id) => info?.variants.some((variant) => variant.id === id))
  if (pick === undefined) return ref
  return Model.Ref.make({ providerID: ref.providerID, id: ref.id, variant: Model.VariantID.make(pick) })
})
