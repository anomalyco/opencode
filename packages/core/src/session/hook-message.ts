export * as SessionHookMessage from "./hook-message.js"

import { Message } from "@opencode/ai/effect"
import type { SessionRequestMessage } from "@opencode/plugin/effect/session"

/** A request message as core builds it. `metadata` is the stored Session message's, for hooks to read. */
export type RequestMessage = Message & { readonly metadata?: Record<string, unknown> }

type Metadata = { readonly native?: unknown; readonly providerMetadata?: unknown }

/** Hooks see provider metadata as `providerMetadata`, its name before `@opencode/ai` called it `native`. */
export const toHook = (message: RequestMessage) => move(message, toProviderMetadata) as SessionRequestMessage

/** The request message a hook left, without the stored metadata, which never reaches the provider. */
export const fromHook = (message: SessionRequestMessage) => {
  const moved = move(message, toNative) as SessionRequestMessage
  if (moved === message && message.metadata === undefined) return Message.make(message as Message)
  const { metadata: _, ...rest } = moved
  return Message.make(rest as Message)
}

const toProviderMetadata = (value: object) => {
  if (!Object.hasOwn(value, "native")) return value
  const { native, ...rest } = value as Metadata
  return { ...rest, providerMetadata: native }
}

// A hook that set `native`, the new name, replaces `providerMetadata`.
const toNative = (value: object) => {
  if (!Object.hasOwn(value, "providerMetadata")) return value
  const { native, providerMetadata, ...rest } = value as Metadata
  return { ...rest, native: Object.hasOwn(value, "native") ? native : providerMetadata }
}

const move = (message: { readonly content: ReadonlyArray<object> }, rename: (value: object) => object) => {
  const content = message.content.map(rename)
  const renamed = rename(message)
  if (renamed === message && content.every((part, index) => part === message.content[index])) return message
  return { ...renamed, content }
}
