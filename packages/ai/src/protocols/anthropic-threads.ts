import { Effect, Option, Schema, Stream } from "effect"
import type { Scope } from "effect"
import { Headers } from "effect/http"
import type { AIError, TextRequest } from "../schema/index.js"
import { Send } from "../route/send.js"
import type { HttpTransport } from "../route/transport/http.js"
import type {
  ChannelCheckpoint,
  Continuation,
  ContinuationAttempt,
  TransportExecution,
  TransportPrepareInput,
  TransportRuntime,
} from "../route/transport/index.js"
import { ProviderShared } from "./shared.js"

/**
 * Anthropic message threads: the server keeps the conversation, so a request that only appends to the previous one
 * sends its new messages and `thread: { type: "continue", previous_message_id }` instead of the whole history. The
 * thread fixes `system` and `tools` from its `create` request, so a continue omits them.
 */
export const BETA = "message-threads-2026-08-12"
const PROTOCOL = "anthropic-messages.thread.v1"
const VERSION = 1

// Anthropic rejects a continuation it can no longer serve with one of these; a new thread replays the history.
const RECREATE = new Set([
  "thread_already_continued",
  "thread_not_found",
  "thread_continue_in_flight",
  "thread_fingerprint_mismatch",
])

type JsonBody = Readonly<Record<string, unknown>>
type Mode = "create" | "continue" | "none"

interface CheckpointValue {
  readonly version: typeof VERSION
  /** The reply to continue from. */
  readonly id: string
  /** Hash of every field the thread fixes. */
  readonly fixed: string
  /** Hash of each message the thread holds, the reply last, as they replay in the next request. */
  readonly messages: ReadonlyArray<string>
}

export interface Prepared {
  /** Signs a body sent with the given `anthropic-beta` header. */
  readonly sign: (bodyText: string, betas: string) => Effect.Effect<Headers.Headers, AIError>
  readonly continuation: Continuation
  readonly url: string
  readonly body: JsonBody & { readonly messages: ReadonlyArray<unknown> }
  readonly headers: Headers.Headers
}

/**
 * The plain request, with thread state when the caller bound a continuation, the model keeps threads and the body
 * allows one. Undefined when no continuation is bound, so the route prepares as usual.
 */
export const prepare = <Body>(
  input: TransportPrepareInput<Body>,
  framing: HttpTransport.HttpPrepared<string>["framing"],
) =>
  Effect.gen(function* () {
    const continuation = input.continuation
    if (!continuation) return undefined
    const parts = yield* Send.jsonParts(input)
    const http: HttpTransport.HttpPrepared<string> = {
      request: yield* ProviderShared.jsonPostEffect({
        url: parts.url,
        body: parts.bodyText(),
        headers: parts.headers,
        encoding: input.request.http?.encoding,
      }),
      framing,
      middleware: input.middleware,
    }
    if (!enabled(input.request, parts.url)) return http
    const body = parts.jsonBody
    if (!ProviderShared.isRecord(body) || !Array.isArray(body.messages)) return http
    // Server-side compaction rewrites the history the thread holds.
    if (body.context_management !== undefined || body.messages.some(hasCompaction)) return http
    const thread: Prepared = {
      sign: (bodyText: string, betas: string) =>
        Send.signedHeaders(
          {
            ...input,
            request: {
              ...input.request,
              http: { ...input.request.http, headers: { ...input.request.http?.headers, "anthropic-beta": betas } },
            },
          },
          parts.url,
          bodyText,
        ),
      continuation,
      url: parts.url,
      body: { ...body, messages: body.messages },
      headers: parts.headers,
    }
    return { ...http, thread }
  })

// On for Anthropic's own API unless the model says otherwise. A gateway or other Anthropic-compatible host
// may drop or reject `thread`, so it opts in with `capabilities.messageThreads`.
const enabled = (request: TextRequest, url: string) =>
  request.model.capabilities?.messageThreads ?? URL.parse(url)?.hostname === "api.anthropic.com"

