import { Schema, type Effect } from "effect"
import {
  mergeJsonRecords,
  type AIError,
  type LanguageModelSanitizerCompatibility,
  type StreamEvent,
  type LLMRequest,
  type ProtocolID,
} from "../schema/index.js"
import { flattenRequest } from "../protocols/shared.js"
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
  /** Whether `body.from` sends async tools and `running` results; other routes fold them into ordinary calls. Wrappers around another `body.from` must forward it. */
  readonly asyncTools?: boolean
  /** Whether `body.from` sends tool namespaces natively; otherwise `make` hands it flattened requests. Wrappers around another `body.from` must forward it. */
  readonly namespaces?: boolean
  /** Tool schema sanitizer for every model on this protocol unless the model's compatibility sets one; wrappers around another `body.from` must forward it. */
  readonly sanitizer?: LanguageModelSanitizerCompatibility
  /** Whether `body.from` lowers `request.outputSchema` natively; wrappers around another `body.from` must forward it. */
  readonly structuredOutput?: boolean | ((request: LLMRequest) => boolean)
  /**
   * The `native` keys this API types, which `body.from` maps or drops; `withNative` sends every other key as written.
   * Wrappers around another `body.from` must add the keys they read.
   */
  readonly nativeKeys: ReadonlyArray<string>
  /** The body field unknown `native` keys merge into, instead of the top level. Wrappers must forward it. */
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

/** `body` with the request's unknown `native` keys merged under it: a field `body.from` mapped wins a collision. */
export const withNative = <Body>(
  protocol: Pick<Protocol<Body, unknown, unknown, unknown>, "nativeKeys" | "nativeField">,
  request: LLMRequest,
  body: Body,
): Body => {
  const unknown = Object.fromEntries(
    Object.entries(request.native ?? {}).filter(
      ([key, value]) => value !== undefined && !protocol.nativeKeys.includes(key),
    ),
  )
  if (Object.keys(unknown).length === 0) return body
  const record = body as Record<string, unknown>
  const field = protocol.nativeField
  if (field === undefined) return mergeJsonRecords(unknown, record) as Body
  return { ...record, [field]: mergeJsonRecords(unknown, record[field] as Record<string, unknown> | undefined) } as Body
}

export const jsonEvent = <const S extends Schema.Top>(schema: S) => Schema.fromJsonString(schema)

export * as Protocol from "./protocol.js"
