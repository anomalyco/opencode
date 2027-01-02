export * as WebSearchMcp from "./mcp.js"

import { isRecord } from "@opencode/util/record"
import { Duration, Effect, Option, Schema, Scope } from "effect"
import { makeParser } from "effect/encoding/Sse"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { collectBoundedResponseBody } from "../../tool/http-body.js"

export const MAX_RESPONSE_BYTES = 256 * 1024

export const TextOutput = Schema.Struct({
  content: Schema.Array(Schema.Struct({ type: Schema.Literal("text"), text: Schema.String })),
})

const decodeMessage = Schema.decodeUnknownOption(Schema.fromJsonString(Schema.Unknown))

// MCP servers report failures, such as an exhausted keyless quota, in a 200 response: either a result with `isError`
// or a JSON-RPC `error`.
export class ToolError extends Schema.TaggedError<ToolError>()("WebSearchMcp.ToolError", {
  message: Schema.String,
}) {}

const ToolStatus = Schema.Struct({
  isError: Schema.Boolean.pipe(Schema.optional),
  content: Schema.Array(Schema.Struct({ text: Schema.String.pipe(Schema.optional) })).pipe(Schema.optional),
})
const decodeToolStatus = Schema.decodeUnknownEffect(ToolStatus)

// A server may send notifications and requests ahead of the response on the same stream; only a message with an id
// and no method answers the call.
function extractResult(body: string): { readonly result: unknown } | { readonly error: ToolError } | undefined {
  const parse = (payload: string) => {
    const trimmed = payload.trim()
    if (!trimmed.startsWith("{")) return undefined
    const message = Option.getOrUndefined(decodeMessage(trimmed))
    if (!isRecord(message) || !("id" in message) || "method" in message) return undefined
    if (isRecord(message.error))
      return {
        error: new ToolError({
          message: typeof message.error.message === "string" ? message.error.message : "MCP request failed",
        }),
      }
    if (!("result" in message)) return undefined
    return { result: message.result }
  }
  let response = parse(body)
  if (response) return response
  const parser = makeParser((event) => {
    if (event._tag === "Event") response ??= parse(event.data)
  })
  // Some providers close the body without the final event delimiter.
  parser.feed(body + "\n\n")
  return response
}

export const parseResponse = <F extends Schema.Struct.Fields>(body: string, result: Schema.Struct<F>) =>
  Effect.gen(function* () {
    const extracted = extractResult(body)
    if (!extracted) return undefined
    if ("error" in extracted) return yield* Effect.fail(extracted.error)
    return yield* Schema.decodeUnknownEffect(result)(extracted.result)
  })

export const postJson = (
  url: string,
  body: unknown,
  headers: Record<string, string> = {},
  accept = "application/json, text/event-stream",
) =>
  HttpClientRequest.post(url).pipe(
    HttpClientRequest.accept(accept),
    HttpClientRequest.setHeaders(headers),
    HttpClientRequest.bodyJsonUnsafe(body),
  )

export const readBody = (response: HttpClientResponse.HttpClientResponse, label: string) =>
  collectBoundedResponseBody(
    response,
    MAX_RESPONSE_BYTES,
    () => new Error(`${label} response exceeded ${MAX_RESPONSE_BYTES} bytes`),
  )

export const withTimeout =
  (label: string) =>
  <A, E, R>(effect: Effect.Effect<A, E, R | Scope.Scope>) =>
    effect.pipe(
      Effect.scoped,
      Effect.timeoutOrElse({
        duration: Duration.seconds(25),
        orElse: () => Effect.fail(new Error(`${label} request timed out`)),
      }),
    )

export const call = <F extends Schema.Struct.Fields, R extends Schema.Struct.Fields>(
  http: HttpClient.HttpClient,
  url: string,
  tool: string,
  schema: { readonly input: Schema.Struct<F>; readonly output: Schema.Struct<R> },
  value: Schema.Struct.Type<F>,
  headers: Record<string, string> = {},
) =>
  Effect.gen(function* () {
    const args = yield* Schema.encodeEffect(schema.input)(value)
    const request = postJson(
      url,
      { jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: tool, arguments: args } },
      headers,
    )
    const response = yield* HttpClient.withScope(HttpClient.filterStatusOk(http)).execute(request)
    const body = yield* readBody(response, tool)
    const extracted = extractResult(body.toString("utf8"))
    if (!extracted) return undefined
    if ("error" in extracted) return yield* Effect.fail(extracted.error)
    const status = yield* decodeToolStatus(extracted.result)
    if (status.isError)
      return yield* new ToolError({
        message:
          status.content?.flatMap((item) => (item.text ? [item.text] : [])).join("\n") || `${tool} returned an error`,
      })
    return yield* Schema.decodeUnknownEffect(schema.output)(extracted.result)
  }).pipe(withTimeout(tool))
