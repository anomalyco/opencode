// Plugins written before `@opencode/ai` renamed provider metadata to `native` still pass `providerMetadata` to its
// message and part constructors, and session hooks still show it under that name. Plugins get `@opencode/ai` through
// this wrapper, which moves `providerMetadata` to `native` (`native` wins when both are set) before the real one runs.

/** The `@opencode/ai` entry points with message and part constructors, by specifier, as plugins get them. */
export const pluginAI = async () => ({
  "@opencode/ai": withProviderMetadata(await import("@opencode/ai")),
  "@opencode/ai/effect": withProviderMetadata(await import("@opencode/ai/effect")),
})

/** `module` with each `…Part` and `…Message` export, and their own static functions, accepting `providerMetadata`. */
export function withProviderMetadata<M extends object>(module: M): M {
  return Object.fromEntries(
    Object.entries(module).map(([name, value]) => [
      name,
      /(Part|Message)$/.test(name) && typeof value === "function" ? wrap(value) : value,
    ]),
  ) as M
}

// Construction returns the real class's instance, so `instanceof`, statics and the schema stay the same.
function wrap(target: Function) {
  const statics = new Map<PropertyKey, unknown>()
  const proxy: Function = new Proxy(target, {
    construct: (target, args, newTarget) =>
      // oxlint-disable-next-line no-restricted-globals -- The proxy builds the real class with the renamed input.
      Reflect.construct(target, args.map(rename), newTarget === proxy ? target : newTarget),
    get: (target, key) => {
      // oxlint-disable-next-line no-restricted-globals -- Proxy forwarding reads the real export's own property.
      const value = Reflect.get(target, key)
      if (typeof value !== "function" || !Object.hasOwn(target, key) || key === "prototype") return value
      if (!statics.has(key)) statics.set(key, (...args: unknown[]) => value.apply(target, args.map(rename)))
      return statics.get(key)
    },
  })
  return proxy
}

// Renames on a message or part and on its `content`; anything else, and anything without the old name, is kept as is.
function rename(value: unknown): unknown {
  if (Array.isArray(value)) {
    const items = value.map(rename)
    return items.some((item, index) => item !== value[index]) ? items : value
  }
  if (typeof value !== "object" || value === null || ![Object.prototype, null].includes(Object.getPrototypeOf(value)))
    return value
  const input = value as { readonly content?: unknown; readonly native?: unknown; readonly providerMetadata?: unknown }
  const content = rename(input.content)
  const legacy = Object.hasOwn(input, "providerMetadata")
  if (!legacy && content === input.content) return value
  const { providerMetadata, ...rest } = input
  return {
    ...rest,
    ...(content === input.content ? {} : { content }),
    ...(legacy ? { native: rest.native ?? providerMetadata } : {}),
  }
}
