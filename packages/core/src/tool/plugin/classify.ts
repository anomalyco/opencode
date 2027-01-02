export * as ClassifyTool from "./classify.js"

import path from "node:path"
import { ToolFailure } from "@opencode/ai/effect"
import type { Context } from "@opencode/plugin/effect/plugin"
import type { Document, Entry } from "@opencode/schema/config"
import {
  ChoiceAnswer,
  ChoiceQuestion,
  ChoiceValue,
  DecisionAnswer,
  DecisionFilePart,
  DecisionJsonPart,
  type DecisionResult,
  DecisionTextPart,
  ErrorAnswer,
  PredicateAnswer,
  PredicateQuestion,
  ScoreAnswer,
  ScoreQuestion,
} from "@opencode/schema/generate"
import { Model } from "@opencode/schema/model"
import type { TokenUsage } from "@opencode/schema/token-usage"
import { Duration, Effect, Schema, SchemaGetter, Struct } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { Bus } from "../../bus.js"
import { Config } from "../../config.js"
import { ConfigEntryObserver } from "../../config/plugin/entry-observer.js"
import { FileAccess } from "../../file-access.js"
import { Mime } from "../../mime.js"
import { Permission } from "../../permission.js"
import { SessionEvent } from "../../session/event.js"
import { SessionSchema } from "../../session/schema.js"
import { SessionUsage } from "../../session/usage.js"
import { collectBoundedResponseBody } from "../http-body.js"
import { toolFailure, withoutDescriptions } from "../runtime.js"
import { MediaModel } from "./media-model.js"

export const name = "classify"
export const MAX_INPUT_BYTES = 20 * 1024 * 1024
const DOWNLOAD_TIMEOUT = Duration.seconds(30)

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

// A numeric choice, such as a 1-5 rating, is sent as its string.
const Choice = Schema.Union([
  ChoiceValue,
  Schema.Finite.pipe(
    Schema.decodeTo(Schema.String, { decode: SchemaGetter.transform(String), encode: SchemaGetter.transform(Number) }),
  ),
])

