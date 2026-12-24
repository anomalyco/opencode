import type { ConfigExperimental } from "@opencode/schema/config/experimental"
import type { Model } from "@opencode/schema/model"

const fullCodeModeHidden = ["glob", "grep"] as const
// Built-ins that register into Code Mode when the global `full_codemode` flag is on; models outside the allowlist keep
// them as direct tools so they behave identically to `full_codemode: false`.
const fullCodeModeDirect = ["edit", "patch", "read", "shell", "websearch", "write"] as const
const fullCodeModeOnly = ["cancel"] as const

const ALLOWED_FAMILIES = ["claude", "gpt", "gemini", "kimi", "minimax", "glm", "deepseek"] as const
type AllowedFamily = (typeof ALLOWED_FAMILIES)[number]

// Older generations excluded by matching the token immediately after the named token (e.g. "gpt-4o" -> ["gpt", "4o"]).
const EXCLUDED_TOKENS: Record<AllowedFamily, ReadonlyArray<readonly [string, string]>> = {
  claude: [
    ["claude", "2"],
    ["claude", "3"],
    ["claude", "instant"],
    ["opus", "3"],
    ["sonnet", "3"],
    ["haiku", "3"],
  ],
  gpt: [
    ["gpt", "3"],
    ["gpt", "4"],
    ["chatgpt", "4"],
  ],
  gemini: [
    ["gemini", "1"],
    ["gemini", "2"],
  ],
  kimi: [
    ["kimi", "k1"],
    ["kimi", "k2"],
  ],
  minimax: [
    ["minimax", "m1"],
    ["minimax", "m2"],
  ],
  glm: [
    ["glm", "3"],
    ["glm", "4"],
  ],
  deepseek: [
    ["deepseek", "v2"],
    ["deepseek", "v3"],
    ["deepseek", "r1"],
  ],
}

// Glued-version spellings without a separator (e.g. "gpt4o", "glm4", "deepseekv3").
const EXCLUDED_GLUED: Record<AllowedFamily, RegExp> = {
  claude: /(?:^|[^a-z0-9])claude[123]/,
  gpt: /(?:^|[^a-z0-9])gpt[34]/,
  gemini: /(?:^|[^a-z0-9])gemini[12]/,
  kimi: /(?:^|[^a-z0-9])kimik[12]/,
  minimax: /(?:^|[^a-z0-9])minimaxm[12]/,
  glm: /(?:^|[^a-z0-9])glm[1234]/,
  deepseek: /(?:^|[^a-z0-9])deepseek(?:v[123]|r1)/,
}

export interface ModelTools {
  readonly hidden: Set<string>
  readonly direct: Set<string>
}

export function modelTools(input: {
  readonly model?: Model.Info
  readonly websearch: boolean
  readonly fullCodeMode: boolean
}): ModelTools {
  const hidden = new Set<string>()
  if (!input.websearch) hidden.add("websearch")
  // Code Mode programs search through shell, so these tools only add noise.
  for (const name of input.fullCodeMode ? fullCodeModeHidden : fullCodeModeOnly) hidden.add(name)

  // GPT-5+ edits with patch; every other model edits with edit and write.
  if (input.model) {
    for (const name of usesPatch(input.model) ? ["edit", "write"] : ["patch"]) hidden.add(name)
  }

  return { hidden, direct: input.fullCodeMode ? new Set<string>() : new Set<string>(fullCodeModeDirect) }
}

/**
 * Whether `model` runs with full Code Mode under the resolved `experimental.full_codemode` setting:
 * `true`/`false` force every model on or off, a map applies the most-specific matching glob (`false` wins ties), and
 * anything unmatched falls back to the built-in forward-compatible family allowlist.
 */
export function usesFullCodeMode(model: Model.Info | undefined, setting?: ConfigExperimental.FullCodeMode): boolean {
  if (typeof setting === "boolean") return setting
  if (!model) return false
  if (setting !== undefined) {
    const override = matchOverride(model, setting)
    if (override !== undefined) return override
  }
  return isDefaultFullCodeMode(model)
}

