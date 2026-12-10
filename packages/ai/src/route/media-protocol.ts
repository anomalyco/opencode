import { Clock, Duration, Effect, Schema, type Stream } from "effect"
import { HttpClientResponse } from "effect/http"
import type { Status } from "../generation.js"
import { Media } from "../media.js"
import type { AuthInput } from "./auth.js"
import { RequestExecutor } from "./executor.js"
import {
  AIError,
  AuthenticationError,
  ContentPolicyError,
  type HttpContext,
  InvalidProviderOutputError,
  InvalidRequestError,
  JobIncompleteError,
  ProviderID,
  ProviderInternalError,
  RateLimitError,
  UnsupportedOperationError,
} from "../schema/index.js"

// ---------------------------------------------------------------------------
// Bodies
// ---------------------------------------------------------------------------

/** Array values become repeated parameters (`keyterm=a&keyterm=b`). */
export type Query = Readonly<Record<string, string | ReadonlyArray<string>>>

/** `query` is appended to the endpoint URL before the route and caller `http.query` overlays. */
export type Body =
  | { readonly type: "json"; readonly value: Record<string, unknown>; readonly query?: Query }
  | { readonly type: "multipart"; readonly value: FormData }
  | {
      readonly type: "binary"
      readonly value: Uint8Array
      readonly contentType: string
      readonly query?: Query
    }

export const json = (value: Record<string, unknown>, query?: Query): Body => ({
  type: "json",
  value,
  query,
})
export const multipart = (value: FormData): Body => ({ type: "multipart", value })
export const binary = (value: Uint8Array, contentType: string, query?: Query): Body => ({
  type: "binary",
  value,
  contentType,
  query,
})

export type Send = (path: string, body: Body) => Effect.Effect<HttpClientResponse.HttpClientResponse, AIError>

/** Runs after unsupported-field rejection and before `body.from`, for providers that need an upload first. */
export type Prepare<Request> = (request: Request, send: Send) => Effect.Effect<Request, AIError>

// ---------------------------------------------------------------------------
// Protocol kinds
// ---------------------------------------------------------------------------

export interface DecodeContext<Request> {
  readonly request: Request
  readonly body: Body
}

/** One request, one response. JSON or multipart in; JSON or raw bytes out. */
export interface Inline<Request, Response> {
  readonly kind: "inline"
  readonly id: string
  readonly provider: ProviderID
  /** Common request fields this protocol cannot lower; the route rejects them before `body.from` runs. */
  readonly unsupported?: ReadonlyArray<keyof Request & string>
  readonly body: { readonly from: (request: Request) => Effect.Effect<Body, AIError> }
  readonly response: {
    readonly decode: (
      response: HttpClientResponse.HttpClientResponse,
      context: DecodeContext<Request>,
    ) => Effect.Effect<Response, AIError>
  }
}

export const inline = <Request, Response>(
  route: Identity,
  input: Omit<Inline<Request, Response>, "kind" | "id" | "provider">,
): Inline<Request, Response> => ({ kind: "inline", id: route.id, provider: route.provider, ...input })

/**
 * A JSON request and response on one path, as decision and embedding APIs speak: how a request becomes its JSON body
 * and how the response decodes, with the API's `native` namespace.
 */
export interface Json<Request, Response> {
  readonly id: string
  readonly name: string
  readonly body: { readonly from: (request: Request) => Effect.Effect<Record<string, unknown>, AIError> }
  readonly response: {
    readonly decode: (
      response: HttpClientResponse.HttpClientResponse,
      context: { readonly request: Request; readonly metadataKey: string },
    ) => Effect.Effect<Response, AIError>
  }
}

/** What `start` learned from the submission response: the job's token plus its first status. */
export interface Started<Token> {
  readonly token: Token
  readonly status: Status
}

/** A follow-up call's inputs: the decoded token and the model that polls it. */
export interface PollContext<Token> {
  readonly token: Token
  /** The polling model, for protocols one API serves under several providers (metadata keys, asset refs). */
  readonly model: { readonly id: string; readonly provider: ProviderID }
  /**
   * What an authenticated download of `url` needs, for result URLs that only download with the API key: the headers a
   * GET would send (deployment headers plus auth) and the caller's scoped middleware. Spread it into `Media.url`. URLs
   * on another origin than the route's base URL get neither, so credentials and hooks never leave the provider's host.
   */
  readonly credentials: (url: string) => Effect.Effect<Pick<Media.AssetOptions, "headers" | "middleware">, AIError>
}

