import { internal } from "./api-internal.js"
import { Context, Effect, Option } from "effect"
import type {
  DecisionAnswer,
  DecisionOptions,
  DecisionPart,
  DecisionQuestion,
  DecisionQuestions,
  DecisionRequest,
  DecisionResponse,
  DecisionResponseFor,
} from "./decision.js"
import { MediaIO } from "./media-io.js"
import { inlineRouteOf } from "./media-model.js"
import type { Model } from "./model.js"
import { isUnexecuted, retryEffect, type RetryOptions } from "./retry.js"
import { RequestExecutor } from "./route/executor.js"
import { AIError, mergeTransport, parseTimeouts, type Timeouts } from "./schema/index.js"

export type Execute = RequestExecutor.Interface["execute"]

export interface Interface {
  readonly generate: <Options extends DecisionOptions, const Questions extends DecisionQuestions>(
    request: DecisionRequest<Model<"decision", Options>, Questions>,
    options?: { readonly retry?: boolean | RetryOptions },
  ) => Effect.Effect<DecisionResponseFor<Questions>, AIError>
}

export const make = (execute: Execute, http: Context.Context<RequestExecutor.Http>): Interface => ({
  generate: Effect.fnUntraced(function* (request, options) {
    const api = internal(request.model.api)
    const route = inlineRouteOf<DecisionRequest, DecisionResponse>(request.model, api, request.apiKey)
    const timeout = mergeTransport(request.model.options, request).http?.timeout
    const timeouts =
      timeout === undefined
        ? undefined
        : yield* Option.match(parseTimeouts(timeout), {
            onNone: () =>
              Effect.fail(
                new AIError({
                  reason: new AIError.InvalidRequest({ message: "http.timeout is not a valid timeout" }),
                }),
              ),
            onSome: Effect.succeed,
          })
    const input = api.protocol.inlineMedia
      ? yield* Effect.forEach(request.input, (part) => materialize(part, http, timeouts))
      : request.input
    const response = yield* retryEffect(
      route.generate(input === request.input ? request : { ...request, input }, execute),
      options?.retry,
      isUnexecuted,
    )
    if (answersMatch(request.questions, response.answers))
      return response as DecisionResponseFor<typeof request.questions>
    return yield* new AIError({
      reason: new AIError.InvalidOutput({
        route: route.id,
        message: "Decision answers do not match the requested questions",
        cause: response.answers,
      }),
    })
  }),
})

const materialize = (
  part: DecisionPart,
  http: Context.Context<RequestExecutor.Http>,
  timeouts: Timeouts | undefined,
) =>
  part.type === "media" && part.media.source.type === "url"
    ? MediaIO.materialize(part.media).pipe(
        Effect.provideContext(http),
        (download) =>
          timeouts === undefined
            ? download
            : download.pipe(Effect.provideService(RequestExecutor.CurrentTimeout, timeouts)),
        Effect.map((media) => ({ ...part, media })),
      )
    : Effect.succeed(part)

/** Host bugs (a missing or extra answer, an option that wasn't offered, a score off the scale) fail the whole call. */
const answersMatch = (questions: ReadonlyArray<DecisionQuestion>, answers: ReadonlyArray<DecisionAnswer>) =>
  questions.length === answers.length &&
  questions.every((question, index) => {
    const answer = answers[index]
    if (answer.name !== question.name) return false
    if (answer.type === "error") return true
    if (question.type === "predicate") return answer.type === "predicate"
    if (question.type === "choice") {
      if (answer.type !== "choice") return false
      const values = question.choices.map((choice) => choice.value)
      return (
        values.includes(answer.choice) &&
        sameMembers(
          values,
          answer.probabilities.map((item) => item.value),
        )
      )
    }
    if (answer.type !== "score" || answer.score < 0 || answer.score > question.levels.length - 1) return false
    return sameMembers(
      question.levels.map((_, level) => level),
      answer.probabilities.map((item) => item.value),
    )
  })

const sameMembers = <A>(expected: ReadonlyArray<A>, received: ReadonlyArray<A>) =>
  expected.length === received.length &&
  new Set(received).size === received.length &&
  received.every((item) => expected.includes(item))

export * as DecisionClient from "./decision-client.js"
