export * as SessionModelRequest from "./model-request.js"

import { createHash } from "node:crypto"
import {
  ai,
  AssistantMessage,
  GenerationOptions,
  type GenerationOptionsFields,
  type TextRequest,
  Media,
  type MediaPart,
  Message,
  SystemPart,
  ToolMessage,
  type ToolResultPart,
  UserMessage,
  TextPart,
  type StreamOptions,
  type ToolDefinition,
} from "@opencode/ai/effect"
import type {
  SessionCompaction,
  SessionContext,
  SessionGenerate,
  SessionRequest,
  SessionRequestKind,
  SessionTitle,
} from "@opencode/plugin/effect/session"
import type { Agent } from "@opencode/schema/agent"
import type { Model } from "@opencode/schema/model"
import type { Content } from "@opencode/schema/tool"
import { Cause, Context, Effect, Layer, Option, Result, Stream } from "effect"
import { HttpClientRequest, HttpClientResponse } from "effect/http"
import { makeLocationNode } from "@opencode/util/effect/app-node"
import { FSUtil } from "@opencode/util/fs-util"
import { Global } from "@opencode/util/global"
import { App } from "../app.js"
import { Database } from "../database/database.js"
import { Environment } from "../environment/index.js"
import { Flag } from "../flag.js"
import { Instructions } from "../instructions/index.js"
import { Location } from "../location.js"
import { Mime } from "../mime.js"
import { Pdf } from "../pdf.js"
import { Permission } from "../permission.js"
import { PluginHooks } from "../plugin/hooks.js"
import { Project } from "../project.js"
import { QuestionTool } from "../tool/plugin/question.js"
import { Tool } from "../tool.js"
import { SessionAffinity } from "./affinity.js"
import { SessionHookMessage } from "./hook-message.js"
import { MediaLimit } from "./media-limit.js"
import { SessionModelTransport } from "./model-transport.js"
import { SessionProjectFallback } from "./project-fallback.js"
import { SessionRunnerModel } from "./runner/model.js"
import { SessionSchema } from "./schema.js"
import { SessionSystemPrompt } from "./system-prompt.js"
import { ToolState } from "./tool-state.js"
import { type AttachmentPaths, toLLMMessages } from "./runner/to-llm-message.js"
import type { SessionMessage } from "./message.js"

const IMAGE_BYTES_TRIGGER = 25 * 1024 * 1024 // 25 MiB
const IMAGE_BYTES_TARGET = 15 * 1024 * 1024 // 15 MiB
// Audio and video are larger and fewer, so they keep a few of the newest within a budget of their own. Together with the
// image budget a request stays under Gemini's 100 MB inline limit.
const AUDIO_VIDEO_TRIGGER = { bytes: 60 * 1024 * 1024, count: 4 }
const AUDIO_VIDEO_TARGET = { bytes: 30 * 1024 * 1024, count: 2 }
const IMAGE_REMOVED =
  "[This image was removed to reduce the request size and is no longer visible. Do not make claims about its contents from memory. If needed, retrieve it again with an available tool or ask the user to attach it again.]"
// Used when the catalog has no output limit for the model.
const OUTPUT_TOKEN_FALLBACK = 32_000
// No reply needs more, however much the model allows.
const OUTPUT_TOKEN_MAX = 256_000
// Prompt text is estimated at about 4 characters per token, which can run low on dense text such as code.
const ESTIMATE_ERROR = 0.15
// Share of the window a turn leaves unused when its output limit is fitted to the room left. Providers count a few
// tokens more than we do (chat template, tool schemas), and strict ones reject input plus output past the window.
// Compaction sizes its summary against its own reserve instead.
export const WINDOW_HEADROOM = 0.01
// Never ask for less; only reachable with automatic compaction off, since it keeps the window from filling this far.
const OUTPUT_TOKEN_MIN = 1_024

export type InteractionError = Permission.DeclinedError | Permission.CancelledError | QuestionTool.CancelledError
/** Tool failures and interactions that stop the step or require a new Location. */
export type ExecuteError = Tool.Error | InteractionError

export interface Prepared<Event = SessionRequest> {
  readonly event: Event
  readonly request: TextRequest
  readonly options: StreamOptions
  /** Provide around the call: the WebSocket pool and this request's plugin taps, when it uses WebSocket. */
  readonly context?: Context.Context<never>
  readonly retry: (event: PluginHooks.Domains["session"]["retry"]) => Effect.Effect<void>
  /** Runs a tool call against the tools this request advertised. */
  readonly executeTool: (
    input: Parameters<Tool.Snapshot["execute"]>[0],
  ) => Effect.Effect<Tool.NormalizedResult, ExecuteError>
}