/**
 * Submit, then poll. `start` posts the body to the route endpoint; `status`, `result`, and `cancel` are follow-up
 * calls addressed by the token. Paths are relative to the route base URL unless the provider hands back absolute
 * URLs, in which case they are used verbatim. `result` is always its own GET: providers that
 * return the output inside the status body (xAI) point `result.path` at the status path and decode the
 * same document, so polling a job and reading its result behave identically everywhere.
 */
export interface Queued<Request, Response, Token> {
  readonly kind: "queued"
  readonly id: string
  readonly provider: ProviderID
  /** Common request fields this protocol cannot lower; the route rejects them before `start.body.from` runs. */
  readonly unsupported?: ReadonlyArray<keyof Request & string>
  /** The job's token, encoded as the job ID callers persist and pass back to `status`, `result` and `cancel`. */
  readonly token: Schema.Codec<Token, string>
  readonly start: {
    readonly prepare?: Prepare<Request>
    readonly body: { readonly from: (request: Request) => Effect.Effect<Body, AIError> }
    readonly decode: (
      response: HttpClientResponse.HttpClientResponse,
      context: DecodeContext<Request>,
    ) => Effect.Effect<Started<Token>, AIError>
  }
  readonly status: {
    readonly path: (token: Token) => string
    readonly decode: (
      response: HttpClientResponse.HttpClientResponse,
      context: PollContext<Token>,
    ) => Effect.Effect<Status, AIError>
  }
  readonly result: {
    readonly path: (token: Token) => string
    readonly decode: (
      response: HttpClientResponse.HttpClientResponse,
      context: PollContext<Token>,
    ) => Effect.Effect<Response, AIError>
  }
  readonly cancel?: {
    readonly method: AuthInput["method"]
    readonly path: (token: Token) => string
  }
}

export const queued = <Request, Response, Token>(
  route: Identity,
  input: Omit<Queued<Request, Response, Token>, "kind" | "id" | "provider">,
): Queued<Request, Response, Token> => ({ kind: "queued", id: route.id, provider: route.provider, ...input })

export type Mode = "generate" | "stream"

export type Addressed<Request> = Request & { readonly mode: Mode }

export interface ResponseContext<Request> extends DecodeContext<Addressed<Request>> {
  readonly http: HttpContext
}

/**
 * One request whose body is parsed incrementally, like LLM protocols: `frames` → `step`* → `finish`. `generate` and
 * `stream` share this state machine; `request.mode` lets a protocol pick a different body, path, or framing.
 */
export interface Streamed<Request, Event, Frame, State> {
  readonly kind: "stream"
  readonly id: string
  readonly provider: ProviderID
  /** Common request fields this protocol cannot lower; the route rejects them before `body.from` runs. */
  readonly unsupported?: ReadonlyArray<keyof Request & string>
  readonly body: { readonly from: (request: Addressed<Request>) => Effect.Effect<Body, AIError> }
  readonly frames: (
    bytes: Stream.Stream<Uint8Array, AIError>,
    context: DecodeContext<Addressed<Request>>,
  ) => Stream.Stream<Frame, AIError>
  readonly initial: () => State
  readonly step: (state: State, frame: Frame) => Effect.Effect<readonly [State, ReadonlyArray<Event>], AIError>
  /** Emit exactly one terminal event, or fail when the provider stopped before completing. */
  readonly finish: (state: State, context: ResponseContext<Request>) => Effect.Effect<ReadonlyArray<Event>, AIError>
}

export const stream = <Request, Event, Frame, State>(
  route: Identity,
  input: Omit<Streamed<Request, Event, Frame, State>, "kind" | "id" | "provider">,
): Streamed<Request, Event, Frame, State> => ({ kind: "stream", id: route.id, provider: route.provider, ...input })

// ---------------------------------------------------------------------------
// Response helpers
// ---------------------------------------------------------------------------

/** Reasons a provider can report for a `failed` generation; anything it does not classify is `ProviderInternal`. */
const FAILURES = {
  InvalidRequest: InvalidRequestError,
  Authentication: AuthenticationError,
  RateLimit: RateLimitError,
  ProviderInternal: ProviderInternalError,
}

export type Failure = keyof typeof FAILURES

