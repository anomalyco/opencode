export * as Token from "./token.js"

export interface Model {
  readonly ref: { readonly id: string }
  readonly model: { readonly id: string }
  readonly family?: string
}

const BYTES_PER_TOKEN = 3.5

// Cap major/minor at two digits so date suffixes like `-20250514` are not read as minor versions.
const CLAUDE_VERSION = /(?:^|[^a-z])claude-(?:[a-z]+-)?v?(\d{1,2})(?!\d)(?:[.-](\d{1,2})(?!\d))?/
const CLAUDE = /(?:^|[^a-z])claude(?=$|[^a-z])/
const INKLING = /(?:^|[^a-z])inkling(?=$|[^a-z])/
const DENSE = /(?:^|[^a-z])(?:gemini|gemma|ergo)(?=$|[^a-z])/

/** Tokenizer density multiplier relative to `BYTES_PER_TOKEN`. */
export const scale = (model: Model): number => {
  const values = [model.model.id, model.ref.id, model.family ?? ""].map((value) => value.toLowerCase())
  for (const value of values) {
    const match = CLAUDE_VERSION.exec(value)
    if (!match) continue
    const major = Number(match[1])
    const minor = Number(match[2] ?? 0)
    return major > 4 || (major === 4 && minor >= 7) ? 1.5 : 1.2
  }
  for (const value of values) {
    if (CLAUDE.test(value)) return value.includes("instant") ? 1.2 : 1.5
    if (INKLING.test(value)) return 1.2
    if (DENSE.test(value)) return 1.1
  }
  return 1
}

export const estimate = (input: string, multiplier = 1) =>
  Math.max(0, Math.round((Buffer.byteLength(input, "utf8") / BYTES_PER_TOKEN) * multiplier))
