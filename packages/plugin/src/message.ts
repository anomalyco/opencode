import type { Message as AIMessage } from "@opencode/ai/effect"

// `@opencode/ai` calls provider metadata `native`; hooks keep the name plugins have always used.
type WithProviderMetadata<T> = T extends unknown
  ? "native" extends keyof T
    ? Omit<T, "native"> & { readonly providerMetadata?: T["native"] }
    : T
  : never

type HookMessage<M> = M extends { readonly content: ReadonlyArray<infer Part> }
  ? Omit<WithProviderMetadata<M>, "content"> & { readonly content: ReadonlyArray<WithProviderMetadata<Part>> }
  : never

/** A model message as hooks see it: the message and its parts carry provider metadata in `providerMetadata`. */
export type Message = HookMessage<AIMessage>