export interface Input {
  readonly session: SessionSchema.Info
  readonly agent: Agent.ID
  readonly model: SessionRunnerModel.Resolved
  readonly tools?: Tool.Snapshot
  /** Tools the messages add partway through (see `baseTranscript`), which calls may use besides the leading ones. */
  readonly added?: ReadonlyArray<ToolDefinition>
  readonly system: Array<SystemPart>
  readonly messages: Array<SessionHookMessage.RequestMessage>
  /** Stored sequence numbers by message ID, for in-place tool updates. Only primary requests record new ones. */
  readonly messageSeqs?: ReadonlyMap<string, number>
  /** Only the durable runner may use a stateful WebSocket. */
  readonly webSocket?: "session"
  /** Prompt size, measured by the provider or estimated. The default output limit leaves room for it. */
  readonly inputTokens?: { readonly measured: number; readonly estimated: number }
}

/** The default output limit: the catalog limit, fitted to the room the prompt leaves in the context window. */
export const outputLimit = (limit: Model.Info["limit"], inputTokens?: Input["inputTokens"], headroom = 0) => {
  const requested = Math.min(limit.output > 0 ? limit.output : OUTPUT_TOKEN_FALLBACK, OUTPUT_TOKEN_MAX)
  if (inputTokens === undefined || limit.context <= 0) return requested
  const room =
    Math.floor(limit.context * (1 - headroom)) -
    inputTokens.measured -
    Math.ceil(inputTokens.estimated * (1 + ESTIMATE_ERROR))
  return Math.min(requested, Math.max(OUTPUT_TOKEN_MIN, room))
}

interface History {
  readonly model: SessionRunnerModel.Resolved
  readonly messages: ReadonlyArray<SessionMessage.Info>
  readonly attachmentPaths: AttachmentPaths | undefined
  /** Tools offered before the message at index `at`; see `SessionContext.Selection.added`. */
  readonly added?: { readonly tools: ReadonlyArray<ToolDefinition>; readonly at: number }
}

export const replay = (input: History) => {
  const metadataKey = input.model.model.api.metadataKey ?? input.model.model.provider
  const added = input.added
  return {
    metadataKey,
    // Hooks read each stored message's metadata on the messages built from it; `prepare` strips it before the request.
    messages: input.messages.flatMap((message, index): SessionHookMessage.RequestMessage[] => [
      ...(added && index === added.at ? [Message.make(Message.tools({ add: added.tools }))] : []),
      ...toLLMMessages([message], input.model.ref, metadataKey, input.attachmentPaths, input.model.credentialID).map(
        (item): SessionHookMessage.RequestMessage => {
          const next =
            message.metadata === undefined || item.id !== message.id ? item : { ...item, metadata: message.metadata }
          if (message.type === "user" && message.files?.length) SessionProjectFallback.attachFiles(next, message.files)
          return next
        },
      ),
    ]),
  }
}

export const baseTranscript = (
  input: History & {
    readonly agent: Agent.Info
    readonly initial: ReadonlyArray<Instructions.Rendered>
  },
) => {
  return {
    ...replay(input),
    system: [
      SystemPart.make(input.agent.system ? input.agent.system : SessionSystemPrompt.BASE_PROMPT),
      {
        ...SystemPart.make(Instructions.join(input.initial)),
        metadata: { experimental: { instructions: input.initial } },
      },
    ].filter((part) => part.text.length > 0),
  }
}

const mimeToModality = (mime: string) => {
  if (mime.startsWith("image/")) return "image"
  if (mime.startsWith("audio/")) return "audio"
  if (mime.startsWith("video/")) return "video"
  if (mime === "application/pdf") return "pdf"
}

// xAI rejects any other image type (e.g. GIF) with invalid_image, and the stored image would fail every later turn.
const XAI_IMAGE_MIMES = new Set(["image/png", "image/jpeg", "image/webp"])

// Which APIs can carry audio and video at all; whether a model accepts them comes from its input modalities. Other
// APIs reject them, even for a model that lists the modality (e.g. a Gemini model behind an OpenAI Chat-compatible route).
// "ai-sdk" covers every AI SDK package: the adapter sends both as file parts, and the package encodes them.
const AUDIO_APIS = new Set(["generate-content", "interactions", "responses", "ai-sdk"])
const VIDEO_APIS = new Set(["generate-content", "interactions", "ai-sdk"])

