import { loadRuntimeModules, resolveHostPackageRoots, type RuntimeModuleLoader } from "./runtime-modules.js"

const foreignPkgSuffix = String.raw`(?:node_modules[/\\](@opencode[/\\]plugin|effect)|(@opencode[/\\]plugin|effect)@[^/\\]+@@@\d+)`
const foreignPkgPattern = new RegExp(String.raw`^(.*[/\\]${foreignPkgSuffix})[/\\](.+)$`)

let installed: Readonly<Record<string, RuntimeModuleLoader>> | undefined
const nodeAI = Symbol.for("opencode.ai")
let nodeModules: Promise<Record<string, Record<string, unknown>>> | undefined

export function provides(specifier: string) {
  return installed !== undefined && Object.hasOwn(installed, specifier)
}

export function ensurePluginRuntime() {
  if (typeof Bun === "undefined") {
    // Node's CLI prelude resolves plugins' `@opencode/ai` imports to these, loaded on a plugin's first import.
    ;(globalThis as typeof globalThis & { [nodeAI]?: unknown })[nodeAI] = () =>
      (nodeModules ??= Promise.all([import("@opencode/ai"), import("@opencode/ai/effect")]).then(([root, effect]) => ({
        "@opencode/ai": withProviderMetadata(root),
        "@opencode/ai/effect": withProviderMetadata(effect),
      })))
    return {}
  }
  if (installed) return installed
  const modules = loadRuntimeModules()
  installed = modules
  Bun.plugin({
    name: "opencode-plugin-runtime",
    setup(build) {
      const wrapped = new Map<string, Record<string, unknown>>()
      const share = (specifier: string, exports: Record<string, unknown>) => {
        if (specifier !== "@opencode/ai" && !specifier.startsWith("@opencode/ai/")) return exports
        if (!wrapped.has(specifier)) wrapped.set(specifier, withProviderMetadata(exports))
        return wrapped.get(specifier)!
      }
      for (const [specifier, load] of Object.entries(modules)) {
        build.module(specifier, () => {
          const exports = load()
          return exports instanceof Promise
            ? exports.then((value) => ({ exports: share(specifier, value), loader: "object" as const }))
            : { exports: share(specifier, exports), loader: "object" as const }
        })
      }
      build.onLoad({ filter: createForeignPackageFilter() }, (args) => {
        const match = args.path.match(foreignPkgPattern)
        const target = match ? `${match[2] ?? match[3]}/${match[4]}`.replaceAll("\\", "/") : args.path
        throw new Error(
          `Cannot load "${target}" from plugin node_modules: "${target}" is not provided by OpenCode; plugins must use the host's "effect" and "@opencode/plugin" modules.`,
        )
      })
    },
  })
  return modules
}

export function createForeignPackageFilter(rootsInput: Iterable<string> = resolveHostPackageRoots()) {
  const suffix = String.raw`[/\\]${foreignPkgSuffix}[/\\].*\.[cm]?[jt]sx?(?:[?#].*)?$`
  const roots = [...new Set(rootsInput)]
  if (roots.length === 0) return new RegExp(suffix)
  const escaped = roots
    .map((value) => value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&").replace(/(?:\\\/|\\\\|\/)+/g, "[/\\\\]"))
    .join("|")
  return new RegExp(`^(?!(?:${escaped})[/\\\\]).*${suffix}`)
}

// Plugins written before `@opencode/ai` renamed provider metadata to `native` still pass `providerMetadata` to its
// message and part constructors, and session hooks still show it under that name. Plugins get `@opencode/ai` with
// each constructor moving `providerMetadata` to `native` (`native` wins when both are set) before the real one runs.

/** `module` with each `…Part` and `…Message` export, and their own static functions, accepting `providerMetadata`. */
function withProviderMetadata<M extends object>(module: M): M {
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
