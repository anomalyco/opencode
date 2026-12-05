export * as SessionHookMessage from "./hook-message.js"

import { Message } from "@opencode/ai/effect"
import type { SessionRequestMessage } from "@opencode/plugin/effect/session"

/** A request message as core builds it. `metadata` is the stored Session message's, for hooks to read. */
export type RequestMessage = Message & { readonly metadata?: Record<string, unknown> }

/**
 * Hooks see provider metadata as `providerMetadata`, the name plugins had before `@opencode/ai` called it `native`.
 * Messages and parts that carry none keep their identity.
 */
export const toHook = (message: RequestMessage) => move(message, toProviderMetadata) as SessionRequestMessage

/** The request message a hook left, without the stored metadata, which never reaches the provider. */
export const fromHook = (message: SessionRequestMessage) => {
  const moved = move(message, toNative) as SessionRequestMessage
  if (moved === message && message.metadata === undefined) return Message.make(message as Message)
  const { metadata: _, ...rest } = moved
  return Message.make(rest as Message)
}

const move = (message: { readonly content: ReadonlyArray<object> }, rename: (value: object) => object) => {
  const content = message.content.map(rename)
  const renamed = rename(message)
  if (renamed === message && content.every((part, index) => part === message.content[index])) return message
  return { ...renamed, content }
}

// The copy also keeps `native` as a hidden property: a hook that rebuilds a message with an `@opencode/ai`
// constructor, which keeps only `native`, doesn't lose it, while spreads and `JSON.stringify` see only
// `providerMetadata`.
const toProviderMetadata = (value: object) => {
  const native = (value as { readonly native?: unknown }).native
  if (native === undefined) return value
  const { native: _, ...rest } = value as { readonly native?: unknown }
  return Object.defineProperty({ ...rest, providerMetadata: native }, "native", { value: native, writable: true })
}

// `providerMetadata` wins, even over a `native` the hook set with an `@opencode/ai` constructor. A copy whose
// `providerMetadata` the hook deleted drops its hidden `native` too.
const toNative = (value: object) => {
  if (Object.hasOwn(value, "providerMetadata")) {
    const { providerMetadata, ...rest } = value as { readonly providerMetadata?: unknown }
    return { ...rest, native: providerMetadata }
  }
  if (Object.getOwnPropertyDescriptor(value, "native")?.enumerable === false) return { ...value }
  return value
}
