import type { Message as AIMessage } from "@opencode/ai/effect"

// Hooks show provider metadata as `providerMetadata`, the name plugins have always used.
type WithProviderMetadata<T> = T extends unknown
  ? "native" extends keyof T
    ? Omit<T, "native" | "providerMetadata"> & {
        readonly providerMetadata?: T["native"]
        /** The new name for `providerMetadata`; set it to replace `providerMetadata`. */
        readonly native?: T["native"]
      }
    : T
  : never

type HookMessage<M> = M extends { readonly content: ReadonlyArray<infer Part> }
  ? Omit<WithProviderMetadata<M>, "content"> & { readonly content: ReadonlyArray<WithProviderMetadata<Part>> }
  : never

/** A model message as hooks see it: the message and its parts carry provider metadata in `providerMetadata`. */
export type Message = HookMessage<AIMessage>
