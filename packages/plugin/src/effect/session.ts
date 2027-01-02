import type { ExperimentalSessionApi, SessionApi } from "@opencode/client/effect/api"
import type { GenerationOptionsFields, SystemPart } from "@opencode/ai/effect"
import type { Agent } from "@opencode/schema/agent"
import type { Model } from "@opencode/schema/model"
import type { PromptInput } from "@opencode/schema/prompt-input"
import type { Session } from "@opencode/schema/session"
import type { SessionInbox } from "@opencode/schema/session-inbox"
import type { SessionError } from "@opencode/schema/session-error"
import type { SessionMessage } from "@opencode/schema/session-message"
import type { TokenUsage } from "@opencode/schema/token-usage"
import type { JsonSchema, Types } from "effect"
import type { Message } from "../message.js"
import type { ModelHooks } from "./registration.js"

export interface SessionPrompt {
  readonly sessionID: Session.ID
  readonly messageID: SessionMessage.ID
  prompt: Types.DeepMutable<PromptInput.Prompt>
  metadata?: Record<string, unknown>
  delivery: SessionInbox.Delivery
}

/** Request overrides. Typed keys are generation settings; any other key is a provider option. */
export type SessionRequestOptions = Types.DeepMutable<GenerationOptionsFields> & Record<string, unknown>

/** A request message. `metadata` is the stored Session message's metadata, for reading only; it is not sent to the model. */
export type SessionRequestMessage = Message & { readonly metadata?: Record<string, unknown> }

export interface SessionRequest {
  readonly sessionID: Session.ID
  readonly model: Model.Ref
  /**
   * The instructions part keeps each source's text in `metadata.experimental.instructions` as `{ key, text }`. It is
   * not updated when a hook edits `text`. Experimental.
   */
  system: Array<SystemPart>
  messages: Array<SessionRequestMessage>
  options: SessionRequestOptions
}

export interface SessionContext extends SessionRequest {
  readonly agent: Agent.ID
  tools: Record<string, { description: string; input: JsonSchema.JsonSchema }>
}

export interface SessionCompactionResult {
  summary: string
  /** `native.messages`, when set, must be a provider replacement window; it replays instead of `summary`. */
  native?: SessionMessage.Native
  metadata?: Record<string, unknown>
  tokens?: TokenUsage.Info
}

export interface SessionCompaction extends SessionContext {
  /** Set to use this compaction and skip the model request. */
  result?: SessionCompactionResult
}

export interface SessionGenerate extends SessionContext {}

export type SessionContextPruneKind = "primary" | "compaction" | "generate" | "usage"

export interface SessionContextPruneError {
  readonly type: string
  readonly message: string
}

export interface SessionContextPrunePart {
  readonly type: "text" | "reasoning" | "tool"
  /** Kernel-classified type tags; filtering matches any tag against `keep` / `prune`. */
  readonly tags: ReadonlyArray<string>
  readonly name?: string
  readonly status?: string
  readonly executed?: boolean
}

export interface SessionContextPruneMessage {
  readonly id: SessionMessage.ID
  readonly type: SessionMessage.Type
  /** Kernel-classified type tags for non-assistant messages (assistant parts carry their own tags). */
  readonly tags: ReadonlyArray<string>
  readonly metadata?: Record<string, unknown>
  readonly assistant?: {
    readonly completed: boolean
    readonly finish?: string
    readonly rawFinish?: string
    readonly error?: SessionContextPruneError
    readonly hasText: boolean
    readonly parts: ReadonlyArray<SessionContextPrunePart>
  }
  readonly idle?: {
    readonly outcome: string
    readonly error?: SessionContextPruneError
  }
  readonly compaction?: {
    readonly status: string
  }
}

/**
 * Result of asking the client (Host) which slice of history to slim and which kernel-classified
 * types survive. `startID` is inclusive, `endID` exclusive; `null` means open-ended. `keep: null`
 * disables the keep list; `prune: null` disables the prune list. An empty array is an active list:
 * `keep: []` keeps nothing and `prune: []` prunes nothing. A part/message survives when it matches
 * the keep list (or the keep list is disabled) and does not match the prune list.
 */
