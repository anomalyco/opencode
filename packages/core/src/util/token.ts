export * as Token from "./token.js"

export interface Model {
  readonly ref: { readonly id: string }
  readonly model: { readonly id: string }
  readonly family?: string
}

const CHARS_PER_TOKEN = 3.5
const CJK_TOKENS = 0.75
const NON_ASCII_TOKENS = 0.35
const NON_BMP_TOKENS = 1.2

// Cap major/minor at two digits so date suffixes like `-20250514` are not read as minor versions.
const CLAUDE_VERSION = /(?:^|[^a-z])claude-(?:[a-z]+-)?v?(\d{1,2})(?!\d)(?:[.-](\d{1,2})(?!\d))?/
const CLAUDE = /(?:^|[^a-z])claude(?=$|[^a-z])/
const INKLING = /(?:^|[^a-z])inkling(?=$|[^a-z])/
const DENSE = /(?:^|[^a-z])(?:gemini|gemma|ergo)(?=$|[^a-z])/

const isCjk = (code: number) =>
  (code >= 0x2e80 && code <= 0x9fff) ||
  (code >= 0xac00 && code <= 0xd7af) ||
  (code >= 0xf900 && code <= 0xfaff) ||
  (code >= 0xfe30 && code <= 0xfe4f) ||
  (code >= 0xff00 && code <= 0xffef)

/** Tokenizer density multiplier relative to the base estimator. */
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

export const estimate = (input: string, multiplier = 1) => {
  if (Buffer.byteLength(input, "utf8") === input.length)
    return Math.max(0, Math.round((input.length / CHARS_PER_TOKEN) * multiplier))
  let tokens = 0
  for (let i = 0; i < input.length; i++) {
    const code = input.charCodeAt(i)
    if (code < 0x80) {
      tokens += 1 / CHARS_PER_TOKEN
      continue
    }
    if (code >= 0xd800 && code <= 0xdbff) {
      const next = input.charCodeAt(i + 1)
      if (next >= 0xdc00 && next <= 0xdfff) i++
      tokens += NON_BMP_TOKENS
      continue
    }
    tokens += isCjk(code) ? CJK_TOKENS : NON_ASCII_TOKENS
  }
  return Math.max(0, Math.round(tokens * multiplier))
}