type MediaUpdate = string | { readonly mime: string } | undefined

const unsupportedMedia = (
  media: {
    readonly mime: string
    readonly name: string | undefined
    readonly inline:
      | { readonly kind: "base64"; readonly data: string }
      | { readonly kind: "bytes"; readonly data: Uint8Array }
      | undefined
    readonly data: () => Uint8Array | undefined
  },
  capabilities: Model.Capabilities,
  provider: string | undefined,
  api: string | undefined,
): MediaUpdate => {
  // Stored media can carry any case or parameters (MCP servers report them as-is), so classify the bare type.
  const declared = Mime.essence(media.mime)
  const modality = mimeToModality(declared)
  if (!modality) return
  const label = media.name ? `"${media.name}"` : modality
  let mime = declared
  if (modality === "image" && media.inline !== undefined) {
    const valid =
      media.inline.kind === "base64" ? Mime.isValidBase64(media.inline.data) : media.inline.data.byteLength > 0
    if (!valid) return `ERROR: Cannot read ${label} (the image data is empty or not valid base64). Inform the user.`
    const detected =
      media.inline.kind === "base64"
        ? Mime.detectMediaFromBase64(media.inline.data)
        : Mime.detectMedia(media.inline.data.subarray(0, 64))
    if (detected !== undefined && !detected.startsWith("image/"))
      return `ERROR: Cannot read ${label} (unsupported image format: ${detected}). Inform the user.`
    if (detected !== undefined) mime = detected
  }
  const apis = modality === "audio" ? AUDIO_APIS : modality === "video" ? VIDEO_APIS : undefined
  const unsupported = !capabilities.input.some((item) => item.startsWith(modality))
    ? modality
    : provider === "xai" && modality === "image" && !XAI_IMAGE_MIMES.has(mime)
      ? mime
      : undefined
  if (unsupported)
    return `ERROR: Cannot read ${label} (this model does not support ${unsupported} input). Inform the user.`
  // The model accepts the modality, but the API it is served through cannot carry it.
  if (apis !== undefined && api !== undefined && !apis.has(api))
    return `ERROR: Cannot read ${label} (the ${api} API does not support ${modality} input). Inform the user.`
  // Providers reject incomplete or password-protected PDFs, and the stored one would fail every later turn.
  const bytes = modality === "pdf" ? media.data() : undefined
  if (bytes && Pdf.isTruncated(bytes))
    return `ERROR: Cannot read ${label} (the PDF is incomplete or missing its %%EOF marker). Inform the user or re-download the file.`
  if (bytes && Pdf.needsPassword(bytes))
    return `ERROR: Cannot read ${label} (the PDF is password protected). Inform the user and ask for a copy without a password.`
  if (mime !== declared) return { mime }
}

// The inline budget counts base64 characters, which are ASCII, so a string's length is its size without scanning it.
// Remote and provider-referenced media carry no local payload and never count toward the inline budget.
export const mediaBytes = (media: Media.Asset) => {
  if (media.source.type === "base64") return media.source.data.length
  if (media.source.type === "bytes") return Math.ceil(media.source.data.byteLength / 3) * 4
  return 0
}

const mapChanged = <T>(items: ReadonlyArray<T>, map: (item: T) => T): ReadonlyArray<T> => {
  let out: Array<T> | undefined
  for (let i = 0; i < items.length; i++) {
    const item = items[i]!
    const next = map(item)
    if (out) {
      out.push(next)
      continue
    }
    if (next === item) continue
    out = items.slice(0, i)
    out.push(next)
  }
  return out ?? items
}