export interface SessionContextPruneSpec {
  readonly startID: string | null
  readonly endID: string | null
  readonly keep: ReadonlyArray<string> | null
  readonly prune: ReadonlyArray<string> | null
}

/** Runs before each model request is built; set `spec` to slim the context, leave it unset to keep it intact. */
export interface SessionContextPrune {
  readonly sessionID: Session.ID
  readonly kind: SessionContextPruneKind
  readonly messages: ReadonlyArray<SessionContextPruneMessage>
  spec?: SessionContextPruneSpec | null
}

export interface SessionTitle extends SessionRequest {
  /** Set to use this title and skip the model request. */
  result?: string
}

/**
 * Why a Session request is being made. Auxiliary requests share the Session's
 * hook identity but need to be told apart from the agent loop.
 */
export type SessionRequestKind = "primary" | "compaction" | "title" | "generate"

/**
 * Runs whenever a Session resolves the model for a request, before anything is built for it. `model` starts as the
 * Session's or agent's selection; change it to serve this request with another model from the same provider, including
 * models hidden from the picker. The Session keeps its selection, and the request and its records use the new model.
 * Router models such as GitHub Copilot's Auto use it. Experimental.
 */
export interface SessionModelResolve {
  readonly sessionID: Session.ID
  readonly agent: Agent.ID
  readonly kind: SessionRequestKind
  model: Model.Ref
}

export interface SessionModelRequest {
  readonly sessionID: Session.ID
  readonly agent: Agent.ID
  readonly model: Model.Ref
  readonly kind: SessionRequestKind
  baseURL?: string
  headers: Record<string, string>
}

export interface SessionHttpRequest {
  readonly sessionID: Session.ID
  readonly agent: Agent.ID
  readonly model: Model.Ref
  readonly kind: SessionRequestKind
  request: Request
  response?: Response
}

export interface SessionHttpResponse {
  readonly sessionID: Session.ID
  readonly agent: Agent.ID
  readonly model: Model.Ref
  readonly kind: SessionRequestKind
  readonly request: Request
  response: Response
}

/**
 * Connection a WebSocket-backed request opens or reuses. Runs once per model call before the
 * Session's socket is selected; changing `url` or `headers` reopens the socket. Experimental.
 */
export interface SessionWebSocketHandshake {
  readonly sessionID: Session.ID
  readonly agent: Agent.ID
  readonly model: Model.Ref
  readonly kind: SessionRequestKind
  url: string
  headers: Record<string, string>
}

/**
 * Outbound frame about to be written to the Session's socket, after the provider driver has built
 * it. Replacing `frame` sends the replacement verbatim; the driver still tracks state from the
 * provider's replies, so a rewrite that changes protocol meaning is on the plugin. Experimental.
 */
export interface SessionWebSocketSend {
  readonly sessionID: Session.ID
  readonly agent: Agent.ID
  readonly model: Model.Ref
  readonly kind: SessionRequestKind
  frame: string
}

/**
 * Inbound frame read from the Session's socket, before the provider driver observes it. Replacing
 * `frame` hands the replacement to the driver verbatim. Experimental.
 */
export interface SessionWebSocketReceive {
  readonly sessionID: Session.ID
  readonly agent: Agent.ID
  readonly model: Model.Ref
  readonly kind: SessionRequestKind
  frame: string
}

export type SessionRetryDecision = { retry: false } | { retry: true; delay: number }

export interface SessionRetry {
  readonly sessionID: Session.ID
  readonly agent: Agent.ID
  readonly model: Model.Ref
  readonly error: SessionError.Error
  readonly attempt: number
  decision: SessionRetryDecision
}

/**
 * Background work still running for the idle Session or one of its descendants. `sessionID` is
 * the Session that owns the job: the idle Session itself, or a descendant such as a subagent child.
 */
