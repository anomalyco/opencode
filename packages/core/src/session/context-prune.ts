export * as SessionContextPrune from "./context-prune.js"

import type {
  SessionContextPruneKind,
  SessionContextPruneMessage,
  SessionContextPrunePart,
  SessionContextPruneSpec,
} from "@opencode/plugin/effect/session"
import { Effect, Option } from "effect"
import { PluginHooks } from "../plugin/hooks.js"
import { SessionMessage } from "./message.js"
import type { SessionSchema } from "./schema.js"

/**
 * Kernel-side half of context slimming. The kernel only classifies message/part types and applies
 * a range + keep/prune spec supplied by a client plugin; all product rules (which blocks are
 * complete, what to keep, when to slim) live outside the kernel.
 */

export const TYPE_ASSISTANT = "assistant"
export const TYPE_ASSISTANT_TEXT = "assistant.text"
export const TYPE_ASSISTANT_REASONING = "assistant.reasoning"
export const TYPE_ASSISTANT_TOOL = "assistant.tool"
export const TOOL_TYPE_PREFIX = "assistant.tool:"

export const messageTags = (message: SessionMessage.Info | SessionMessage.MediaInfo): ReadonlyArray<string> =>
  message.type === "assistant" ? [TYPE_ASSISTANT] : [message.type]

export const partTags = (part: SessionMessage.AssistantContent): ReadonlyArray<string> => {
  if (part.type === "text") return [TYPE_ASSISTANT, TYPE_ASSISTANT_TEXT]
  if (part.type === "reasoning") return [TYPE_ASSISTANT, TYPE_ASSISTANT_REASONING]
  return [TYPE_ASSISTANT, TYPE_ASSISTANT_TOOL, `${TOOL_TYPE_PREFIX}${part.name}`]
}

export const toolType = (name: string) => `${TOOL_TYPE_PREFIX}${name}`

const describePart = (part: SessionMessage.AssistantContent): SessionContextPrunePart => {
  const base = { type: part.type, tags: partTags(part) } as const
  if (part.type !== "tool") return base
  return {
    ...base,
    name: part.name,
    status: part.state.status,
    ...(part.executed === undefined ? {} : { executed: part.executed }),
  }
}

const describeError = (error: { readonly type: string; readonly message: string }) => ({
  type: error.type,
  message: error.message,
})

export const describe = (
  message: SessionMessage.Info | SessionMessage.MediaInfo,
): SessionContextPruneMessage => {
  const base = {
    id: message.id,
    type: message.type,
    tags: messageTags(message),
    ...(message.metadata === undefined ? {} : { metadata: message.metadata }),
  }
  if (message.type === "assistant") {
    return {
      ...base,
      assistant: {
        completed: message.time.completed !== undefined,
        ...(message.finish === undefined ? {} : { finish: message.finish }),
        ...(message.rawFinish === undefined ? {} : { rawFinish: message.rawFinish }),
        ...(message.error === undefined ? {} : { error: describeError(message.error) }),
        hasText: message.content.some((part) => part.type === "text" && part.text.trim().length > 0),
        parts: message.content.map(describePart),
      },
    }
  }
  if (message.type === "idle") {
    return {
      ...base,
      idle: {
        outcome: message.outcome,
        ...(message.error === undefined ? {} : { error: describeError(message.error) }),
      },
    }
  }
  if (message.type === "compaction") {
    return { ...base, compaction: { status: message.status } }
  }
  return base
}

export const describeAll = (
  messages: ReadonlyArray<SessionMessage.Info | SessionMessage.MediaInfo>,
): ReadonlyArray<SessionContextPruneMessage> => messages.map(describe)

type TypeList = ReadonlyArray<string> | null

const isTypeList = (value: unknown): value is TypeList =>
  value === null || (Array.isArray(value) && value.every((item) => typeof item === "string"))

const isValidSpec = (spec: SessionContextPruneSpec | null | undefined): spec is SessionContextPruneSpec => {
  if (spec === null || spec === undefined || typeof spec !== "object") return false
  const candidate = spec as Partial<SessionContextPruneSpec>
  const validAnchor = (value: unknown) => value === null || typeof value === "string"
  return validAnchor(candidate.startID) && validAnchor(candidate.endID) && isTypeList(candidate.keep) && isTypeList(candidate.prune)
}

const matches = (tags: ReadonlyArray<string>, list: ReadonlyArray<string>) =>
  tags.some((tag) => list.includes(tag))

export const survives = (tags: ReadonlyArray<string>, spec: SessionContextPruneSpec): boolean => {
  if (spec.keep !== null && !matches(tags, spec.keep)) return false
  if (spec.prune !== null && matches(tags, spec.prune)) return false
  return true
}