export const execute = (
  sendHttp: (
    prepared: HttpTransport.HttpPrepared<string>,
    request: TextRequest,
    runtime: TransportRuntime,
  ) => Effect.Effect<TransportExecution<string>, AIError, Scope.Scope>,
  plain: HttpTransport.HttpPrepared<string>,
  prepared: Prepared,
  request: TextRequest,
  runtime: TransportRuntime,
): Effect.Effect<TransportExecution<string>, AIError, Scope.Scope> =>
  Effect.gen(function* () {
    const attempt = yield* prepared.continuation.start
    if (attempt.disabled) return yield* sendHttp(plain, request, runtime)

    const betas = betaList(prepared.headers)
    const fixed = hash(fixedFields(prepared.url, betas, prepared.body))
    const messages = prepared.body.messages.map((message) => hash(canonicalJson(comparable(message))))
    const previous = checkpointValue(attempt.checkpoint)
    const delta = previous ? incremental(previous, fixed, messages) : undefined

    const send = (mode: Mode): Effect.Effect<TransportExecution<string>, AIError, Scope.Scope> =>
      Effect.gen(function* () {
        if (mode === "none") return yield* sendHttp(plain, request, runtime)
        const body =
          mode === "continue" && previous && delta !== undefined
            ? {
                ...withoutFixed(prepared.body),
                messages: prepared.body.messages.slice(delta),
                thread: { type: "continue", previous_message_id: previous.id },
              }
            : { ...prepared.body, thread: { type: "create" } }
        const bodyText = ProviderShared.encodeJson(body)
        const headers = yield* prepared.sign(bodyText, [...betas, BETA].join(","))
        yield* Effect.logDebug("anthropic message thread", {
          mode,
          bytes: bodyText.length,
        })
        const execution = yield* sendHttp(
          {
            ...plain,
            request: yield* ProviderShared.jsonPostEffect({
              url: prepared.url,
              body: bodyText,
              headers,
              encoding: request.http?.encoding,
            }),
          },
          request,
          runtime,
        )
        return observe(execution, attempt, fixed, messages)
      }).pipe(
        Effect.catch((error) => {
          const next = recovery(mode, error)
          if (next === undefined) return Effect.fail(error)
          return Effect.logDebug("anthropic message thread rejected", { mode, next, code: threadCode(error) }).pipe(
            Effect.andThen(next === "none" ? attempt.disable : Effect.void),
            Effect.andThen(send(next)),
          )
        }),
      )

    return yield* send(delta === undefined ? "create" : "continue")
  })

// The reply becomes the next request's continuation point once the response was read to its end.
const observe = (
  execution: TransportExecution<string>,
  attempt: ContinuationAttempt,
  fixed: string,
  messages: ReadonlyArray<string>,
): TransportExecution<string> => {
  const reply = replyBuilder()
  return {
    ...execution,
    frames: execution.frames.pipe(
      Stream.tap((frame) => {
        const done = reply.observe(frame)
        if (!done) return Effect.void
        const result = reply.result()
        if (!result) return Effect.void
        return attempt.stage({
          protocol: PROTOCOL,
          value: {
            version: VERSION,
            id: result.id,
            fixed,
            messages: [...messages, hash(canonicalJson(comparable(result.message)))],
          } satisfies CheckpointValue,
        })
      }),
    ),
    complete: attempt.complete,
  }
}

/** How many leading messages the thread already holds, when the request only appends to it. */
const incremental = (previous: CheckpointValue, fixed: string, messages: ReadonlyArray<string>) => {
  if (previous.fixed !== fixed) return undefined
  if (messages.length <= previous.messages.length) return undefined
  if (!previous.messages.every((message, index) => message === messages[index])) return undefined
  return previous.messages.length
}

