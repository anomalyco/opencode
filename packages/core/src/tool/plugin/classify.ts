export * as ClassifyTool from "./classify.js"

import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import {
  ChoiceAnswer,
  ChoiceQuestion,
  ChoiceValue,
  DecisionAnswer,
  DecisionJsonPart,
  DecisionTextPart,
  ErrorAnswer,
  PredicateAnswer,
  PredicateQuestion,
  ScoreAnswer,
  ScoreQuestion,
} from "@opencode/schema/generate"
import { Model } from "@opencode/schema/model"
import { Effect, Schema, SchemaGetter, Stream, Struct } from "effect"
import { toolFailure, withoutDescriptions } from "../runtime.js"
import { SessionSchema } from "../../session/schema.js"

export const name = "classify"

export const description = [
  "A fast classifier: labels content, answers yes/no and rates on a scale, with probabilities instead of text. It can't reason or write.",
  "Use it instead of judging items yourself to label, filter or rate many of them, or for a calibrated yes/no.",
  '"predicate": how likely a statement is true. "choice": one value from a fixed set. "score": ordered levels, lowest first.',
  'Split vague judgments into small checkable ones and combine them in code: instead of "Is this review negative?", ask "The reviewer asks for a refund.", "The reviewer mentions a defect." and score their tone.',
  "Ask every question about one input in one call; run inputs in parallel.",
].join("\n")

const Part = Schema.Union([DecisionTextPart, DecisionJsonPart]).annotate({
  message:
    'Expected { type: "text", text } or { type: "json", value }. To classify one object, pass it as input itself.',
})
const Parts = Schema.Array(Part).check(Schema.isMinLength(1))
const isPart = Schema.is(Part)

// A number choice is sent as a string and returned as the caller's number.
const Choice = Schema.Union([ChoiceValue, Schema.Finite])

export const Input = Schema.Struct({
  // An array is always parts; any other object is one part if it is one, else one JSON part.
  input: Schema.Union([Schema.String, Parts, Schema.Record(Schema.String, Schema.Json)])
    .annotate({ description: "The content to classify: text, parts, or one JSON object." })
    .pipe(
      Schema.decodeTo(Parts, {
        decode: SchemaGetter.transform((input) => {
          if (typeof input === "string") return [{ type: "text" as const, text: input }]
          if (Array.isArray(input)) return input
          return [isPart(input) ? input : { type: "json" as const, value: input }]
        }),
        encode: SchemaGetter.passthrough({ strict: false }),
      }),
    ),
  questions: Schema.Array(
    withoutDescriptions(
      Schema.Union([
        PredicateQuestion,
        ChoiceQuestion.mapFields(
          Struct.assign({
            choices: Schema.Array(
              ChoiceQuestion.fields.choices.value.mapFields(Struct.assign({ value: Choice })),
            ).check(Schema.isMinLength(1)),
          }),
        ),
        ScoreQuestion,
      ]),
    ).annotate({
      message:
        'Expected a question object, e.g. { type: "predicate", name: "bug", instructions: "The text is a bug report." }',
    }),
  )
    .check(Schema.isMinLength(1))
    .annotate({ description: "Unique names; answers are keyed by name." }),
  model: Schema.optionalKey(Schema.String).annotate({
    description: 'Omit unless the user names a decision model ("providerID/modelID").',
  }),
})

// Answers are keyed by question name, so each drops its own.
export const Output = Schema.Record(
  Schema.String,
  withoutDescriptions(
    Schema.Union([
      PredicateAnswer.mapFields(Struct.omit(["name"])),
      ChoiceAnswer.mapFields(Struct.omit(["name"])).mapFields(
        Struct.assign({
          choice: Choice,
          probabilities: Schema.Array(
            ChoiceAnswer.fields.probabilities.value.mapFields(Struct.assign({ value: Choice })),
          ),
        }),
      ),
      ScoreAnswer.mapFields(Struct.omit(["name"])),
      ErrorAnswer.mapFields(Struct.omit(["name"])),
    ]),
  ),
)
export const Plugin = {
  id: "opencode.tool.classify",
  effect: Effect.fn("ClassifyTool.Plugin")(function* (ctx: Context) {
    const available = ctx.model.list({ types: ["decision"] }).pipe(Effect.map((response) => response.data))

    const resolveModel = Effect.fn("ClassifyTool.resolveModel")(function* (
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
                input: input.input,
                questions: input.questions.map((question) =>
                  question.type === "choice"
                    ? {
                        ...question,
                        choices: question.choices.map((choice) => ({ ...choice, value: sent(choice.value) })),
                      }
                    : question,
                ),
              })
              // Numeric choices go to the model as strings and come back as the numbers the caller passed.
              const numbers = new Map<string, number>(
                input.questions.flatMap((question) =>
                  question.type === "choice"
                    ? question.choices.flatMap((choice) =>
                        typeof choice.value === "number"
                          ? [[`${question.name}\0${choice.value}`, choice.value] as const]
                          : [],
                      )
                    : [],
                ),
              )
              const returned = (name: string, value: ChoiceValue) =>
                typeof value === "string" ? (numbers.get(`${name}\0${value}`) ?? value) : value
              return {
                output: Object.fromEntries(
                  result.answers.map(({ name, ...answer }) => [
                    name,
                    answer.type === "choice"
                      ? {
                          ...answer,
                          choice: returned(name, answer.choice),
                          probabilities: answer.probabilities.map((option) => ({
                            ...option,
                            value: returned(name, option.value),
                          })),
                        }
                      : answer,
                  ]),
                ),
                // Code Mode scripts get the structured output; a direct call shows the model this text instead.
                content: result.answers.map(line).join("\n"),
                metadata: {
                  model: ref,
                  ...(result.cost === undefined ? {} : { cost: result.cost }),
                  ...(result.tokens ? { tokens: result.tokens } : {}),
                },
              }
            }).pipe(Effect.mapError(toolFailure("Unable to classify"))),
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

const sent = (value: ChoiceValue | number) => (typeof value === "number" ? String(value) : value)
