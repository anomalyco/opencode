import type { Message as AIMessage } from "@opencode/ai/effect"

// Hooks also show `native` under the name plugins used before it, `providerMetadata`.
type WithProviderMetadata<T> = T extends unknown
  ? "native" extends keyof T
    ? T & {
        /** @deprecated Use `native`. */
        readonly providerMetadata?: T["native"]
      }
    : T
  : never

type HookMessage<M> = M extends { readonly content: ReadonlyArray<infer Part> }
  ? Omit<WithProviderMetadata<M>, "content"> & { readonly content: ReadonlyArray<WithProviderMetadata<Part>> }
  : never

/** A model message as hooks see it: provider metadata is in `native`, and in the deprecated `providerMetadata`. */
export type Message = HookMessage<AIMessage>