/** One protocol's route id, display name, and provider, with the decoders and errors that carry them. */
export const identity = (input: { readonly id: string; readonly name: string; readonly provider: string }) => {
  const provider = ProviderID.make(input.provider)
  const frameError = (message: string, body?: string, cause?: unknown) =>
    new AIError({ reason: new InvalidProviderOutputError({ route: input.id, message, body, cause }) })

  /**
   * Read a text body while retaining the original payload and HTTP context on every downstream error. `invalid` is a
   * malformed provider document; `failed` is a generation the provider failed, with its classification defaulting to
   * `ProviderInternal`; `contentPolicy` is a moderated result. `status` maps the provider's job state, and
   * `unfinished` is what `result()` fails with for a job that has not completed.
   */
  const text = Effect.fn("MediaProtocol.text")(function* (response: HttpClientResponse.HttpClientResponse) {
    const http = RequestExecutor.responseHttp(response)
    const body = yield* RequestExecutor.responseText(response)
    const invalid = (message: string, cause?: unknown) =>
      new AIError({ reason: new InvalidProviderOutputError({ route: input.id, message, body, http, cause }) })
    return {
      body,
      http,
      invalid,
      failed: (message: string, failure: Failure = "ProviderInternal") =>
        new AIError({ reason: new FAILURES[failure]({ message, body, http }) }),
      contentPolicy: (message: string) => new AIError({ reason: new ContentPolicyError({ message, body, http }) }),
      // An unknown state fails rather than reading as running, which would poll until the deadline.
      status: (table: Readonly<Record<string, State>>, raw: string, failed: () => AIError) => {
        if (!Object.hasOwn(table, raw))
          return Effect.fail(invalid(`${input.name} reported an unknown job status: ${JSON.stringify(raw)}`))
        const state = table[raw]
        return Effect.succeed<Status>(state === "failed" ? { status: "failed", error: failed() } : { status: state })
      },
      unfinished: (status: Exclude<Status, { readonly status: "completed" }>, id: string, detail?: string) => {
        if (status.status === "failed") return status.error
        const ended = {
          running: "has not finished; await it before reading the result",
          cancelled: "was cancelled",
          expired: "expired",
        }[status.status]
        return new AIError({
          reason: new JobIncompleteError({
            message: `${input.name} generation ${id} ${ended}${detail === undefined ? "" : `: ${detail}`}`,
            state: status.status,
            jobId: id,
            body,
            http,
          }),
        })
      },
    }
  })

  /** Read and Schema-decode a JSON body. Decode failures keep the raw body as `reason.body`. */
  const decodeJson = <A>(schema: Schema.Codec<A, unknown>) => {
    const decode = Schema.decodeUnknownEffect(Schema.fromJsonString(schema))
    return Effect.fn("MediaProtocol.decodeJson")(function* (response: HttpClientResponse.HttpClientResponse) {
      const output = yield* text(response)
      const value = yield* decode(output.body).pipe(
        Effect.mapError((cause) => output.invalid(`${input.name} returned an invalid response`, cause)),
      )
      return { ...output, value }
    })
  }

  /** Read a raw binary body, for providers that answer with the media bytes themselves. */
  const bytes = RequestExecutor.responseBytes

  return {
    id: input.id,
    name: input.name,
    provider,
    text,
    bytes,
    decodeJson,
    /** Decode a submission response into the token and first status. */
    decodeStarted: <A, Token>(schema: Schema.Codec<A, unknown>, started: (value: A) => Started<Token>) => {
      const decode = decodeJson(schema)
      return (response: HttpClientResponse.HttpClientResponse) =>
        decode(response).pipe(Effect.map((output) => started(output.value)))
    },
    /** Schema-decode one JSON stream frame. Decode failures keep the frame as `reason.body`. */
    decodeFrame: <A>(schema: Schema.Codec<A, unknown>) => {
      const decode = Schema.decodeUnknownEffect(Schema.fromJsonString(schema))
      return (frame: string) =>
        decode(frame).pipe(
          Effect.mapError((cause) => frameError(`${input.name} sent an invalid stream event`, frame, cause)),
        )
    },
    /** A stream-time failure; the frame stays on `reason.body`. */
    frameError,
    incomplete: () =>
      new AIError({
        reason: new InvalidProviderOutputError({
          route: input.id,
          message: "The provider response ended unexpectedly.",
          classification: "incomplete-stream",
        }),
      }),
    unsupported: (operation: string, message: string) =>
      new AIError({ reason: new UnsupportedOperationError({ operation, provider, route: input.id, message }) }),
  }
}

export type Identity = ReturnType<typeof identity>

/** A provider job state in package terms. */
export type State = Status["status"]

/** Map a provider error code through the protocol's table; missing or unmapped codes are `ProviderInternal`. */
export const failure = (table: Readonly<Record<string, Failure>>, code: string | number | undefined): Failure =>
  code !== undefined && Object.hasOwn(table, code) ? table[code] : "ProviderInternal"

/** A `url` asset whose provider-declared retention window starts now. */
export const expiringUrl = (url: string, retention: Duration.Duration, options?: Parameters<typeof Media.url>[1]) =>
  Clock.currentTimeMillis.pipe(
    Effect.map((now) => Media.url(url, { ...options, expiresAt: now + Duration.toMillis(retention) })),
  )

export * as MediaProtocol from "./media-protocol.js"
