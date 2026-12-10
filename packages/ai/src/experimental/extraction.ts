import { Effect, Schema } from "effect"
import { tryRequest } from "../media-model.js"
import { RequestExecutor } from "../route/executor.js"
import type { MediaRoute } from "../route/media.js"
import { isRecord } from "../utils/record.js"
import {
  AIError,
  NativeMetadata,
  NativeOptions,
  Usage,
  type BaseRequest,
  type ModelID,
  type OpenString,
  type ProviderID,
  type TransportOptions,
} from "../schema/index.js"

// ---------------------------------------------------------------------------
// Answers
// ---------------------------------------------------------------------------

/** `[start, end)` character offsets into `input`. */
const Span = Schema.Tuple([Schema.Int, Schema.Int])

/** An ISO date for date estimates; anything else is numeric. */
const NumberOrDate = Schema.Union([Schema.Number, Schema.String])

/** `value` is null when the input does not determine it; `guess` is the most likely value either way. */
const valueAnswer = <Value extends Schema.Top>(value: Value) =>
  Schema.Struct({
    value: Schema.NullOr(value),
    guess: Schema.optional(value),
    nullProbability: Schema.optional(Schema.Number),
    confidence: Schema.optional(Schema.Number),
    span: Schema.optional(Span),
  }).pipe(Schema.encodeKeys({ nullProbability: "p_null" }))

const StringAnswer = valueAnswer(Schema.String)
const NumberAnswer = valueAnswer(Schema.Number)

/** `value` is the most likely point; `p10` to `p90` is the 80% interval. */
const EstimateAnswer = Schema.Struct({
  value: NumberOrDate,
  mean: Schema.optional(NumberOrDate),
  median: NumberOrDate,
  p10: NumberOrDate,
  p90: NumberOrDate,
  belowProbability: Schema.optional(Schema.Number),
  aboveProbability: Schema.optional(Schema.Number),
  quantiles: Schema.optional(Schema.Array(NumberOrDate)),
}).pipe(Schema.encodeKeys({ belowProbability: "p_below", aboveProbability: "p_above" }))

/**
 * The answer schema for each field type Clairic documents, decoding its wire keys (`p_null` and friends). Answers to
 * other field types pass through as sent.
 */
export const ExtractionAnswers = {
  text: StringAnswer,
  number: NumberAnswer,
  date: StringAnswer,
  time: StringAnswer,
  datetime: StringAnswer,
  duration: NumberAnswer,
  list: Schema.Struct({
    value: Schema.NullOr(Schema.Array(Schema.Union([Schema.String, Schema.Number]))),
    spans: Schema.optional(Schema.Array(Span)),
    confidence: Schema.optional(Schema.Number),
  }),
  estimate: EstimateAnswer,
  /** One estimate per step of the series. */
  forecast: Schema.Struct({ value: Schema.Array(NumberOrDate), steps: Schema.Array(EstimateAnswer) }),
}

type Answers = typeof ExtractionAnswers

export type ExtractionAnswerFor<Field extends ExtractionField> = Field["type"] extends keyof Answers
  ? Answers[Field["type"]]["Type"]
  : Readonly<Record<string, unknown>>

/** One answer per field, keyed by field name. */
export type ExtractionAnswersFor<Fields extends ExtractionFields> = {
  readonly [Name in keyof Fields]: ExtractionAnswerFor<Fields[Name]>
}

// ---------------------------------------------------------------------------
// Fields
// ---------------------------------------------------------------------------

/** Options beyond these, such as `unit`, `decimals`, `items`, `min` or `max`, go to the host as written. */
const ExtractionFieldSchema = Schema.StructWithRest(
  Schema.Struct({
    type: Schema.String,
    instructions: Schema.optional(Schema.String),
    /** Probability of null above which the value is null; the host's default is 0.5. */
    nullThreshold: Schema.optional(Schema.Number),
  }),
  [Schema.Record(Schema.String, Schema.Unknown)],
)
export type ExtractionField = typeof ExtractionFieldSchema.Type & { readonly type: OpenString<keyof Answers> }
export type ExtractionFields = Readonly<Record<string, ExtractionField>>

