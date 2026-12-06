export * as DecideTool from "./decide.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import { DecisionAnswer, DecisionJsonPart, DecisionQuestion, DecisionTextPart } from "@opencode/schema/generate"
import { Money } from "@opencode/schema/money"
import { Effect, Schema, Stream } from "effect"
import { toolFailure } from "../runtime.js"
import { Generate } from "../../generate.js"
import { Model } from "../../model.js"
import { SessionSchema } from "../../session/schema.js"

export const name = "decide"

export const description = [
  "Asks a decision model questions about some content and returns probabilities instead of text.",
  "A decision model is a small, fast, cheap classifier. It doesn't reason, write, browse or call tools: it only weighs the answers you allow.",
  'Question types: "predicate" (how likely a statement is true), "choice" (one value from a fixed set) and "score" (a place on ordered levels, lowest first).',
  'Ask atomic, observable questions (a predicate like "The reply apologizes.") rather than broad judgments, and combine the answers in code.',
  "Ask every question about the same content in one call instead of one call per question; for many items, run the calls in parallel.",
  'Answers are keyed by question name. A question the model couldn\'t answer comes back with type "error" while the rest still answer.',
].join("\n")

export const Input = Schema.Struct({
  input: Schema.Union([
    Schema.String,
    Schema.Array(Schema.Union([DecisionTextPart, DecisionJsonPart])).check(Schema.isMinLength(1)),
  ]).annotate({
    description:
      'The content every question is about: a string, or parts in order, each { type: "text", text } or { type: "json", value }.',
  }),
  questions: Schema.Array(DecisionQuestion).check(Schema.isMinLength(1)).annotate({
    description: "The questions to answer about the input. Names must be unique.",
  }),
  model: Schema.optionalKey(Schema.String).annotate({
    description:
      'Only set this when the user asks for a particular decision model, as "providerID/modelID". Look it up with the models tool using type: "decision".',
  }),
})

export const Output = Schema.Struct({
  model: Schema.String,
  answers: Schema.Record(Schema.String, DecisionAnswer),
  cost: Schema.optionalKey(Money.USD),
})

export const Plugin = {
  id: "opencode.tool.decide",
  effect: Effect.fn("DecideTool.Plugin")(function* (ctx: Context) {
    const generate = yield* Generate.Service
    const models = yield* Model.Service

    const resolveModel = Effect.fn("DecideTool.resolveModel")(function* (
      input: string | undefined,
      sessionID: SessionSchema.ID,
    ) {
      const available = yield* models.available(["decision"])
      if (!input) {
        const providerID = (yield* ctx.session.get({ sessionID })).model?.providerID
        const model = available.find((model) => model.providerID === providerID) ?? available[0]
        if (!model) return yield* new ToolFailure({ message: "No decision model is available." })
        return model
      }
      const ref = yield* Effect.try({
        try: () => Model.Ref.parse(input),
        catch: () => new ToolFailure({ message: `Invalid model "${input}". Use "providerID/modelID".` }),
      })
      const model = available.find((model) => model.providerID === ref.providerID && model.id === ref.id)
      if (model === undefined)
        return yield* new ToolFailure({
          message: `Model "${ref.providerID}/${ref.id}" is not an available decision model. Use the models tool with type: "decision" to see what is available.`,
        })
      return model
    })

    // Registered only while a decision model is available, re-evaluated whenever the catalog changes.
    // Subscribing before the first read keeps a change in between from being missed.
    const wanted = models.available(["decision"]).pipe(Effect.map((available) => available.length > 0))
    let enabled = false
    const refresh = wanted.pipe(
      Effect.flatMap((next) => {
        if (next === enabled) return Effect.void
        enabled = next
        return ctx.tool.reload()
      }),
    )
    yield* ctx.event.subscribe({ types: ["model.updated"] }).pipe(
      Stream.runForEach(() => refresh),
      Effect.forkScoped({ startImmediately: true }),
    )
    enabled = yield* wanted

    yield* ctx.tool
      .transform((editor) => {
        if (!enabled) return
        editor.add({
          name,
          options: { codemode: true },
          description,
          input: Input,
          output: Output,
          execute: (input, context) =>
            Effect.gen(function* () {
              const model = yield* resolveModel(input.model, context.sessionID)
              const ref = `${model.providerID}/${model.id}`
              const result = yield* generate.decisions({
                model: Model.Ref.make({ providerID: model.providerID, id: model.id }),
                input: typeof input.input === "string" ? [{ type: "text", text: input.input }] : input.input,
                questions: input.questions,
              })
              return {
                output: {
                  model: ref,
                  answers: Object.fromEntries(result.answers.map((answer) => [answer.name, answer])),
                  ...(result.cost === undefined ? {} : { cost: result.cost }),
                },
                metadata: { model: ref, ...(result.tokens ? { tokens: result.tokens } : {}) },
              }
            }).pipe(Effect.mapError(toolFailure("Unable to decide"))),
        })
      })
      .pipe(Effect.orDie)
  }),
}