/** Replaces media with text or a repaired MIME type; messages without changes are returned unchanged. */
const replaceMedia = (
  messages: TextRequest["messages"],
  replace: (media: {
    mime: string
    name: string | undefined
    inline:
      | { readonly kind: "base64"; readonly data: string }
      | { readonly kind: "bytes"; readonly data: Uint8Array }
      | undefined
    data: () => Uint8Array | undefined
  }) => MediaUpdate,
) => {
  const media = (part: MediaPart) => {
    const source = part.media.source
    const inline =
      source.type === "bytes"
        ? ({ kind: "bytes", data: source.data } as const)
        : source.type === "base64"
          ? ({ kind: "base64", data: source.data } as const)
          : undefined
    const update = replace({
      mime: part.media.mediaType,
      name: part.filename,
      inline,
      data: () =>
        source.type === "bytes"
          ? source.data
          : source.type === "base64"
            ? Buffer.from(source.data, "base64")
            : undefined,
    })
    if (update === undefined) return part
    if (typeof update === "string") return TextPart.make(update)
    if (source.type !== "base64" && source.type !== "bytes") return part
    return { ...part, media: Media.from({ ...source, mediaType: update.mime }, part.media) }
  }
  const toolResult = (part: ToolResultPart) => {
    if (part.result.type !== "content") return part
    const result = part.result
    const value = mapChanged(result.value, (item): Content => {
      if (item.type !== "file") return item
      const base64 = /^data:[^,]*;base64,/i.test(item.uri) ? item.uri.slice(item.uri.indexOf(",") + 1) : undefined
      const update = replace({
        mime: item.mime,
        name: item.name,
        inline: base64 === undefined ? undefined : { kind: "base64", data: base64 },
        data: () => (base64 === undefined ? undefined : Buffer.from(base64, "base64")),
      })
      if (update === undefined) return item
      if (typeof update === "string") return { type: "text", text: update }
      if (base64 === undefined) return { ...item, mime: update.mime }
      return { ...item, mime: update.mime, uri: `data:${update.mime};base64,${base64}` }
    })
    return value === result.value ? part : { ...part, result: { ...result, value } }
  }
  return mapChanged(messages, (message) => {
    switch (message.role) {
      case "system":
        return message
      case "user": {
        const content = mapChanged(message.content, (part) => (part.type === "media" ? media(part) : part))
        return content === message.content ? message : new UserMessage({ ...message, content })
      }
      case "assistant": {
        const content = mapChanged(message.content, (part) => {
          if (part.type === "media") return media(part)
          return part.type === "tool-result" ? toolResult(part) : part
        })
        return content === message.content ? message : new AssistantMessage({ ...message, content })
      }
      case "tool": {
        const content = mapChanged(message.content, toolResult)
        return content === message.content ? message : new ToolMessage({ ...message, content })
      }
    }
  })
}

export const unsupportedParts = (
  messages: TextRequest["messages"],
  capabilities: Model.Capabilities,
  provider?: string,
  api?: string,
) => replaceMedia(messages, (media) => unsupportedMedia(media, capabilities, provider, api))

const mediaKind = (mime: string): MediaLimit.MediaKind | undefined => mimeToModality(Mime.essence(mime))

const removedNote = (media: { mime: string; name: string | undefined }) => {
  const kind = mediaKind(media.mime)
  if (kind === "image") return IMAGE_REMOVED
  const label = kind === "pdf" ? "PDF" : (kind ?? "attachment")
  return `[This ${label} was removed to reduce the request size and is no longer available. Do not make claims about its contents from memory. If needed, read ${media.name ?? "the file"} again or ask the user to attach it again.]`
}

const forEachMedia = (
  messages: TextRequest["messages"],
  visit: (mime: string, size: number, call?: string) => void,
) => {
  for (const message of messages) {
    for (const part of message.content) {
      if (part.type === "media") {
        visit(part.media.mediaType, mediaBytes(part.media))
        continue
      }
      if (part.type !== "tool-result" || part.result.type !== "content") continue
      for (const item of part.result.value) {
        if (item.type === "file") visit(item.mime, item.uri.startsWith("data:") ? item.uri.length : 0, part.id)
      }
    }
  }
}

/** Counts sendable media parts per kind and sums their inline byte size in `boundMedia` units. */
export const measureMedia = (messages: TextRequest["messages"]) => {
  const counts = { image: 0, pdf: 0, video: 0, audio: 0 }
  let bytes = 0
  forEachMedia(messages, (mime, size) => {
    const kind = mediaKind(mime)
    if (kind === undefined) return
    counts[kind]++
    bytes += size
  })
  return { counts, bytes }
}

// A bounded, in-memory record of attachments already replaced in a primary prompt.
// A fresh read or reattachment has a different call or message ID even when the bytes match.
interface ImageHistory {
  readonly session: string
  readonly route: string
  readonly removed: Map<string, string>
}