// ---------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------

export type ExtractionOptions = NativeOptions

export type ExtractionRoute = MediaRoute.InlineRoute<ExtractionRequest, ExtractionResponse>

/** An extraction model: plain data with the route that runs it. */
export interface ExtractionModel<Options extends ExtractionOptions = ExtractionOptions> {
  readonly kind: "extraction"
  readonly id: ModelID
  readonly provider: ProviderID
  readonly route: ExtractionRoute
  /** Deployment `http` settings, below each request's own. */
  readonly transport?: TransportOptions
  /** Defaults under each request's `native`. */
  readonly native?: NativeOptions
  /** Type only: the provider options requests on this model take. */
  readonly "~options"?: Options
}

export type ExtractionModelOptions<Model> = Model extends ExtractionModel<infer Options> ? Options : never

// ---------------------------------------------------------------------------
// Request and response
// ---------------------------------------------------------------------------

const ExtractionRequestSchema = Schema.Struct({
  model: Schema.declare(
    (value): value is ExtractionModel =>
      isRecord(value) &&
      value.kind === "extraction" &&
      typeof value.id === "string" &&
      typeof value.provider === "string" &&
      isRecord(value.route),
    { expected: "Extraction.Model" },
  ),
  input: Schema.String,
  fields: Schema.Record(Schema.String, ExtractionFieldSchema).pipe(
    Schema.refine((x): x is typeof x => Object.keys(x).length > 0, { message: "Extraction fields must not be empty" }),
  ),
  referenceDate: Schema.optional(Schema.String),
  native: Schema.optional(NativeOptions),
})

/** A normalized extraction request, the plain object `Extraction.request(...)` returns. */
export interface ExtractionRequest<
  Model extends ExtractionModel = ExtractionModel,
  Fields extends ExtractionFields = ExtractionFields,
> extends BaseRequest<Model, ExtractionModelOptions<Model>> {
  /** The text to read; text answers carry spans into it. */
  readonly input: string
  readonly fields: Fields
  /** ISO date that anchors dates written without a year. */
  readonly referenceDate?: string
}

/** Input accepted by `Extraction.request` and `generate`; an `ExtractionRequest` is also a valid input. */
export type ExtractionRequestInput<
  Model extends ExtractionModel = ExtractionModel,
  Fields extends ExtractionFields = ExtractionFields,
> = Omit<ExtractionRequest<Model, Fields>, "native"> & {
  readonly native?: NoInfer<ExtractionModelOptions<Model>>
}

export class ExtractionResponse extends Schema.Class<ExtractionResponse>("Extraction.Response")({
  answers: Schema.Record(Schema.String, Schema.Record(Schema.String, Schema.Unknown)),
  usage: Schema.optional(Usage),
  native: Schema.optional(NativeMetadata),
}) {}

export type ExtractionResponseFor<Fields extends ExtractionFields> = Omit<ExtractionResponse, "answers"> & {
  readonly answers: ExtractionAnswersFor<Fields>
}

// ---------------------------------------------------------------------------
// Call API
// ---------------------------------------------------------------------------

/** Normalize extraction request input into a plain `ExtractionRequest`. */
export const request = <const Model extends ExtractionModel, const Fields extends ExtractionFields>(
  input: ExtractionRequestInput<Model, Fields>,
): ExtractionRequest<Model, Fields> => ({ ...input })

const validate = Schema.decodeUnknownSync(ExtractionRequestSchema)

export function generate<const Model extends ExtractionModel, const Fields extends ExtractionFields>(
  input: ExtractionRequestInput<Model, Fields>,
): Effect.Effect<ExtractionResponseFor<Fields>, AIError, RequestExecutor.Http>
export function generate(input: ExtractionRequestInput) {
  return Effect.gen(function* () {
    const executor = yield* RequestExecutor.current
    const built = yield* tryRequest(() => {
      const normalized = request(input)
      validate(normalized)
      return normalized
    })
    return yield* built.model.route.generate(built, executor.execute)
  })
}

export const Extraction = {
  request,
  generate,
} as const
