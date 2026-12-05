export * as SessionHookMessage from "./hook-message.js"

import { Message } from "@opencode/ai/effect"
import type { SessionRequestMessage } from "@opencode/plugin/effect/session"

/** A request message as core builds it. `metadata` is the stored Session message's, for hooks to read. */
export type RequestMessage = Message & { readonly metadata?: Record<string, unknown> }

type Metadata = { readonly native?: unknown; readonly providerMetadata?: unknown }

/**
 * Hands request messages to hooks with provider metadata under both `native` and the deprecated `providerMetadata`,
 * the same object, and reads back the one a hook changed.
 */
export const handOff = (messages: ReadonlyArray<RequestMessage>) => {
  // The metadata each copy got, to tell which name a hook reassigned. Spreads of a copy are matched by value.
  const given = new WeakMap<object, unknown>()
  const values = new WeakSet<object>()

  const expose = (value: object) => {
    const native = (value as Metadata).native
    if (native === undefined) return value
    const copy = { ...value, providerMetadata: native }
    given.set(copy, native)
    values.add(native as object)
    return copy
  }

  // Exactly one reassigned name wins; when both changed, `native` does. A copy that lost either name was cleared.
  const resolve = (value: object) => {
    const hasNative = Object.hasOwn(value, "native")
    const hasLegacy = Object.hasOwn(value, "providerMetadata")
    if (!hasLegacy && !given.has(value)) return value
    const { native, providerMetadata, ...rest } = value as Metadata
    if (given.has(value)) {
      if (!hasNative || !hasLegacy) return rest
      const original = given.get(value)
      return { ...rest, native: native === original ? providerMetadata : native }
    }
    if (!hasNative) return { ...rest, native: providerMetadata }
    const legacyOnly = values.has(native as object) && !values.has(providerMetadata as object)
    return { ...rest, native: legacyOnly ? providerMetadata : native }
  }

  return {
    messages: messages.map((message) => move(message, expose) as SessionRequestMessage),
    /** The request message a hook left, without the stored metadata, which never reaches the provider. */
    take: (message: SessionRequestMessage) => {
      const moved = move(message, resolve) as SessionRequestMessage
      if (moved === message && message.metadata === undefined) return Message.make(message as Message)
      const { metadata: _, ...rest } = moved
      return Message.make(rest as Message)
    },
  }
}

const move = (message: { readonly content: ReadonlyArray<object> }, rename: (value: object) => object) => {
  const content = message.content.map(rename)
  const renamed = rename(message)
  if (renamed === message && content.every((part, index) => part === message.content[index])) return message
  return { ...renamed, content }
}