/** Keeps the newest media within default and learned budgets, replacing older items with a note to read them again. */
export const boundMedia = (
  messages: TextRequest["messages"],
  overrides?: MediaLimit.Bounds,
  history?: ImageHistory,
) => {
  const base = bound(
    bound(
      messages,
      (mime) => mediaKind(mime) === "image",
      { bytes: IMAGE_BYTES_TRIGGER },
      { bytes: IMAGE_BYTES_TARGET },
      true,
      history,
    ),
    (mime) => {
      const kind = mediaKind(mime)
      return kind === "audio" || kind === "video"
    },
    AUDIO_VIDEO_TRIGGER,
    AUDIO_VIDEO_TARGET,
  )
  if (overrides === undefined) return base
  const counted = MediaLimit.KINDS.reduce((current, kind) => {
    const cap = overrides.counts?.[kind]
    if (cap === undefined) return current
    return bound(
      current,
      (mime) => mediaKind(mime) === kind,
      { bytes: Infinity, count: cap.trigger },
      { bytes: Infinity, count: cap.target },
    )
  }, base)
  if (overrides.totalBytes === undefined) return counted
  // This trigger is only just below a rejected size, so a retry must reach the target even within a new batch.
  return bound(
    counted,
    (mime) => mediaKind(mime) !== undefined,
    { bytes: overrides.totalBytes.trigger },
    { bytes: overrides.totalBytes.target },
    false,
  )
}

type Budget = { readonly bytes: number; readonly count?: number }

const bound = (
  messages: TextRequest["messages"],
  matches: (mime: string) => boolean,
  trigger: Budget,
  target: Budget,
  keepBatch = true,
  history?: ImageHistory,
) => {
  const sizes: Array<number> = []
  const keys: Array<string | undefined> = []
  // For each item, the first item of its batch: the media sent together after an assistant message.
  const starts: Array<number> = []
  let start = 0
  for (const message of messages) {
    let ordinal = 0
    forEachMedia([message], (mime, size, call) => {
      if (!matches(mime)) return
      if (history) {
        const id = call ?? message.id
        keys.push(
          id
            ? JSON.stringify([history.session, history.route, message.role, call !== undefined, id, ordinal])
            : undefined,
        )
        ordinal++
      }
      sizes.push(size)
      starts.push(start)
    })
    if (message.role === "assistant") start = sizes.length
  }
  if (sizes.length === 0) return messages
  // Replay the media in order, dropping the oldest down to the target whenever the kept payload passes the trigger.
  // A new item then moves the cut only every (trigger - target) instead of on every request, so the replaced prefix,
  // and with it the provider's prompt cache, stays the same between cuts.
  // The model has not seen the item's own batch yet, so with `keepBatch` a cut stops there while the batch
  // is within the trigger.
  let cut = 0
  let kept = 0
  let batch = 0
  for (let index = 0; index < sizes.length; index++) {
    const first = starts[index]!
    batch = (first === index ? 0 : batch) + sizes[index]!
    kept += sizes[index]!
    if (kept <= trigger.bytes && index + 1 - cut <= (trigger.count ?? Infinity)) continue
    const fits = keepBatch && batch <= trigger.bytes && index + 1 - first <= (trigger.count ?? Infinity)
    const end = fits ? first : index + 1
    while (cut < end && (kept > target.bytes || index + 1 - cut > (target.count ?? Infinity))) kept -= sizes[cut++]!
  }
  if (cut === 0 && !history?.removed.size) return messages

  let index = 0
  return replaceMedia(messages, (media) => {
    if (!matches(media.mime)) return
    const position = index++
    // Remote media in the trimmed prefix only helps satisfy a count limit.
    if (trigger.count === undefined && sizes[position] === 0) return
    const key = keys[position]
    if (history && key && media.inline && (position < cut || history.removed.has(key))) {
      // Check the full attachment because hooks can change the payload at a stable position.
      const digest = createHash("sha256").update(media.mime).update(media.inline.data).digest("hex")
      if (position >= cut && history.removed.get(key) !== digest) return
      history.removed.delete(key)
      history.removed.set(key, digest)
      if (history.removed.size > 4096) history.removed.delete(history.removed.keys().next().value!)
      return removedNote(media)
    }
    if (position >= cut) return
    return removedNote(media)
  })
}

type Definitions = PluginHooks.Domains["session"]["context"]["tools"]

