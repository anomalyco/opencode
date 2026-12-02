import { Effect } from "effect"
import type {
  DecisionAnswer,
  DecisionModel,
  DecisionOptions,
  DecisionQuestion,
  DecisionQuestions,
  DecisionRequest,
  DecisionResponseFor,
} from "./decision.js"
import type { RequestExecutor } from "./route/executor.js"
import { AIError, InvalidProviderOutputError } from "./schema/index.js"
import { ModelHost } from "./model-host.js"

export type Execute = RequestExecutor.Interface["execute"]

export interface Interface {
  readonly generate: <Options extends DecisionOptions, const Questions extends DecisionQuestions>(
    request: DecisionRequest<DecisionModel<Options>, Questions>,
  ) => Effect.Effect<DecisionResponseFor<Questions>, AIError>
}

export const make = (execute: Execute): Interface => ({
  generate: Effect.fnUntraced(function* (request) {
    const route = request.model.route
    const response = yield* route.generate(request, execute)
    if (answersMatch(request.questions, response.answers))
      return response as DecisionResponseFor<typeof request.questions>
    return yield* new AIError({
      reason: new InvalidProviderOutputError({
        route: ModelHost.diagnosticID(request.model),
        message: "Decision answers do not match the requested questions",
        cause: response.answers,
      }),
    })
  }),
})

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