const recovery = (mode: Mode, error: AIError): Mode | undefined => {
  if (mode === "none") return undefined
  const code = threadCode(error)
  if (code !== undefined && RECREATE.has(code)) return mode === "continue" ? "create" : "none"
  if (code?.startsWith("thread_")) return "none"
  // A host that does not know threads rejects the field without a code.
  if (code === undefined && error.status === 400 && /thread/i.test(`${error.message} ${error.reason.body ?? ""}`))
    return "none"
  return undefined
}

const threadCode = (error: AIError) => {
  const body = error.reason.body === undefined ? undefined : decodeJson(error.reason.body)
  if (!ProviderShared.isRecord(body) || !ProviderShared.isRecord(body.error)) return undefined
  const details = body.error.details
  if (!ProviderShared.isRecord(details) || typeof details.error_code !== "string") return undefined
  return details.error_code
}

const decodeJson = (value: string) => Option.getOrUndefined(Schema.decodeUnknownOption(ProviderShared.Json)(value))

const checkpointValue = (checkpoint: ChannelCheckpoint | undefined): CheckpointValue | undefined => {
  if (checkpoint?.protocol !== PROTOCOL || !ProviderShared.isRecord(checkpoint.value)) return undefined
  const value = checkpoint.value
  if (value.version !== VERSION || typeof value.id !== "string" || typeof value.fixed !== "string") return undefined
  if (!Array.isArray(value.messages) || !value.messages.every((item) => typeof item === "string")) return undefined
  return { version: VERSION, id: value.id, fixed: value.fixed, messages: value.messages }
}

const betaList = (headers: Headers.Headers) =>
  (headers["anthropic-beta"] ?? "")
    .split(",")
    .map((item) => item.trim())
    .filter((item) => item.length > 0 && item !== BETA)

const withoutFixed = (body: JsonBody) =>
  Object.fromEntries(Object.entries(body).filter(([key]) => key !== "system" && key !== "tools" && key !== "messages"))

// Everything but the messages and this response's own output budget is fixed for the thread's life. Cache markers
// move between requests without changing what the model sees.
const fixedFields = (url: string, betas: ReadonlyArray<string>, body: JsonBody) => {
  const { messages: _messages, max_tokens: _maxTokens, system, tools, ...rest } = body
  return canonicalJson({
    url,
    betas: [...betas].sort(),
    body: {
      ...rest,
      system: Array.isArray(system) ? system.map(uncached) : system,
      tools: Array.isArray(tools) ? tools.map(uncached) : tools,
    },
  })
}

const uncached = (value: unknown) => {
  if (!ProviderShared.isRecord(value)) return value
  const { cache_control: _cacheControl, ...rest } = value
  return rest
}

const hasCompaction = (message: unknown) =>
  ProviderShared.isRecord(message) &&
  Array.isArray(message.content) &&
  message.content.some((block) => ProviderShared.isRecord(block) && block.type === "compaction")

/** A message as the model reads it: what a replay may restate differently, such as cache markers, is dropped. */
const comparable = (message: unknown) => {
  if (!ProviderShared.isRecord(message)) return message
  const content = typeof message.content === "string" ? [{ type: "text", text: message.content }] : message.content
  return { ...message, content: Array.isArray(content) ? content.map(comparableBlock) : content }
}

const comparableBlock = (block: unknown): unknown => {
  if (!ProviderShared.isRecord(block)) return block
  if (block.type === "text") return { type: block.type, text: block.text }
  if (block.type === "thinking") return { type: block.type, thinking: block.thinking, signature: block.signature }
  if (block.type === "redacted_thinking") return { type: block.type, data: block.data }
  if (block.type === "tool_use" || block.type === "server_tool_use")
    return { type: block.type, id: block.id, name: block.name, input: block.input }
  const rest = uncached(block)
  if (!ProviderShared.isRecord(rest)) return rest
  if (rest.type === "tool_result")
    return { ...rest, content: Array.isArray(rest.content) ? rest.content.map(comparableBlock) : rest.content }
  if (rest.type === "tool_addition" && ProviderShared.isRecord(rest.tool))
    return { ...rest, tool: { ...rest.tool, definition: uncached(rest.tool.definition) } }
  return rest
}

