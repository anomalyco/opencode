export * as DecideTool from "./decide.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import { DecisionAnswer, DecisionJsonPart, DecisionTextPart } from "@opencode/schema/generate"
import { Model } from "@opencode/schema/model"
import { Effect, Schema, Stream } from "effect"
import { toolFailure } from "../runtime.js"
import { SessionSchema } from "../../session/schema.js"

export const name = "decide"

export const description = [
  "Asks a small, fast decision model questions about some content and returns probabilities, not text. It can't reason or write.",
  '"predicate": how likely a statement is true. "choice": one value from a fixed set. "score": ordered levels, lowest first.',
  "Ask atomic questions and combine the answers in code. Ask every question about one input in one call; run inputs in parallel.",
].join("\n")

// Local copies of the shared decision schemas without their API docs, which a model doesn't need to call this.
const ChoiceValue = Schema.Union([Schema.String, Schema.Boolean])

export const Input = Schema.Struct({
  input: Schema.Union([
    Schema.String,
    Schema.Array(Schema.Union([DecisionTextPart, DecisionJsonPart])).check(Schema.isMinLength(1)),
  ]).annotate({ description: "The content the questions are about." }),
  questions: Schema.Array(
    Schema.Union([
      Schema.Struct({
        type: Schema.Literal("predicate"),
        name: Schema.String,
        instructions: Schema.String,
        criteria: Schema.optionalKey(
          Schema.Struct({ true: Schema.optionalKey(Schema.String), false: Schema.optionalKey(Schema.String) }),
        ),
      }),
      Schema.Struct({
        type: Schema.Literal("choice"),
        name: Schema.String,
        instructions: Schema.String,
        choices: Schema.Array(
          Schema.Struct({ value: ChoiceValue, description: Schema.optionalKey(Schema.String) }),
        ).check(Schema.isMinLength(1)),
      }),
      Schema.Struct({
        type: Schema.Literal("score"),
        name: Schema.String,
        instructions: Schema.String,
        levels: Schema.Array(
          Schema.Struct({ label: Schema.String, description: Schema.optionalKey(Schema.String) }),
        ).check(Schema.isMinLength(1)),
      }),
    ]),
  )
    .check(Schema.isMinLength(1))
    .annotate({ description: "Unique names; answers are keyed by name." }),
  model: Schema.optionalKey(Schema.String).annotate({
    description: 'Omit unless the user names a decision model ("providerID/modelID").',
  }),
})

export const Output = Schema.Record(
  Schema.String,
  Schema.Union([
    Schema.Struct({ type: Schema.Literal("predicate"), probability: Schema.Finite }),
    Schema.Struct({
      type: Schema.Literal("choice"),
      choice: ChoiceValue,
      probabilities: Schema.Array(Schema.Struct({ value: ChoiceValue, probability: Schema.Finite })),
      confidence: Schema.Finite,
    }),
    Schema.Struct({
      type: Schema.Literal("score"),
      score: Schema.Finite.annotate({ description: "Weighted level index from 0" }),
      probabilities: Schema.Array(
        Schema.Struct({ value: Schema.Finite, label: Schema.String, probability: Schema.Finite }),
      ),
      confidence: Schema.Finite,
    }),
    Schema.Struct({ type: Schema.Literal("error"), reason: Schema.String, message: Schema.optionalKey(Schema.String) }),
  ]),
)
export const Plugin = {
  id: "opencode.tool.decide",
  effect: Effect.fn("DecideTool.Plugin")(function* (ctx: Context) {
    const available = ctx.model.list({ types: ["decision"] }).pipe(Effect.map((response) => response.data))

    const resolveModel = Effect.fn("DecideTool.resolveModel")(function* (
      input: string | undefined,
      sessionID: SessionSchema.ID,
    ) {
      const models = yield* available
      if (!input) {
        const providerID = (yield* ctx.session.get({ sessionID })).model?.providerID
        const model = models.find((model) => model.providerID === providerID) ?? models[0]
        if (!model) return yield* new ToolFailure({ message: "No decision model is available." })
        return model
      }
      const ref = yield* Effect.try({
        try: () => Model.Ref.parse(input),
        catch: () => new ToolFailure({ message: `Invalid model "${input}". Use "providerID/modelID".` }),
      })
      const model = models.find((model) => model.providerID === ref.providerID && model.id === ref.id)
      if (model === undefined)
        return yield* new ToolFailure({
          message: `Model "${ref.providerID}/${ref.id}" is not an available decision model. Use the models tool with type: "decision" to see what is available.`,
        })
      return model
    })

    // Registered only while a decision model is available, re-evaluated whenever the catalog changes.
    // Subscribing before the first read keeps a change in between from being missed.
    const wanted = available.pipe(
      Effect.map((models) => models.length > 0),
      Effect.orDie,
    )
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
              const result = yield* ctx.experimental.generate.decisions({
                model: Model.Ref.make({ providerID: model.providerID, id: model.id }),
                input: typeof input.input === "string" ? [{ type: "text", text: input.input }] : input.input,
                questions: input.questions,
              })
              return {
                output: Object.fromEntries(result.answers.map(({ name, ...answer }) => [name, answer])),
                // Code Mode scripts get the structured output; a direct call shows the model this text instead.
                content: result.answers.map(line).join("\n"),
                metadata: {
                  model: ref,
                  ...(result.cost === undefined ? {} : { cost: result.cost }),
                  ...(result.tokens ? { tokens: result.tokens } : {}),
                },
              }
            }).pipe(Effect.mapError(toolFailure("Unable to decide"))),
        })
      })
      .pipe(Effect.orDie)
  }),
}

// One line per answer, with other options only when they're close: "area: payments 0.94 (ui 0.31)".
function line(answer: DecisionAnswer) {
  const p = (value: number) => Number(value.toFixed(2))
  if (answer.type === "error")
    return `${answer.name}: error ${answer.reason}${answer.message ? `: ${answer.message}` : ""}`
  if (answer.type === "predicate")
    return `${answer.name}: ${answer.probability >= 0.5} ${p(Math.max(answer.probability, 1 - answer.probability))}`
  const options = answer.probabilities.map((option) => ({
    label: "label" in option ? option.label : String(option.value),
    probability: option.probability,
  }))
  const top =
    options.length === 0
      ? {
          label: answer.type === "choice" ? String(answer.choice) : String(answer.score),
          probability: answer.confidence,
        }
      : options.reduce((best, option) => (option.probability > best.probability ? option : best))
  const close = options
    .filter((option) => option !== top && option.probability >= 0.1)
    .toSorted((left, right) => right.probability - left.probability)
    .map((option) => `${option.label} ${p(option.probability)}`)
  return `${answer.name}: ${top.label} ${p(top.probability)}${close.length > 0 ? ` (${close.join(", ")})` : ""}`
}
