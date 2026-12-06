export * as SessionHookMessage from "./hook-message.js"

import type { Message } from "@opencode/ai/effect"
import type { SessionRequestMessage } from "@opencode/plugin/effect/session"

/** A request message as core builds it. `metadata` is the stored Session message's, for hooks to read. */
export type RequestMessage = Message & { readonly metadata?: Record<string, unknown> }

type Metadata = { readonly native?: unknown; readonly providerMetadata?: unknown }

/** Hooks see provider metadata as `providerMetadata`, its name before `@opencode/ai` called it `native`. */
export const toHook = (message: RequestMessage | SessionRequestMessage) =>
  move(message, "native", toProviderMetadata) as SessionRequestMessage

/** Back to `native`: the hook's `native` if it set that key, otherwise `providerMetadata`. */
export const fromHook = (message: SessionRequestMessage) => move(message, "providerMetadata", toNative) as RequestMessage

const toProviderMetadata = (value: object) => {
  const { native, ...rest } = value as Metadata
  return { ...rest, providerMetadata: native }
}

const toNative = (value: object) => {
  const { native, providerMetadata, ...rest } = value as Metadata
  return { ...rest, native: Object.hasOwn(value, "native") ? native : providerMetadata }
}

const move = (
  message: { readonly content: ReadonlyArray<object> },
  key: keyof Metadata,
  rename: (value: object) => object,
) => {
  const parts = message.content
  let first = -1
  for (let i = 0; i < parts.length; i++) {
    if (!Object.hasOwn(parts[i]!, key)) continue
    first = i
    break
  }
  const hasMessageKey = Object.hasOwn(message, key)
  if (first === -1 && !hasMessageKey) return message
  const renamed = hasMessageKey ? rename(message) : message
  if (first === -1) return renamed
  const content = parts.slice()
  content[first] = rename(parts[first]!)
  for (let i = first + 1; i < parts.length; i++) {
    const part = parts[i]!
    if (Object.hasOwn(part, key)) content[i] = rename(part)
  }
  return { ...renamed, content }
}