function matchOverride(model: Model.Info, rules: Readonly<Record<string, boolean>>): boolean | undefined {
  const tail = (value: string) => (value.includes("/") ? value.slice(value.lastIndexOf("/") + 1) : value)
  const candidates = [
    ...new Set(
      [
        `${model.providerID}/${model.id}`,
        `${model.providerID}/${model.modelID}`,
        model.id,
        model.modelID,
        tail(model.id),
        tail(model.modelID),
        model.family,
      ]
        .filter((value): value is string => Boolean(value))
        .map((value) => value.toLowerCase()),
    ),
  ]
  const matches = Object.entries(rules).flatMap(([raw, value]) => {
    const pattern = raw.trim().toLowerCase()
    if (!pattern) return []
    const regex = globToRegex(pattern)
    if (!candidates.some((candidate) => regex.test(candidate))) return []
    const wildcard = pattern.includes("*") || pattern.includes("?")
    // Exact patterns beat wildcards; longer literal text beats shorter.
    const score = (wildcard ? 0 : 10_000) + pattern.replace(/[*?]/g, "").length
    return [{ score, value }]
  })
  if (matches.length === 0) return undefined
  return matches.reduce((best, item) =>
    item.score > best.score || (item.score === best.score && !item.value && best.value) ? item : best,
  ).value
}

function globToRegex(pattern: string): RegExp {
  const escaped = pattern
    .replace(/[.+^${}()|[\]\\]/g, "\\$&")
    .replace(/\*/g, ".*")
    .replace(/\?/g, ".")
  return new RegExp(`^${escaped}$`)
}

function isDefaultFullCodeMode(model: Model.Info): boolean {
  const family = model.family?.trim().toLowerCase() ?? ""
  const raw = `${model.id} ${model.modelID}`.toLowerCase()
  const tokens = raw.split(/[^a-z0-9]+/).filter(Boolean)

  // Catalogued models are decided by family alone (covers wrapped IDs like GitLab's duo-chat-opus-5-5 and avoids false
  // positives like "kimiko"). Uncatalogued models (custom providers, LiteLLM, vLLM) fall back to ID matching.
  const matched = family
    ? ALLOWED_FAMILIES.find((item) => family === item || family.startsWith(`${item}-`))
    : matchFamilyFromID(raw, tokens)
  if (!matched) return false

  const nextStarts = (first: string, prefix: string) =>
    tokens.some((token, index) => token === first && tokens[index + 1]?.startsWith(prefix))
  const nextIs = (first: string, second: string) =>
    tokens.some((token, index) => token === first && tokens[index + 1] === second)

  if (matched === "gpt" && (tokens.includes("oss") || tokens.includes("4o") || family.startsWith("gpt-oss")))
    return false
  if (
    matched === "deepseek" &&
    (nextIs("deepseek", "chat") ||
      nextIs("deepseek", "reasoner") ||
      tokens.some((token) => token === "r1" || token.startsWith("r1t")))
  )
    return false
  if (EXCLUDED_GLUED[matched].test(raw)) return false
  return !EXCLUDED_TOKENS[matched].some(([first, prefix]) => nextStarts(first, prefix))
}

function matchFamilyFromID(raw: string, tokens: ReadonlyArray<string>): AllowedFamily | undefined {
  if (
    /(?:^|[^a-z0-9])claude(?=$|[^a-z])/.test(raw) ||
    tokens.some((token) => token === "opus" || token === "sonnet" || token === "haiku") ||
    /(?:^|[^a-z0-9])fable[^a-z0-9]*\d/.test(raw)
  )
    return "claude"
  if (/(?:^|[^a-z0-9])gpt(?=$|[^a-z])/.test(raw)) return "gpt"
  if (/(?:^|[^a-z0-9])gemini(?=$|[^a-z])/.test(raw)) return "gemini"
  if (/(?:^|[^a-z0-9])kimi(?=$|[^a-z]|k\d)/.test(raw) || /(?:^|[^a-z0-9])k[3-9](?:\.\d|p\d|[^a-z0-9]|$)/.test(raw))
    return "kimi"
  if (/(?:^|[^a-z0-9])minimax(?=$|[^a-z]|m\d)/.test(raw)) return "minimax"
  if (/(?:^|[^a-z0-9])glm(?=$|[^a-z])/.test(raw)) return "glm"
  if (/(?:^|[^a-z0-9])deepseek(?=$|[^a-z]|v\d|r\d)/.test(raw)) return "deepseek"
  return undefined
}

function usesPatch(model: Model.Info) {
  const id = model.id.toLowerCase()
  const modelID = model.modelID.toLowerCase()
  return (
    (id.includes("gpt-") || modelID.includes("gpt-")) &&
    !id.includes("oss") &&
    !modelID.includes("oss") &&
    !id.includes("gpt-4") &&
    !modelID.includes("gpt-4")
  )
}
