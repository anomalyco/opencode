// One order for every list that ranks providers: the Popular sections in Settings and the connect dialog, and
// the model pickers.
export const popularProviders = [
  "opencode-go",
  "opencode",
  "google-ai-plan",
  "openai",
  "anthropic",
  "claude-agent",
  "github-copilot",
  "google",
  "openrouter",
  "vercel",
]

// Claude Agent is its own provider, but people look for a Claude plan under Anthropic, so the lists of providers
// to connect show it there.
export const listedUnder = new Map([["claude-agent", "anthropic"]])