export type SessionIdleBackground =
  | { readonly kind: "codemode"; readonly sessionID: Session.ID; readonly jobID: string }
  | {
      readonly kind: "shell"
      readonly sessionID: Session.ID
      readonly shellID: string
      readonly command: string
    }
  | {
      readonly kind: "subagent"
      readonly sessionID: Session.ID
      readonly childSessionID: Session.ID
      readonly agent: string
      readonly description: string
    }
  | {
      readonly kind: "image"
      readonly sessionID: Session.ID
      readonly path: string
      readonly model: string
    }
  | {
      readonly kind: "video"
      readonly sessionID: Session.ID
      readonly path: string
    }

/**
 * Runs when a Session finishes model work and has no pending input, just before it goes idle.
 * It does not run after interruption, failure, or control-only work such as a manual compaction.
 * Input admitted by the hook, such as a synthetic message, runs in the same execution instead
 * of the Session going idle.
 *
 * `background` lists work that is still running. When the Session's own shell or subagent finishes,
 * its notice wakes the Session and the hook runs again, so a plugin that waits for that work can
 * simply return. Work a descendant owns, such as a shell a subagent left running, wakes that
 * descendant instead, so it is listed for information only. Notices admitted with `resume: false`,
 * such as those recovered after a restart, wait for the next wake. Experimental.
 */
export interface SessionIdle {
  readonly sessionID: Session.ID
  readonly background: ReadonlyArray<SessionIdleBackground>
}

/**
 * Runs before each model step, ahead of the input that step delivers, and again right after a compaction inside a
 * step. Experimental.
 */
export interface SessionStep {
  readonly sessionID: Session.ID
  /** The first step since new input started work after the session went idle. */
  readonly first: boolean
  /**
   * Messages recorded in history before the step, sent to the model as user messages. They skip the inbox, so they
   * never wake the Session or count as a prompt. Hidden from transcripts unless they have a `description`.
   */
  readonly messages: Array<{ text: string; description?: string; metadata?: Record<string, unknown> }>
}
export interface SessionHooks {
  readonly fork: { readonly sessionID: Session.ID }
  readonly prompt: SessionPrompt
  /**
   * Primary agent loop requests only; does not run for `compaction`, `generate`, or `title`.
   * Editing `system`, `tools`, shared `messages`, or cache-affecting `options` (such as `reasoningEffort`) only here
   * can cause `compaction` and `generate` (including prompt-cache warming) to miss the prompt cache; prefer mirroring
   * those edits across all three hooks unless a request kind intentionally differs. Options such as `temperature` or
   * `maxTokens` can usually stay on `context`. For instructions that change during a session, prefer
   * `ctx.session.instructions.entry` over mutating `event.system`.
   */
  readonly context: SessionContext
  /** Checkpoint summary requests, including background summaries. Dispatched separately from `context`. */
  readonly compaction: SessionCompaction
  /** Transient `session.generate` requests, including prompt-cache warming. Dispatched separately from `context`. */
  readonly generate: SessionGenerate
  /** Asks for a context-slimming spec before a model request is built. */
  readonly "context.prune": SessionContextPrune
  /** Title generation requests. Uses a separate prompt with no `agent` or `tools`. */
  readonly title: SessionTitle
  readonly "experimental.model.resolve": SessionModelResolve
  readonly "model.request": SessionModelRequest
  readonly "http.request": SessionHttpRequest
  readonly "http.response": SessionHttpResponse
  readonly "experimental.ws.handshake": SessionWebSocketHandshake
  readonly "experimental.ws.send": SessionWebSocketSend
  readonly "experimental.ws.receive": SessionWebSocketReceive
  readonly retry: SessionRetry
  readonly "experimental.step": SessionStep
  readonly "experimental.idle": SessionIdle
}

export type SessionDomain = Pick<
  SessionApi<unknown>,
  | "list"
  | "create"
  | "get"
  | "remove"
  | "switchAgent"
  | "switchModel"
  | "prompt"
  | "generate"
  | "command"
  | "compact"
  | "synthetic"
  | "interrupt"
  | "update"
  | "move"
  | "context"
  | "form"
> &
  Pick<ExperimentalSessionApi<unknown>, "wait" | "instructions"> & {
    readonly hook: ModelHooks<SessionHooks>
  }
