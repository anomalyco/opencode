import { iconNames, type IconName } from "@opencode/ui/icons/provider"

/**
 * The provider logo to show for a provider, or undefined when it has none of its own.
 * Tries the canonical provider, then its non token-plan variant, then the ID without the `console-` prefix.
 * Pass a model ID to show the logo of its vendor prefix first (`anthropic/claude-opus-4` on a gateway shows Anthropic's).
 */
export function providerIconID(provider: { id: string; canonical?: string }, modelID?: string) {
  // SAFETY: the cast only lets `includes` look up any string; the type guard narrows on the result.
  return [
    modelID?.includes("/") ? modelID.split("/")[0] : undefined,
    provider.canonical,
    provider.canonical?.replace(/-token-plan$/, ""),
    provider.id.replace(/^console-/, ""),
  ].find((id): id is IconName => !!id && id !== "synthetic" && iconNames.includes(id as IconName))
}
