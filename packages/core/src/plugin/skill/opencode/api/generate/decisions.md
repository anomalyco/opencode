# generate/decisions

## POST /api/experimental/generate/decisions (experimental)

Ask a decision model typed predicate, choice and score questions about the input and return one probability-bearing answer per question, in question order. Stateless: nothing is stored.

Body:
- `model: Model.Ref`
- `input: Generate.DecisionPart[]` The evidence every question is asked about, in order
- `questions: Generate.DecisionQuestion[]` Question names must be unique; duplicates fail with InvalidRequestError

Returns: `GenerateDecisionsResponse`

## Types

- `Generate.ChoiceAnswer`: `{ type: "choice"; name: string; choice: Generate.ChoiceValue; probabilities: { value, probability }[]; confidence: number }`
- `Generate.ChoiceQuestion`: `{ type: "choice"; name: string; instructions: string; choices: { value, description }[] }` Pick one value from a fixed set
- `Generate.ChoiceValue`: `string | boolean` Choice values are typed: true and "true" are different values
- `Generate.DecisionAnswer`: `Generate.PredicateAnswer | Generate.ChoiceAnswer | Generate.ScoreAnswer | Generate.ErrorAnswer`
- `Generate.DecisionFilePart`: `{ type: "file"; data: string; mime: string; name?: string }`
- `Generate.DecisionJsonPart`: `{ type: "json"; value: unknown }`
- `Generate.DecisionPart`: `Generate.DecisionTextPart | Generate.DecisionJsonPart | Generate.DecisionFilePart`
- `Generate.DecisionQuestion`: `Generate.PredicateQuestion | Generate.ChoiceQuestion | Generate.ScoreQuestion`
- `Generate.DecisionResult`: `{ answers: Generate.DecisionAnswer[]; cost?: number; tokens?: Generate.Usage; native?: Record<string, unknown> }`
- `Generate.DecisionTextPart`: `{ type: "text"; text: string }`
- `Generate.ErrorAnswer`: `{ type: "error"; name: string; reason: string; message?: string }` This one question has no answer; the other answers still came back
- `Generate.PredicateAnswer`: `{ type: "predicate"; name: string; probability: number }`
- `Generate.PredicateQuestion`: `{ type: "predicate"; name: string; instructions: string; criteria?: { true, false } }` The probability that a statement is true
- `Generate.ScoreAnswer`: `{ type: "score"; name: string; score: number; probabilities: { value, label, probability }[]; confidence: number }`
- `Generate.ScoreQuestion`: `{ type: "score"; name: string; instructions: string; levels: { label, description }[] }` Place the input on ordered levels, lowest first
- `Generate.Usage`: `{ input?: number; output?: number }` Token counts, when the provider reports them
- `GenerateDecisionsResponse`: `{ data: Generate.DecisionResult }`
- `Model.Ref`: `{ id: string; providerID: string; variant?: string }`