/** Builds the model request for each session flow. Each entry runs its own plugin hook. */
export interface Interface {
  /** Apply provider routing and HTTP hooks to a prepared request without changing its prompt. */
  readonly provider: (
    scope: Omit<PluginHooks.Domains["session"]["model.request"], "baseURL" | "headers">,
    projectID: Project.ID,
    base: TextRequest,
  ) => Effect.Effect<Pick<Prepared, "request" | "options">>
  readonly primary: (input: Input) => Effect.Effect<Prepared<SessionContext>>
  readonly compaction: (input: Input) => Effect.Effect<Prepared<SessionCompaction>>
  readonly generate: (input: Input) => Effect.Effect<Prepared<SessionGenerate>>
  readonly title: (input: Input) => Effect.Effect<Prepared<SessionTitle>>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/SessionModelRequest") {}

const replaceCodeModeParallel = (system: Array<SystemPart>): Array<SystemPart> => {
  const first = system[0]
  if (first === undefined) return system
  const text = first.text.replace(SessionSystemPrompt.PARALLEL_TOOLS_LINE, SessionSystemPrompt.CODEMODE_PARALLEL_LINE)
  if (text === first.text) return system
  return [{ ...first, text }, ...system.slice(1)]
}

export const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const hooks = yield* PluginHooks.Service
    const transport = yield* SessionModelTransport.Service
    const app = yield* App.Service
    const database = Option.getOrUndefined(yield* Effect.serviceOption(Database.Service))
    const flags = Option.getOrUndefined(yield* Effect.serviceOption(Flag.Service))
    const mediaLimits = Option.getOrUndefined(yield* Effect.serviceOption(MediaLimit.Service))
    const removed = new Map<string, string>()
    const projectFallback = yield* SessionProjectFallback.make
    const prepare = Effect.fn("SessionModelRequest.prepare")(function* <
      S extends SessionRequest & { tools?: Definitions },
    >(kind: SessionRequestKind, input: Input, shape: (draft: SessionRequest, tools: Definitions) => Effect.Effect<S>) {
      const session = input.session
      const model = input.model
      const scope = { sessionID: session.id, agent: input.agent, model: model.ref, kind }
      const tools = input.tools ?? {
        definitions: [],
        execute: () => new Tool.Error({ message: "Tools are not available for this request" }),
      }
      // Remember which tool each definition object came from. Hooks rename a tool by moving
      // its definition to a new key, so after the hook we find the tool by object identity.
      // Definitions are shared across steps and sessions, and hooks may edit schemas in place,
      // so each hook gets a deep copy.
      const given = new Map(
        tools.definitions.map(
          (t) => [{ description: t.description, input: JSON.parse(JSON.stringify(t.inputSchema)) }, t] as const,
        ),
      )
      // Hooks see messages in hook shape; with none to run, the history isn't converted at all.
      const converted = yield* hooks.has("session", kind === "primary" ? "context" : kind, model.ref.providerID)
      // Hooks see the default output limit and may change or remove it. Titles keep the provider default, because their
      // reasoning is hard to budget.
      const shaped = yield* shape(
        {
          sessionID: session.id,
          model: model.ref,
          system: input.system,
          messages: converted ? input.messages.map(SessionHookMessage.enter) : input.messages,
          options:
            kind === "primary" || kind === "generate"
              ? { maxTokens: outputLimit(model.limit, input.inputTokens, WINDOW_HEADROOM) }
              : kind === "compaction"
                ? { maxTokens: outputLimit(model.limit, input.inputTokens) }
                : {},
        },
        Object.fromEntries(Array.from(given, ([d, t]) => [t.name, d])),
      )
      // Match by identity first, then by key. Entries matching neither were invented by a
      // hook and are dropped. `t.name` stays the real name so execution can map renames back.
      const byName = new Map(tools.definitions.map((t) => [t.name, t]))
      const hooked = new Map(
        Object.entries(shaped.tools ?? {}).flatMap(([name, d]) => {
          const t = given.get(d) ?? byName.get(name)
          return t ? [[name, { ...t, description: d.description, inputSchema: d.input }] as const] : []
        }),
      )
      const executable =
        input.added === undefined || input.added.length === 0
          ? hooked
          : new Map([...hooked, ...input.added.map((definition) => [definition.name, definition] as const)])
      const offered = Array.from(hooked, ([name, t]) => ({ ...t, name }))
      const preparedMessages = boundMedia(
        unsupportedParts(
          // Strip the stored metadata hooks could read, so it never reaches the provider.
          (converted ? shaped.messages.map(SessionHookMessage.fromHook) : input.messages).map((message) => {
            const { metadata, ...rest } = message
            return metadata === undefined ? message : Message.make(rest)
          }),
          model.capabilities,
          model.model.provider,
          model.model.api.name,
        ),
        mediaLimits?.bounds(session.id, model),
        kind === "primary" ? { session: session.id, route: SessionRunnerModel.routeKey(model), removed } : undefined,
      )
      const tracked =
        database !== undefined &&
        input.messageSeqs !== undefined &&
        (model.model.capabilities?.tools?.updates?.length ?? 0) > 0
          ? yield* ToolState.apply({
              db: database.db,
              sessionID: session.id,
              model: `${model.ref.providerID}/${model.ref.id}`,
              tools: offered,
              messages: preparedMessages,
              seqs: input.messageSeqs,
              persist: kind === "primary",
            })
          : undefined
      const fullCodeMode =
        flags !== undefined &&
        (yield* flags.fullCodeMode({
          providerID: model.ref.providerID,
          id: model.ref.id,
          modelID: model.model.id,
          family: model.family,
        }))
      // Follow the tracked baseline (including step 1) so adding, removing, or renaming execute doesn't flip the cached prompt.
      const hasExecute = tracked
        ? tracked.tools.some((t) => t.name === "execute")
        : Array.from(hooked.values()).some((t) => t.name === "execute")
      const system = fullCodeMode && hasExecute ? replaceCodeModeParallel(shaped.system) : shaped.system
      const entries = Object.entries(shaped.options)
      const generation = Object.fromEntries(
        entries.filter(([k]) => Object.hasOwn(GenerationOptions.fields, k)),
      ) as GenerationOptionsFields
      const native = Object.fromEntries(entries.filter(([k]) => !Object.hasOwn(GenerationOptions.fields, k)))
      const affinity = SessionAffinity.get(session)
      const base = ai.request({
        model: model.model,
        http: {
          headers: {
            "x-opencode-session-id": session.id,
            ...(session.parentID ? { "x-opencode-parent-session-id": session.parentID } : {}),
            "x-session-affinity": affinity,
            "X-Session-Id": affinity,
            ...(session.parentID ? { "x-parent-session-id": session.parentID } : {}),
            "x-opencode-session": affinity,
          },
          fetch: model.fetch,
        },
        // TODO: Persist cache lineage so nested forks reuse the root session's cache key.
        affinity: /^ses_[0-9a-f]{64}$/.test(affinity) ? affinity.slice(4) : affinity,
        // Title prompts are one-shot, so skip explicit cache-write markers (and their surcharge)
        // without passing "none", which also disables free implicit caching and prompt_cache_key.
        cache:
          kind === "title"
            ? { tools: false, system: false, messages: false }
            : model.cache?.ttl === undefined
              ? undefined
              : { ttl: model.cache.ttl },
        system,
        messages: tracked ? tracked.messages : preparedMessages,
        tools: tracked ? tracked.tools : offered,
        ...generation,
        native: Object.keys(native).length === 0 ? undefined : native,
      })

      const projectID = yield* projectFallback.resolve(session.id, session.projectID, input.messages)
      const prepared = yield* provider(scope, projectID, base)
      // HTTP hooks wrap every HTTP request, including the WebSocket fallback path. The route decides
      // which transport actually carries the request, so both hook families are always offered.
      const interceptor: SessionModelTransport.Interceptor | undefined =
        input.webSocket === "session" && model.transport === "websocket"
          ? {
              handshake: (connect) =>
                hooks
                  .trigger("session", "experimental.ws.handshake", {
                    ...scope,
                    url: connect.url,
                    headers: connect.headers,
                  })
                  .pipe(Effect.map((event) => ({ url: event.url, headers: event.headers }))),
              send: (frame) =>
                hooks
                  .trigger("session", "experimental.ws.send", { ...scope, frame })
                  .pipe(Effect.map((event) => event.frame)),
              receive: (frame) =>
                hooks
                  .trigger("session", "experimental.ws.receive", { ...scope, frame })
                  .pipe(Effect.map((event) => event.frame)),
            }
          : undefined

      return {
        event: system === shaped.system ? shaped : { ...shaped, system },
        request: prepared.request,
        options: {
          ...prepared.options,
          ...(interceptor
            ? {
                webSocket: {
                  session: session.id,
                  idleTimeout: model.chunkTimeout ?? SessionModelTransport.IDLE_TIMEOUT_MS,
                },
              }
            : {}),
        },
        context: transport.context(interceptor),
        retry: (event: Parameters<Prepared["retry"]>[0]) =>
          hooks.trigger("session", "retry", event).pipe(Effect.asVoid),
        // Permission and question tools raise interaction errors as defects. Promise plugins
        // can also rethrow them wrapped in a Tool.Error.
        executeTool: (call: Parameters<Prepared["executeTool"]>[0]) =>
          tools.execute({ ...call, definitions: executable }).pipe(
            Effect.catchCauseFilter(
              (cause) => {
                const interaction = cause.reasons
                  .map((r) => (Cause.isDieReason(r) ? r.defect : Cause.isFailReason(r) ? r.error.error : undefined))
                  .find(
                    (value): value is InteractionError =>
                      value instanceof Permission.DeclinedError ||
                      value instanceof Permission.CancelledError ||
                      value instanceof QuestionTool.CancelledError,
                  )
                return interaction ? Result.succeed(interaction) : Result.fail(cause)
              },
              (interaction) => Effect.fail(interaction),
            ),
          ),
      }
    })

