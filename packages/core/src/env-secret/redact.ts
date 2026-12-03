export * as EnvSecretRedact from "./redact.js"

const MIN_SECRET_LENGTH = 4

export interface Redactor {
  readonly active: boolean
  readonly text: (input: string) => string
  readonly value: <T>(input: T) => T
}

const noop: Redactor = {
  active: false,
  text: (input) => input,
  value: (input) => input,
}

export function create(secrets: Readonly<Record<string, string>>): Redactor {
  const needles = new Map<string, string>()

  for (const [name, raw] of Object.entries(secrets)) {
    const replacement = `[REDACTED:${name}]`
    for (const candidate of variants(raw)) {
      if (candidate.length < MIN_SECRET_LENGTH) continue
      if (!needles.has(candidate)) needles.set(candidate, replacement)
    }
  }

  if (needles.size === 0) return noop

  // Match longest needles first so a longer secret wins over any shorter substring.
  const ordered = Array.from(needles.keys()).toSorted((a, b) => b.length - a.length)
  const pattern = new RegExp(ordered.map(escapeRegExp).join("|"), "g")

  const text = (input: string) => {
    if (input.length < MIN_SECRET_LENGTH) return input
    return input.replace(pattern, (match) => needles.get(match) ?? "[REDACTED]")
  }

  const walk = (input: unknown, seen: WeakSet<object>): unknown => {
    if (typeof input === "string") return text(input)
    if (typeof input !== "object" || input === null) return input
    if (seen.has(input)) return input

    if (Array.isArray(input)) {
      seen.add(input)
      let changed = false
      const next = input.map((item) => {
        const scrubbed = walk(item, seen)
        if (scrubbed !== item) changed = true
        return scrubbed
      })
      return changed ? next : input
    }

    if (!isPlainObject(input)) return input
    seen.add(input)
    let changed = false
    const entries = Object.entries(input)
    const next: Record<string, unknown> = {}
    for (const [key, item] of entries) {
      const scrubbed = walk(item, seen)
      if (scrubbed !== item) changed = true
      next[key] = scrubbed
    }
    return changed ? next : input
  }

  return {
    active: true,
    text,
    value: <T>(input: T): T => walk(input, new WeakSet()) as T,
  }
}

function variants(raw: string): string[] {
  const result = new Set<string>()
  const add = (candidate: string) => {
    if (candidate.length >= MIN_SECRET_LENGTH) result.add(candidate)
  }

  add(raw)
  const trimmed = raw.trim()
  if (trimmed !== raw) add(trimmed)

  const base64 = Buffer.from(raw, "utf8").toString("base64")
  add(base64)
  add(Buffer.from(raw, "utf8").toString("base64url"))

  const encoded = encodeURIComponent(raw)
  if (encoded !== raw) {
    add(encoded)
    const lowerHex = encoded.replace(/%[0-9A-F]{2}/g, (seq) => seq.toLowerCase())
    if (lowerHex !== encoded) add(lowerHex)
  }

  return Array.from(result)
}

function escapeRegExp(value: string) {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")
}

function isPlainObject(value: object): value is Record<string, unknown> {
  const proto = Object.getPrototypeOf(value)
  return proto === Object.prototype || proto === null
}