/** Rebuilds the assistant message from the stream, as the next request replays it. */
const replyBuilder = () => {
  const blocks: Array<Record<string, unknown>> = []
  const inputs = new Map<number, string>()
  const signed = new Set<number>()
  let id: string | undefined
  let invalid = false
  const observe = (frame: string) => {
    const event = decodeJson(frame)
    if (!ProviderShared.isRecord(event)) return false
    const index = typeof event.index === "number" ? event.index : undefined
    if (
      event.type === "message_start" &&
      ProviderShared.isRecord(event.message) &&
      typeof event.message.id === "string"
    )
      id = event.message.id
    if (event.type === "content_block_start" && index !== undefined && ProviderShared.isRecord(event.content_block))
      blocks[index] = { ...event.content_block }
    const block = index === undefined ? undefined : blocks[index]
    if (event.type === "content_block_delta" && block && index !== undefined && ProviderShared.isRecord(event.delta)) {
      const delta = event.delta
      if (delta.type === "text_delta" && typeof delta.text === "string") block.text = `${block.text ?? ""}${delta.text}`
      if (delta.type === "thinking_delta" && typeof delta.thinking === "string")
        block.thinking = `${block.thinking ?? ""}${delta.thinking}`
      if (delta.type === "signature_delta" && typeof delta.signature === "string") {
        block.signature = signed.has(index) ? `${block.signature ?? ""}${delta.signature}` : delta.signature
        signed.add(index)
      }
      if (delta.type === "input_json_delta" && typeof delta.partial_json === "string")
        inputs.set(index, `${inputs.get(index) ?? ""}${delta.partial_json}`)
    }
    if (event.type === "content_block_stop" && block && index !== undefined) {
      const input = inputs.get(index)
      if (input !== undefined && input.length > 0) {
        const parsed = decodeJson(input)
        if (parsed === undefined) invalid = true
        block.input = parsed
      }
    }
    return event.type === "message_stop"
  }
  const result = () => {
    if (invalid || id === undefined) return undefined
    return { id, message: { role: "assistant", content: blocks.filter((block) => block !== undefined) } }
  }
  return { observe, result }
}

/** JSON with sorted keys and undefined fields dropped, so equal values encode to equal strings. */
const canonicalJson = (value: unknown): string => {
  if (value === undefined) return "undefined"
  if (Array.isArray(value)) return `[${value.map(canonicalJson).join(",")}]`
  if (!ProviderShared.isRecord(value)) return ProviderShared.encodeJson(value)
  return `{${Object.keys(value)
    .filter((key) => value[key] !== undefined)
    .sort()
    .map((key) => `${ProviderShared.encodeJson(key)}:${canonicalJson(value[key])}`)
    .join(",")}}`
}

// Two 53-bit hashes: no crypto dependency, which the package avoids so it loads where `node:crypto` doesn't.
const hash = (text: string) => `${text.length}:${cyrb53(text, 0x9e3779b9)}:${cyrb53(text, 0x85ebca6b)}`

const cyrb53 = (text: string, seed: number) => {
  let h1 = 0xdeadbeef ^ seed
  let h2 = 0x41c6ce57 ^ seed
  for (let i = 0; i < text.length; i++) {
    const ch = text.charCodeAt(i)
    h1 = Math.imul(h1 ^ ch, 2654435761)
    h2 = Math.imul(h2 ^ ch, 1597334677)
  }
  h1 = Math.imul(h1 ^ (h1 >>> 16), 2246822507) ^ Math.imul(h2 ^ (h2 >>> 13), 3266489909)
  h2 = Math.imul(h2 ^ (h2 >>> 16), 2246822507) ^ Math.imul(h1 ^ (h1 >>> 13), 3266489909)
  return (4294967296 * (2097151 & h2) + (h1 >>> 0)).toString(36)
}

export * as AnthropicThreads from "./anthropic-threads.js"
