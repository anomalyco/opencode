export * as SessionHookMessage from "./hook-message.js"

import type { Message } from "@opencode/ai/effect"
import type { SessionRequestMessage } from "@opencode/plugin/effect/session"

/** A request message as core builds it. `metadata` is the stored Session message's, for hooks to read. */
export type RequestMessage = Message & { readonly metadata?: Record<string, unknown> }

type Metadata = { readonly native?: unknown; readonly providerMetadata?: unknown }

/** Hooks see provider metadata as `providerMetadata`, its name before `@opencode/ai` called it `native`. */
export const toHook = (message: RequestMessage | SessionRequestMessage) =>
  move(message, toProviderMetadata) as SessionRequestMessage

/** Back to `native`: the hook's `native` if it set that key, otherwise `providerMetadata`. */
export const fromHook = (message: SessionRequestMessage) => move(message, toNative) as RequestMessage

/** A copy of `source` with `fields`, keeping its prototype so class-built messages and parts stay instances. */
export const copy = <T extends object>(source: object, fields: T): T =>
  Object.setPrototypeOf(fields, Object.getPrototypeOf(source))

const toProviderMetadata = (value: object) => {
  if (!Object.hasOwn(value, "native")) return value
  const { native, ...rest } = value as Metadata
  return copy(value, { ...rest, providerMetadata: native })
}

const toNative = (value: object) => {
  if (!Object.hasOwn(value, "providerMetadata")) return value
  const { native, providerMetadata, ...rest } = value as Metadata
  return copy(value, { ...rest, native: Object.hasOwn(value, "native") ? native : providerMetadata })
}

const move = (message: { readonly content: ReadonlyArray<object> }, rename: (value: object) => object) => {
  const content = message.content.map(rename)
  const renamed = rename(message)
  if (renamed === message && content.every((part, index) => part === message.content[index])) return message
  return copy(renamed, { ...renamed, content })
}
