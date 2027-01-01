import type { TextRequest } from "../../schema/index.js"

export const THINKING_BINDING_BETA = "thinking-binding-controls-2026-08-01"
export const THINKING_TITLES_BETA = "thinking-display-titles-2026-12-01"
export const THINKING_UPDATES_BETA = "thinking-display-updates-2026-08-18"

// Accept gateway namespaces and Vertex suffixes without treating a snapshot date as a minor version.
export const claudeVersion = (id: string) => {
  const match = /(?:^|[./])claude-(?<family>[a-z]+)-(?<major>\d+)(?:[.-](?<minor>\d{1,2}))?(?:$|[-:@])/.exec(
    id.toLowerCase(),
  )?.groups
  if (!match) return undefined
  return { family: match.family, major: Number(match.major), minor: Number(match.minor ?? 0) }
}

export const claudeAtLeast = (id: string, major: number, minor = 0) => {
  const version = claudeVersion(id)
  return version !== undefined && (version.major > major || (version.major === major && version.minor >= minor))
}

export const supportsThinkingBlockBinding = (model: TextRequest["model"]) =>
  model.capabilities?.reasoning?.blockBinding ?? claudeAtLeast(model.id, 5, 1)

// Anthropic rejects `effort: null` on mid-conversation resets, so resolve the model's actual default.
export const defaultClaudeEffort = (model: TextRequest["model"]): string => {
  const configured = model.capabilities?.reasoning?.default
  if (configured?.type === "effort") return configured.value
  const version = claudeVersion(model.id)
  if (!version) return "high"
  if (version.family === "opus" || version.family === "haiku")
    return version.major > 5 || (version.major === 5 && version.minor >= 5) ? "medium" : "high"
  if (version.family === "sonnet")
    return version.major > 5 || (version.major === 5 && version.minor >= 6) ? "medium" : "high"
  return "high"
}