const resolveRange = (
  messages: ReadonlyArray<{ readonly id: string }>,
  spec: SessionContextPruneSpec,
): { readonly start: number; readonly end: number } | undefined => {
  const start = spec.startID === null ? 0 : messages.findIndex((message) => message.id === spec.startID)
  if (start === -1) return undefined
  const end = spec.endID === null ? messages.length : messages.findIndex((message) => message.id === spec.endID)
  if (end === -1) return undefined
  if (end < start) return undefined
  return { start, end }
}

const slimAssistant = <M extends SessionMessage.Info | SessionMessage.MediaInfo>(
  message: M,
  spec: SessionContextPruneSpec,
): M | undefined => {
  if (message.type !== "assistant") return message
  const content = message.content.filter((part) => survives(partTags(part), spec))
  if (content.length === 0) return undefined
  const changed = content.length !== message.content.length || content.some((part, index) => part !== message.content[index])
  const hasUsage = message.tokens !== undefined || message.cost !== undefined
  if (!changed && !hasUsage) return message
  // The step's usage described the unpruned request; keeping it would make compaction size the
  // slimmed context by the old full transcript. Context usage re-estimates from the kept parts.
  const { tokens: _tokens, cost: _cost, ...rest } = message
  return { ...rest, content: changed ? content : message.content } as M
}

export const apply = <M extends SessionMessage.Info | SessionMessage.MediaInfo>(
  messages: readonly M[],
  spec: SessionContextPruneSpec | null | undefined,
): M[] => {
  if (!isValidSpec(spec)) return messages as M[]
  const range = resolveRange(messages, spec)
  if (!range || range.start === range.end) return messages as M[]
  const result: M[] = []
  let changed = false
  for (let index = 0; index < messages.length; index += 1) {
    const message = messages[index]!
    if (index < range.start || index >= range.end) {
      result.push(message)
      continue
    }
    if (message.type === "assistant") {
      const slimmed = slimAssistant(message, spec)
      if (slimmed === undefined) {
        changed = true
        continue
      }
      if (slimmed !== message) changed = true
      result.push(slimmed)
      continue
    }
    if (!survives(messageTags(message), spec)) {
      changed = true
      continue
    }
    result.push(message)
  }
  return changed ? result : (messages as M[])
}

export const applyEntries = <E extends { readonly message: SessionMessage.Info | SessionMessage.MediaInfo }>(
  entries: readonly E[],
  spec: SessionContextPruneSpec | null | undefined,
): E[] => {
  if (!isValidSpec(spec)) return entries as E[]
  const messages = entries.map((entry) => entry.message)
  const slimmed = apply(messages, spec)
  if (slimmed === messages) return entries as E[]
  const byID = new Map<string, E>()
  for (const entry of entries) byID.set(entry.message.id, entry)
  const result: E[] = []
  for (const message of slimmed) {
    const original = byID.get(message.id)
    if (!original) continue
    result.push(message === original.message ? original : ({ ...original, message } as E))
  }
  return result
}

/**
 * Asks registered plugins for a pruning spec for the current model request, then applies it.
 * Without a plugin hook or a valid spec the messages are returned untouched.
 */
export const resolve = Effect.fn("SessionContextPrune.resolve")(function* (
  sessionID: SessionSchema.ID,
  kind: SessionContextPruneKind,
  messages: ReadonlyArray<SessionMessage.Info | SessionMessage.MediaInfo>,
) {
  const hooks = Option.getOrUndefined(yield* Effect.serviceOption(PluginHooks.Service))
  if (hooks === undefined) return messages as ReadonlyArray<SessionMessage.Info>
  if (!(yield* hooks.has("session", "context.prune"))) return messages as ReadonlyArray<SessionMessage.Info>
  const event = yield* hooks.trigger("session", "context.prune", {
    sessionID,
    kind,
    messages: describeAll(messages),
  })
  return apply(messages, event.spec) as ReadonlyArray<SessionMessage.Info>
})

export const resolveEntries = Effect.fn("SessionContextPrune.resolveEntries")(function* <
  E extends { readonly message: SessionMessage.Info | SessionMessage.MediaInfo },
>(sessionID: SessionSchema.ID, kind: SessionContextPruneKind, entries: ReadonlyArray<E>) {
  const hooks = Option.getOrUndefined(yield* Effect.serviceOption(PluginHooks.Service))
  if (hooks === undefined) return entries
  if (!(yield* hooks.has("session", "context.prune"))) return entries
  const event = yield* hooks.trigger("session", "context.prune", {
    sessionID,
    kind,
    messages: describeAll(entries.map((entry) => entry.message)),
  })
  return applyEntries(entries, event.spec)
})
