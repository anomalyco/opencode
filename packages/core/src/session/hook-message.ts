export * as SessionHookMessage from "./hook-message.js"

import { Media, type Message } from "@opencode/ai/effect"
import type { SessionRequestMessage } from "@opencode/plugin/effect/session"

/** A request message as core builds it. `metadata` is the stored Session message's, for hooks to read. */
export type RequestMessage = Message & { readonly metadata?: Record<string, unknown> }

type Metadata = { readonly native?: unknown; readonly providerMetadata?: unknown }

/**
 * Converts a request message into hook shape once before hooks run, cloning the nested plain objects and arrays
 * that `toLLMMessages` shares with cached `SessionHistory` rows so a plugin mutating them in place cannot leak
 * into later steps. Strings stay shared by reference (unlike `structuredClone`), keeping large tool payloads
 * and inline media cheap.
 */
export const enter = (message: RequestMessage) => move(message, cloneMessage, clonePart) as SessionRequestMessage

/** Hooks see provider metadata as `providerMetadata`, its name before `@opencode/ai` called it `native`. */
export const toHook = (message: RequestMessage | SessionRequestMessage) =>
  move(message, toProviderMetadata) as SessionRequestMessage

/** Back to `native`: the hook's `native` if it set that key, otherwise `providerMetadata`. */
export const fromHook = (message: SessionRequestMessage) => move(message, toNative) as RequestMessage

const toProviderMetadata = (value: object) => {
  if (!Object.hasOwn(value, "native")) return value
  const { native, ...rest } = value as Metadata
  return { ...rest, providerMetadata: native }
}

const cloneNative = (value: object) => {
  if (!Object.hasOwn(value, "native")) return value
  const { native, ...rest } = value as Metadata
  return { ...rest, providerMetadata: clonePlain(native) }
}

const cloneMessage = (message: RequestMessage) => {
  const base = cloneNative(message)
  return message.metadata === undefined ? base : { ...base, metadata: clonePlain(message.metadata) }
}

const clonePart = (part: RequestMessage["content"][number]) => {
  const base = cloneNative(part)
  if (part.type === "tool-call") {
    const input = clonePlain(part.input)
    return input === part.input ? base : { ...base, input }
  }
  if (part.type === "tool-result" && part.result.type !== "text") {
    return { ...base, result: clonePlain(part.result) }
  }
  if (part.type === "media" && part.media.native !== undefined && part.media.source.type !== "url") {
    return {
      ...base,
      media: Media.from(part.media.source, { info: part.media.info, native: clonePlain(part.media.native) }),
    }
  }
  return base
}

const toNative = (value: object) => {
  if (!Object.hasOwn(value, "providerMetadata")) return value
  const { native, providerMetadata, ...rest } = value as Metadata
  return { ...rest, native: Object.hasOwn(value, "native") ? native : providerMetadata }
}

const move = <M extends { readonly content: ReadonlyArray<object> }>(
  message: M,
  rename: (value: M) => object,
  renamePart: (part: M["content"][number]) => object = rename as (part: M["content"][number]) => object,
) => {
  const content = message.content.map(renamePart)
  const renamed = rename(message)
  if (renamed === message && content.every((part, index) => part === message.content[index])) return message
  return { ...renamed, content }
}

const clonePlain = <T>(value: T): T => {
  if (value === null || typeof value !== "object") return value
  if (Array.isArray(value)) return value.map(clonePlain) as T
  const proto = Object.getPrototypeOf(value)
  if (proto !== Object.prototype && proto !== null) return value
  const out: Record<string, unknown> = proto === null ? Object.create(null) : {}
  for (const [key, item] of Object.entries(value)) {
    const cloned = clonePlain(item)
    if (key === "__proto__") {
      Object.defineProperty(out, key, { value: cloned, enumerable: true, writable: true, configurable: true })
      continue
    }
    out[key] = cloned
  }
  return out as T
}
