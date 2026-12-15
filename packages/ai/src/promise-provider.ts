import { Provider } from "./provider.js"

/** `Provider.Input` from `@opencode/ai/effect`, with `baseURL` a string. */
export interface Input<A extends Provider.Apis, C extends Provider.Catalog = Provider.Catalog>
  extends Omit<Provider.Input<A, C>, "baseURL"> {
  /** Shared by every API that sets none with `with`. */
  readonly baseURL?: string
}

/** `Provider.make` from `@opencode/ai/effect`, taking a string `baseURL`. */
export const make: <const A extends Provider.Apis, const C extends Provider.Catalog = {}>(
  declared: Input<A, C>,
) => ReturnType<typeof Provider.make<A, C>> = Provider.make

export * from "./provider.js"
export * as Provider from "./promise-provider.js"