export const Input = Schema.Struct({
  // An array is always parts; any other object is one part if it is one, else one JSON part.
  input: Schema.optionalKey(
    Schema.Union([Schema.String, Parts, Schema.Record(Schema.String, Schema.Json)])
      .annotate({ description: "Text, parts, or one JSON object to classify. Optional when files is set." })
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
  ),
  files: Schema.optionalKey(
    Schema.Array(Schema.String.check(Schema.isMinLength(1))).check(Schema.isMinLength(1), Schema.isMaxLength(16)),
  ).annotate({
    description:
      "Text, image, audio, video, or PDF files to classify (up to 16), as local file paths or http(s) URLs. Supported media types depend on the model.",
  }),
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
      ChoiceAnswer.mapFields(Struct.omit(["name"])),
      ScoreAnswer.mapFields(Struct.omit(["name"])),
      ErrorAnswer.mapFields(Struct.omit(["name"])),
    ]),
  ),
)
export const Plugin = {
  id: "opencode.tool.classify",
  effect: Effect.fn("ClassifyTool.Plugin")(function* (ctx: Context) {
    const access = yield* FileAccess.Service
    const bus = yield* Bus.Service
    const config = yield* Config.Service
    const http = yield* HttpClient.HttpClient
    const permission = yield* Permission.Service
    const available = ctx.model.list({ types: ["decision"] }).pipe(Effect.map((response) => response.data))

    const resolveModel = Effect.fn("ClassifyTool.resolveModel")(function* (
      input: string | undefined,
      sessionID: SessionSchema.ID,
      modalities: readonly string[],
    ) {
      const models = yield* available
      return yield* MediaModel.resolveModel(input, models, {
        kind: "decision",
        modalities,
        // A configured default is a preference: when it can't serve this call, pick automatically and say so.
        fallbackNote: true,
        configured: config
          .entries()
          .pipe(Effect.map((entries) => MediaModel.configuredModel(classifyConfig(entries)))),
        providerID: ctx.session.get({ sessionID }).pipe(Effect.map((session) => session.model?.providerID)),
      })
    })

    const readFile = Effect.fn("ClassifyTool.readFile")(function* (
      source: string,
      context: FileAccess.Invocation,
    ): Effect.fn.Return<DecisionTextPart | DecisionFilePart, unknown> {
      const loaded = /^https?:\/\//i.test(source)
        ? yield* Effect.gen(function* () {
            // Downloads follow the webfetch permission rule, so denying web access also covers file URLs.
            yield* permission.assert({
              action: "webfetch",
              resources: [source],
              save: Permission.site(source),
              metadata: { url: source },
              ...Permission.invocation(context),
            })
            const bytes = yield* Effect.gen(function* () {
              const response = yield* http
                .execute(HttpClientRequest.get(source))
                .pipe(Effect.flatMap(HttpClientResponse.filterStatusOk))
              return yield* collectBoundedResponseBody(
                response,
                MAX_INPUT_BYTES,
                () => new ToolFailure({ message: `${source} is larger than 20 MiB.` }),
              )
            }).pipe(
              Effect.timeoutOrElse({
                duration: DOWNLOAD_TIMEOUT,
                orElse: () => Effect.fail(new ToolFailure({ message: `Timed out downloading ${source}.` })),
              }),
              Effect.mapError(toolFailure(`Unable to download ${source}`)),
            )
            const pathname = URL.parse(source)?.pathname ?? ""
            return { bytes, name: path.posix.basename(pathname) || source }
          })
        : yield* Effect.gen(function* () {
            const target = yield* access.authorizeRead(source, context)
            return {
              bytes: yield* MediaModel.readFileBytes(target.environment.files, target.absolute, source, MAX_INPUT_BYTES),
              name: target.environment.path.basename(target.absolute),
            }
          })
      const mime = Mime.detect(loaded.bytes)
      if (Mime.isMedia(mime)) {
        return { type: "file" as const, data: Buffer.from(loaded.bytes).toString("base64"), mime, name: loaded.name }
      }
      if (mime === "text/plain") {
        return { type: "text" as const, text: new TextDecoder().decode(loaded.bytes) }
      }
      return yield* new ToolFailure({
        message: `${source} is not a supported file type (${mime}). Pass text, image, audio, video, or PDF files.`,
      })
    })

    // On by default while a decision model is available. `experimental.classify: false` hides it, and
    // `experimental.classify: { model }` sets the default decision model.
    const loaded = yield* ConfigEntryObserver.observe(config, ctx.event, ctx.tool.reload(), classifyConfig)

    // Registered only while a decision model is available, re-evaluated whenever the catalog changes.
    // Subscribing before the first read keeps a change in between from being missed.
    const wanted = available.pipe(
      Effect.map((models) => models.length > 0),
      Effect.orDie,
    )
    const enabled = yield* MediaModel.observeAvailability(ctx, wanted)

    yield* ctx.tool
      .transform((editor) => {
        if (!enabled() || classifyConfig(loaded.entries) === false) return
        editor.add({
          name,
          options: { codemode: { pinned: true, idempotent: true } },
          description,
          input: Input,
          output: Output,
          execute: (input, context) =>
            Effect.gen(function* () {
              if (!input.input?.length && !input.files?.length) {
                return yield* new ToolFailure({ message: "Provide input, files, or both." })
              }
              const fileParts = yield* Effect.forEach(input.files ?? [], (source) => readFile(source, context), {
                concurrency: 4,
              })
              const modalities = [
                ...new Set(
                  fileParts.flatMap((part) =>
                    part.type === "file" ? [part.mime === "application/pdf" ? "pdf" : part.mime.split("/")[0]!] : [],
                  ),
                ),
              ]
              const resolved = yield* resolveModel(input.model, context.sessionID, modalities)
              const model = resolved.model
              const ref = `${model.providerID}/${model.id}`
              const result = yield* ctx.experimental.generate.decisions({
                model: Model.Ref.make({ providerID: model.providerID, id: model.id }),
                input: [...(input.input ?? []), ...fileParts],
                questions: input.questions,
              })
              if (result.cost !== undefined || result.tokens !== undefined) {
                const tokens = recordedTokens(result.tokens)
                yield* bus.publish(SessionEvent.UsageRecorded, {
                  sessionID: context.sessionID,
                  source: "generate",
                  cost: result.cost ?? SessionUsage.calculateCost(model.cost, tokens),
                  tokens,
                })
              }
              const note = resolved.note?.trim()
              const lines = result.answers.map(line)
              return {
                output: Object.fromEntries(result.answers.map(({ name, ...answer }) => [name, answer])),
                // Code Mode scripts get the structured output; a direct call shows the model this text instead.
                content: note ? [...lines, `Note: ${note}`].join("\n") : lines.join("\n"),
                metadata: {
                  model: ref,
                  ...(note ? { note } : {}),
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

// Read per field so a later config that sets other experimental options doesn't hide this one.
function classifyConfig(entries: readonly Entry[]) {
  return entries.findLast(
    (entry): entry is Document => entry.type === "document" && entry.info.experimental?.classify !== undefined,
  )?.info.experimental?.classify
}

function recordedTokens(tokens: DecisionResult["tokens"]): TokenUsage.Info {
  return {
    input: Math.max(0, tokens?.input ?? 0),
    output: Math.max(0, tokens?.output ?? 0),
    reasoning: 0,
    cache: { read: 0, write: 0 },
  }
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
