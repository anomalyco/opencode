const configKeys = [
  "OPENCODE_CONFIG",
  "OPENCODE_CONFIG_DIR",
  "OPENCODE_CONFIG_CONTENT",
  "OPENCODE_CONFIG_PROJECT_DISABLE",
  "OPENCODE_DISABLE_PROJECT_CONFIG",
  "OPENCODE_DISABLE_CLAUDE_CODE",
  "OPENCODE_DISABLE_CLAUDE_CODE_PROMPT",
  "OPENCODE_DISABLE_CLAUDE_CODE_SKILLS",
]

export function applyServiceEnvironment(
  environment: Record<string, string | undefined>,
  saved: Record<string, string> | undefined,
) {
  // A caller can use these overrides in a private server. A shared service takes them from service.json.
  for (const key of configKeys) delete environment[key]
  Object.assign(environment, saved)
}
