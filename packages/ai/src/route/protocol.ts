import { Effect, Schema } from "effect"
import {
  UnknownOptions,
  mergeJsonRecords,
  type AIError,
  type LanguageModelSanitizerCompatibility,
  type NativeOptions,
  type StreamEvent,
  type LLMRequest,
  type ProtocolID,
} from "../schema/index.js"
import { flattenRequest, invalidRequest } from "../protocols/shared.js"
import { isRecord } from "../utils/record.js"
import type { ToolUpdateEncoding } from "../tool-updates.js"

/**
 * The semantic API contract of one model server family.
 *
 * A `Protocol` owns the parts of a route that are intrinsic to "what does
 * this API look like": how a common `LLMRequest` becomes a provider-native
 * body and how the streaming response decodes back into common `StreamEvent`s.
 *
 * Examples:
 *
 * - `OpenAIChat.protocol` — chat completions style
 * - `OpenResponses.protocol` — provider-neutral Responses API baseline
 * - `OpenAIResponses.protocol` — OpenAI extensions to that baseline
 * - `AnthropicMessages.protocol` — messages API with content blocks
 * - `Gemini.protocol` — generateContent
 * - `BedrockConverse.protocol` — Converse with binary event-stream framing
 *
 * A `Protocol` is **not** a deployment. It does not know which URL, which
 * headers, or which auth scheme to use. Those are deployment concerns owned
 * by the provider's `Api` along with the chosen `Endpoint`, `Auth`,
 * and `Framing`. This separation is what lets DeepSeek, TogetherAI, Cerebras,
 * etc. all reuse `OpenAIChat.protocol` without forking 300 lines per provider.
 *
 * The four type parameters reflect the pipeline:
 *
 * - `Body` — provider-native request body. The text runtime JSON-encodes it.
 * - `Frame` — one unit of the framed response stream. SSE: a JSON data
 *   string. AWS event stream: a parsed binary frame.
 * - `Event` — schema-decoded provider event produced from one frame.
 * - `State` — accumulator threaded through `stream.step` to translate event
 *   sequences into `StreamEvent` sequences.
 */
export interface Protocol<Body, Frame, Event, State> {
  /** Stable id for the wire protocol implementation. */
  readonly id: ProtocolID
  /** Request side: how to build the provider-native body. */
  readonly body: ProtocolBody<Body>
  /** Response side: streaming state machine. */
  readonly stream: ProtocolStream<Frame, Event, State>
  /** Whether `body.from` lowers `Message.effort(...)` markers; wrappers around another `body.from` must forward it. */
  readonly supportsEffortUpdates?: (request: LLMRequest) => boolean
  /** Tool changes `body.from` can send in place of `Message.tools(...)` markers; wrappers around another `body.from` must forward it. */
  readonly toolUpdates?: ToolUpdateEncoding
  /** Whether `body.from` sends tool namespaces natively; otherwise `make` hands it flattened requests. Wrappers around another `body.from` must forward it. */
  readonly namespaces?: boolean
  /** Tool schema sanitizer for every model on this protocol unless the model's compatibility sets one; wrappers around another `body.from` must forward it. */
  readonly sanitizer?: LanguageModelSanitizerCompatibility
  /** The `native` keys `body.from` maps; `UnknownOptions` decides what happens to the rest. Unset reads `native` itself. Wrappers add their own keys to the ones they wrap. */
  readonly nativeKeys?: ReadonlyArray<string>
  /** The body field the wire format takes extra model parameters in, for the `native` keys `body.from` doesn't map; the top level when unset. */
  readonly nativeField?: string
}

export interface ProtocolBody<Body> {
  /** Build the provider-native body from a common `LLMRequest`. */
  readonly from: (request: LLMRequest) => Effect.Effect<Body, AIError>
}

export interface ProtocolStream<Frame, Event, State> {
  /** Schema for one decoded streaming event, decoded from a transport frame. */
  readonly event: Schema.Codec<Event, Frame>
  /** Initial parser state. Called once per response with the resolved request. */
  readonly initial: (request: LLMRequest) => State
  /** Translate one event into emitted `StreamEvent`s plus the next state. */
  readonly step: (state: State, event: Event) => Effect.Effect<readonly [State, ReadonlyArray<StreamEvent>], AIError>
  /** Optional request-completion signal for transports that do not end naturally. */
  readonly terminal?: (event: Event) => boolean
  /** Optional effectful flush emitted when the framed stream ends. */
  readonly onHalt?: (state: State) => Effect.Effect<ReadonlyArray<StreamEvent>, AIError>
}

/**
 * Construct a `Protocol` from its body and stream pieces:
 *
 * - `body.from` builds the provider body from the common `LLMRequest`.
 * - `stream.event` infers the decoded streaming event and the wire frame.
 * - `stream.initial`, `stream.step`, and `stream.onHalt` infer the parser state.
 *
 * Provider implementations should usually call `Protocol.make({ ... })`
 * without explicit type arguments; the schemas and parser functions are the
 * source of truth.
 */
export const make = <Body, Frame, Event, State>(
  input: Protocol<Body, Frame, Event, State>,
): Protocol<Body, Frame, Event, State> =>
  input.namespaces
    ? input
    : { ...input, body: { ...input.body, from: (request) => input.body.from(flattenRequest(request)) } }

/**
 * Splits `native` by the keys a protocol maps and applies `UnknownOptions` to the rest: `passthrough` returns them as
 * `unknown`, `ignore` drops them from `native` and `error` fails. A protocol without `known` keys reads `native` itself.
 */
export const nativeOptions = Effect.fnUntraced(function* (
  known: ReadonlyArray<string> | undefined,
  native: NativeOptions | undefined,
) {
  const unknown = Object.fromEntries(
    Object.entries(native ?? {}).filter(
      ([key, value]) => value !== undefined && known !== undefined && !known.includes(key),
    ),
  )
  const keys = Object.keys(unknown)
  if (keys.length === 0) return { native, unknown }
  const mode = yield* UnknownOptions
  if (mode === "error")
    return yield* invalidRequest(
      `Unknown native options: ${keys.join(", ")}. Set unknownOptions to "passthrough" or "ignore" to send or drop them.`,
    )
  if (mode === "ignore")
    return {
      native: Object.fromEntries(Object.entries(native ?? {}).filter(([key]) => !keys.includes(key))),
      unknown: {},
    }
  return { native, unknown }
})

/** `body` with `unknown` native keys merged under it, so a mapped field wins over a raw key it collides with. */
export const withNative = <Body>(
  protocol: Pick<Protocol<Body, unknown, unknown, unknown>, "nativeField">,
  unknown: Record<string, unknown>,
  body: Body,
): Body => {
  if (Object.keys(unknown).length === 0 || !isRecord(body)) return body
  const field = protocol.nativeField
  // The extra keys are unknown to the body schema by definition, so the result keeps the protocol's body type.
  return (
    field === undefined
      ? mergeJsonRecords(unknown, body)
      : { ...body, [field]: mergeJsonRecords(unknown, isRecord(body[field]) ? body[field] : undefined) }
  ) as Body
}

export const jsonEvent = <const S extends Schema.Top>(schema: S) => Schema.fromJsonString(schema)

export * as Protocol from "./protocol.js"
