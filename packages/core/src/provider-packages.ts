export * as ProviderPackages from "./provider-packages.js"

import { AISDKNative } from "./aisdk-native.js"
import {
  GENERATED_PROVIDER_PACKAGES,
  type AuthKind,
  type GeneratedProviderPackage,
} from "./provider-packages.generated.js"

export type { AuthKind, GeneratedProviderPackage }
export type Spec = GeneratedProviderPackage

/**
 * Legacy `@opencode/ai/providers/*` paths removed from `@opencode/ai` that existing user configs,
 * Copilot routes, and catalogs may still name. Each maps to its replacement generated entrypoint.
 */
export const aliases: Readonly<Record<string, string>> = {
  "@opencode/ai/providers/openai-compatible-responses": "@opencode/ai/providers/openai-compatible/responses",
}

/** Native `@opencode/ai/providers/*` entrypoints bundled with Core and loadable by name from config. */
export const all: ReadonlySet<string> = new Set([
  ...Object.keys(GENERATED_PROVIDER_PACKAGES),
  ...Object.keys(aliases),
])

function canonical(specifier: string | undefined): string | undefined {
  const normalized = AISDKNative.packageName(specifier)
  if (normalized === undefined) return undefined
  return Object.hasOwn(aliases, normalized) ? aliases[normalized] : normalized
}

/** Generated metadata for a bundled `@opencode/ai/providers/*` specifier (accepts legacy aliases and old npm scope). */
export function get(specifier: string | undefined): GeneratedProviderPackage | undefined {
  const key = canonical(specifier)
  if (key === undefined || !Object.hasOwn(GENERATED_PROVIDER_PACKAGES, key)) return undefined
  return GENERATED_PROVIDER_PACKAGES[key]
}

export function load(specifier: string): (() => Promise<unknown>) | undefined {
  return get(specifier)?.load
}

/** Whether the package uses API-key (or auth-token) auth and therefore accepts `apiKey: false` for keyless hosts. */
export function usesAPIKeyAuth(specifier: string | undefined): boolean {
  const auth = get(specifier)?.auth
  return auth === "api-key" || auth === "auth-token"
}