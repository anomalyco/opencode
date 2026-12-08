export * as OpencodeBatches from "./opencode-batches.js"

import { Effect, Schema } from "effect"
import { type HttpClient, HttpClientResponse } from "effect/http"
import { ConsoleAccess } from "../../console-access.js"
import { ModelBatch } from "../../model-batch.js"

/** The Batch API's most requests per batch (https://opencode.ai/docs/console/api/batches#limits). */
const MAX_REQUESTS = 50_000
/** Rows per results page, the Batch API's most. */
const PAGE = 1000

const Problem = Schema.Struct({ error: Schema.Struct({ message: Schema.String }) })
const Submitted = Schema.Struct({ id: Schema.String })
const Row = Schema.Struct({
  custom_id: Schema.String,
  response: Schema.optional(Schema.Unknown),
  error: Schema.optional(Schema.Struct({ code: Schema.optional(Schema.String), message: Schema.String })),
})
const Page = Schema.Struct({
  data: Schema.Array(Row),
  has_more: Schema.Boolean,
  next_cursor: Schema.NullOr(Schema.String),
})
const Completion = Schema.Struct({
  choices: Schema.Array(
    Schema.Struct({
      message: Schema.Struct({ content: Schema.optional(Schema.NullOr(Schema.String)) }),
      finish_reason: Schema.optional(Schema.NullOr(Schema.String)),
    }),
  ),
})

/** Where the Batch API is and how to sign a call to it, resolved on every call so a refreshed token is the one sent. */
export interface Console {
  readonly server: string
  readonly headers: Record<string, string>
}

/** The Batch API's root beside the Console, `https://opencode.ai/inference/v1` for `https://opencode.ai/console`. */
export const root = (server: string) => `${new URL(server).origin}/inference/v1`

/** A Chat Completions request for one call, its answer held to `schema` when it has one. */
export const body = (request: ModelBatch.Request) => ({
  messages: [
    ...(request.system === undefined ? [] : [{ role: "system", content: request.system }]),
    { role: "user", content: request.prompt },
  ],
  max_completion_tokens: request.maxOutputTokens,
  ...(request.schema === undefined
    ? {}
    : { response_format: { type: "json_schema", json_schema: { name: "output", schema: request.schema } } }),
})

/** A results row as an outcome: the answer's text, or why there is none. */
export const outcome = (row: typeof Row.Type): ModelBatch.Outcome => {
  if (row.error !== undefined) return { customID: row.custom_id, error: row.error.message }
  const decoded = Schema.decodeUnknownOption(Completion)(row.response)
  const choice = decoded._tag === "Some" ? decoded.value.choices[0] : undefined
  const text = choice?.message.content ?? undefined
  if (text !== undefined && text !== "") return { customID: row.custom_id, text }
  return {
    customID: row.custom_id,
    error:
      choice?.finish_reason === "length"
        ? "The answer ran out of output tokens before it started"
        : "The model returned no answer",
  }
}

/** The Console Batch API as a `ModelBatch.Backend` for the `opencode` provider. */
export const backend = (
  http: HttpClient.HttpClient,
  resolve: Effect.Effect<Console, ModelBatch.BatchError>,
): ModelBatch.Backend => {
  const send = (method: "GET" | "POST", path: string, body?: object) =>
    resolve.pipe(
      Effect.flatMap((console) =>
        ConsoleAccess.request(http, {
          url: `${root(console.server)}${path}`,
          method,
          headers: console.headers,
          ...(body === undefined ? {} : { body }),
        }).pipe(
          Effect.mapError(
            (cause) =>
              new ModelBatch.BatchError({
                message: `OpenCode Console couldn't be reached: ${String(cause)}`,
                limit: false,
                retryable: true,
              }),
          ),
        ),
      ),
    )
  /**
   * A refusal in Console's words. On submit, no balance, a full set of open batches or a rate limit refuses another
   * batch the same way, so it's a limit; while reading a batch that's already running, a 429 or a 5xx only means trying
   * again.
   */
  const refused = (response: HttpClientResponse.HttpClientResponse, submit = false) =>
    ConsoleAccess.problem(response, Problem).pipe(
      Effect.flatMap((problem) =>
        Effect.fail(
          new ModelBatch.BatchError({
            message: problem?.error.message ?? `OpenCode Console answered ${response.status}`,
            limit: submit && (response.status === 402 || response.status === 429),
            retryable: response.status >= 500 || (!submit && response.status === 429),
          }),
        ),
      ),
    )
  const decode =
    <A>(schema: Schema.Decoder<A>) =>
    (response: HttpClientResponse.HttpClientResponse) =>
      HttpClientResponse.schemaBodyJson(schema)(response).pipe(
        Effect.mapError(
          () =>
            new ModelBatch.BatchError({ message: "OpenCode Console answered in an unexpected shape", limit: false }),
        ),
      )
  const page = (id: string, cursor: string | undefined, limit: number) =>
    send(
      "GET",
      `/batches/${encodeURIComponent(id)}/results?limit=${limit}${cursor === undefined ? "" : `&cursor=${encodeURIComponent(cursor)}`}`,
    )
  return {
    maxRequests: MAX_REQUESTS,
    submit: (input) =>
      send("POST", "/batches", {
        endpoint: "/v1/chat/completions",
        model: input.model,
        requests: input.requests.map((request) => ({ custom_id: request.customID, body: body(request) })),
      }).pipe(
        Effect.flatMap((response) => (response.status === 202 ? decode(Submitted)(response) : refused(response, true))),
        Effect.scoped,
      ),
    // The first results page answers 409 until the batch ended and its results were charged.
    status: (id) =>
      page(id, undefined, 1).pipe(
        Effect.flatMap((response) =>
          response.status === 409
            ? Effect.succeed({ ended: false })
            : response.status === 200
              ? Effect.succeed({ ended: true })
              : refused(response),
        ),
        Effect.scoped,
      ),
    results: (id) =>
      Effect.gen(function* () {
        const outcomes: Array<ModelBatch.Outcome> = []
        let cursor: string | undefined
        do {
          const read = yield* page(id, cursor, PAGE).pipe(
            Effect.flatMap((response) => (response.status === 200 ? decode(Page)(response) : refused(response))),
            Effect.scoped,
          )
          outcomes.push(...read.data.map(outcome))
          cursor = read.has_more && read.next_cursor !== null ? read.next_cursor : undefined
        } while (cursor !== undefined)
        return outcomes
      }),
    cancel: (id) =>
      send("POST", `/batches/${encodeURIComponent(id)}/cancel`).pipe(
        // A batch that already ended has nothing left to cancel.
        Effect.flatMap((response) =>
          response.status === 200 || response.status === 409 ? Effect.void : refused(response),
        ),
        Effect.scoped,
      ),
  }
}