    const provider: Interface["provider"] = Effect.fnUntraced(function* (scope, projectID, base) {
      const baseURL = base.model.api.baseURL
      const modelHook = yield* hooks.trigger("session", "model.request", {
        ...scope,
        baseURL,
        headers: {
          ...base.http?.headers,
          "User-Agent": App.useragent(app),
          "x-opencode-project": projectID,
          "x-opencode-client": app.name,
        },
      })
      const request = {
        ...base,
        model:
          modelHook.baseURL !== undefined && modelHook.baseURL !== baseURL
            ? { ...base.model, api: base.model.api.with({ baseURL: modelHook.baseURL }) }
            : base.model,
        http: { ...base.http, headers: Object.keys(modelHook.headers).length === 0 ? undefined : modelHook.headers },
      }
      const hasHttpHooks =
        (yield* hooks.has("session", "http.request", scope.model.providerID)) ||
        (yield* hooks.has("session", "http.response", scope.model.providerID))
      const http: StreamOptions["http"] = hasHttpHooks
        ? (req, handler) =>
            Effect.gen(function* () {
              const request = yield* HttpClientRequest.toWeb(req)
              const before = yield* hooks.trigger("session", "http.request", { ...scope, request, response: undefined })
              const reply = (sent: HttpClientRequest.HttpClientRequest, response: Response) =>
                hooks
                  .trigger("session", "http.response", { ...scope, request: before.request, response })
                  .pipe(Effect.map((after) => HttpClientResponse.fromWeb(sent, after.response)))
              if (before.response) return yield* reply(HttpClientRequest.fromWeb(before.request), before.response)
              // A hook that kept the request object cannot have replaced its body, so the original body is sent as is.
              // Reading it back would hold a second full copy of the request, screenshots included, for the whole call.
              const sent =
                before.request === request
                  ? HttpClientRequest.setBody(HttpClientRequest.fromWeb(request), req.body)
                  : before.request.body
                    ? HttpClientRequest.bodyUint8Array(
                        HttpClientRequest.fromWeb(before.request),
                        new Uint8Array(yield* Effect.promise(() => before.request.clone().arrayBuffer())),
                        before.request.headers.get("content-type") ?? undefined,
                      )
                    : HttpClientRequest.fromWeb(before.request)
              const res = yield* handler(sent)
              const response = new Response(
                [204, 205, 304].includes(res.status) ? null : yield* Stream.toReadableStreamEffect(res.stream),
                { status: res.status, headers: res.headers },
              )
              return yield* reply(sent, response)
            })
        : undefined
      return { request, options: http ? { http } : {} }
    })

    const agentHook =
      (name: "context" | "compaction" | "generate", agent: Agent.ID) => (draft: SessionRequest, tools: Definitions) =>
        hooks.trigger("session", name, { ...draft, agent, tools })

    return Service.of({
      provider,
      primary: (input) => prepare("primary", input, agentHook("context", input.agent)),
      compaction: (input) => prepare("compaction", input, agentHook("compaction", input.agent)),
      generate: (input) => prepare("generate", input, agentHook("generate", input.agent)),
      title: (input) => prepare("title", input, (draft) => hooks.trigger("session", "title", draft)),
    })
  }),
)

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [
    PluginHooks.node,
    SessionModelTransport.node,
    App.node,
    Database.node,
    Flag.node,
    MediaLimit.node,
    Location.node,
    Project.node,
    Environment.node,
    FSUtil.node,
    Global.node,
  ],
})
