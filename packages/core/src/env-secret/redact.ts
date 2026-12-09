export * as EnvSecretRedact from "./redact.js"

const MIN_SECRET_LENGTH = 6

export interface Redactor {
  readonly active: boolean
  readonly maxNeedleLength: number
  readonly text: (input: string) => string
  /**
   * Scrubs `body` using `prefix` and `suffix` context so secrets straddling chunk boundaries
   * are still redacted. When `emitLeading` is false (streaming/paginated reads), a secret that
   * began inside `prefix` was already redacted in the preceding chunk so its tail in `body` is
   * stripped; when true (tail-only windows), its tail is replaced with `[REDACTED:<NAME>]`.
   */
  readonly window: (
    prefix: string,
    body: string,
    suffix: string,
    options?: { readonly emitLeading?: boolean },
  ) => string
  readonly value: <T>(input: T) => T
  /**
   * Scrubs a byte stream as it is written, holding back just enough bytes that a value split across chunks is still
   * caught. `end` flushes what was held back.
   */
  readonly stream: () => { readonly push: (chunk: Uint8Array) => Uint8Array; readonly end: () => Uint8Array }
}

const noop: Redactor = {
  active: false,
  maxNeedleLength: 0,
  text: (input) => input,
  window: (_prefix, body) => body,
  value: (input) => input,
  stream: () => ({ push: (chunk) => chunk, end: () => new Uint8Array() }),
}

export function create(secrets: ReadonlyArray<{ readonly name: string; readonly value: string }>): Redactor {
  const needles = new Map<string, string>()

  const register = (name: string, raw: string) => {
    const replacement = `[REDACTED:${name}]`
    for (const candidate of variants(raw)) {
      if (candidate.length < MIN_SECRET_LENGTH) continue
      if (!needles.has(candidate)) needles.set(candidate, replacement)
    }
  }

  secrets.forEach((entry) => register(entry.name, entry.value))

  if (needles.size === 0) return noop

  // Match longest needles first so a longer secret wins over any shorter substring.
  const ordered = Array.from(needles.keys()).toSorted((a, b) => b.length - a.length)
  const maxNeedleLength = ordered[0]?.length ?? 0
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
    const next: Record<string, unknown> = {}
    for (const [key, item] of Object.entries(input)) {
      const scrubbedKey = text(key)
      const scrubbedItem = walk(item, seen)
      if (scrubbedKey !== key || scrubbedItem !== item) changed = true
      next[scrubbedKey] = scrubbedItem
    }
    return changed ? next : input
  }

  const window: Redactor["window"] = (prefix, body, suffix, options) => {
    if (body.length === 0) return body
    const full = `${prefix}${body}${suffix}`
    if (full.length < MIN_SECRET_LENGTH) return body
    const bodyStart = prefix.length
    const bodyEnd = bodyStart + body.length
    const emitLeading = options?.emitLeading ?? true
    const matcher = new RegExp(pattern.source, "g")
    let out = ""
    let cursor = bodyStart

    for (let match = matcher.exec(full); match !== null; match = matcher.exec(full)) {
      const start = match.index
      const end = start + match[0].length
      if (end <= bodyStart) continue
      if (start >= bodyEnd) break
      const clampedStart = Math.max(start, cursor)
      const clampedEnd = Math.min(end, bodyEnd)
      if (clampedStart > cursor) out += full.slice(cursor, clampedStart)
      if (start >= bodyStart || emitLeading) {
        out += needles.get(match[0]) ?? "[REDACTED]"
      }
      cursor = Math.max(cursor, clampedEnd)
    }

    if (cursor < bodyEnd) out += full.slice(cursor, bodyEnd)
    return out
  }

  // Bytes are matched as latin1, one character per byte, so a needle matches its exact UTF-8 bytes.
  const byteNeedles = new Map(
    Array.from(needles, ([needle, replacement]) => [Buffer.from(needle, "utf8").toString("latin1"), replacement]),
  )
  const byteOrder = Array.from(byteNeedles.keys()).toSorted((a, b) => b.length - a.length)
  const bytePattern = new RegExp(byteOrder.map(escapeRegExp).join("|"), "g")
  const hold = (byteOrder[0]?.length ?? 1) - 1

  const stream = () => {
    let pending = ""
    // Scrubs `text` up to `limit`, extending past it to the end of a value that starts before it.
    const scrub = (text: string, limit: number) => {
      const matcher = new RegExp(bytePattern.source, "g")
      let out = ""
      let cursor = 0
      for (let match = matcher.exec(text); match !== null && match.index < limit; match = matcher.exec(text)) {
        out += text.slice(cursor, match.index) + (byteNeedles.get(match[0]) ?? "[REDACTED]")
        cursor = match.index + match[0].length
      }
      const cut = Math.max(cursor, limit)
      return { out: out + text.slice(cursor, cut), rest: text.slice(cut) }
    }
    return {
      push: (chunk: Uint8Array) => {
        const text = pending + Buffer.from(chunk).toString("latin1")
        const scrubbed = scrub(text, Math.max(0, text.length - hold))
        pending = scrubbed.rest
        return Buffer.from(scrubbed.out, "latin1")
      },
      end: () => {
        const scrubbed = scrub(pending, pending.length)
        pending = ""
        return Buffer.from(scrubbed.out, "latin1")
      },
    }
  }

  return {
    active: true,
    maxNeedleLength,
    text,
    window,
    value: <T>(input: T): T => walk(input, new WeakSet()) as T,
    stream,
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

  add(Buffer.from(raw, "utf8").toString("base64"))
  add(Buffer.from(raw, "utf8").toString("base64url"))
  // Common `echo "$KEY" | base64` form appends a trailing newline before encoding.
  add(Buffer.from(`${raw}\n`, "utf8").toString("base64"))

  const jsonEscaped = JSON.stringify(raw).slice(1, -1)
  if (jsonEscaped !== raw) add(jsonEscaped)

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
