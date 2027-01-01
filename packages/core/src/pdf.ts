export * as Pdf from "./pdf.js"

import { createCipheriv, createHash } from "node:crypto"

// The standard security handler pads every password to 32 bytes with this string, so it also stands for an empty one.
const PADDING = Buffer.from("28bf4e5e4e758a4164004e56fffa01082e2e00b6d0683e802f0ca9fe6453697a", "hex")
// PDF readers look for %PDF- and %%EOF within 1024 bytes of the start and end (ISO 32000-1 / PDF Reference H.3.4.18).
const BOUNDARY_BYTES = 1024

/**
 * Whether the bytes are missing a `%PDF-` header or a trailing `%%EOF` marker, such as a download cut off
 * mid-transfer. Providers reject incomplete PDFs on every subsequent turn.
 */
export function isTruncated(bytes: Uint8Array) {
  const buffer = Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength)
  const head = buffer.subarray(0, BOUNDARY_BYTES)
  const tail = buffer.subarray(Math.max(0, buffer.byteLength - BOUNDARY_BYTES))
  return !head.includes("%PDF-") || !tail.includes("%%EOF")
}

/**
 * Whether the PDF can only be opened with a password. Permissions-only encryption (an empty open password) opens
 * without one, and providers read it, so only the open password counts. A PDF this cannot parse is assumed to open.
 */
export function needsPassword(bytes: Uint8Array) {
  const buffer = Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength)
  if (buffer.indexOf("/Encrypt") === -1) return false
  const text = buffer.toString("latin1")
  const encrypt = encryptDictionary(text)
  if (!encrypt) return false
  // Public-key handlers open only with the recipient's certificate.
  const filter = encrypt.get("Filter")
  if (typeof filter === "string" && filter !== "/Standard") return true
  const revision = encrypt.get("R")
  const owner = encrypt.get("O")
  const user = encrypt.get("U")
  if (typeof revision !== "number" || !Buffer.isBuffer(owner) || !Buffer.isBuffer(user)) return false
  if (revision >= 5) return !hardened(user.subarray(32, 40), revision).equals(user.subarray(0, 32))
  const id = lastValue(text, "ID", (value) => Array.isArray(value) && Buffer.isBuffer(value[0]))
  const first = Array.isArray(id) && Buffer.isBuffer(id[0]) ? id[0] : Buffer.alloc(0)
  const version = encrypt.get("V")
  const length = encrypt.get("Length")
  const key = fileKey({
    owner,
    permissions: encrypt.get("P"),
    id: first,
    revision,
    length: version === 4 ? 16 : revision === 2 || typeof length !== "number" ? 5 : length / 8,
    metadata: encrypt.get("EncryptMetadata") !== false,
  })
  if (revision === 2) return !rc4(key, PADDING).equals(user.subarray(0, 32))
  const check = Array.from({ length: 20 }, (_, round) => round).reduce(
    (data, round) =>
      rc4(
        key.map((byte) => byte ^ round),
        data,
      ),
    createHash("md5").update(PADDING).update(first).digest(),
  )
  return !check.equals(user.subarray(0, 16))
}

/** Algorithm 2 of ISO 32000-1, for the empty password. */
function fileKey(input: {
  owner: Buffer
  permissions: Value
  id: Buffer
  revision: number
  length: number
  metadata: boolean
}) {
  const permissions = Buffer.alloc(4)
  permissions.writeInt32LE(typeof input.permissions === "number" ? input.permissions | 0 : 0)
  const hash = createHash("md5")
    .update(PADDING)
    .update(input.owner.subarray(0, 32))
    .update(permissions)
    .update(input.id)
  if (input.revision >= 4 && !input.metadata) hash.update(Buffer.from([0xff, 0xff, 0xff, 0xff]))
  const key = hash.digest().subarray(0, input.length)
  if (input.revision < 3) return key
  return Array.from({ length: 50 }).reduce<Buffer>(
    (previous) => createHash("md5").update(previous).digest().subarray(0, input.length),
    key,
  )
}

/** The AES-256 password hash for the empty password: plain SHA-256 at revision 5, algorithm 2.B of ISO 32000-2 at 6. */
function hardened(salt: Buffer, revision: number) {
  let key = createHash("sha256").update(salt).digest()
  if (revision === 5) return key
  let last = 0
  for (let round = 0; round < 64 || last > round - 32; round++) {
    const cipher = createCipheriv("aes-128-cbc", key.subarray(0, 16), key.subarray(16, 32)).setAutoPadding(false)
    const encrypted = Buffer.concat([
      cipher.update(Buffer.concat(Array.from({ length: 64 }, () => key))),
      cipher.final(),
    ])
    const sum = encrypted.subarray(0, 16).reduce((total, byte) => total + byte, 0)
    key = createHash(["sha256", "sha384", "sha512"][sum % 3]!)
      .update(encrypted)
      .digest()
    last = encrypted[encrypted.length - 1]!
  }
  return key.subarray(0, 32)
}

function rc4(key: Uint8Array, data: Uint8Array) {
  const state = Uint8Array.from({ length: 256 }, (_, index) => index)
  for (let i = 0, j = 0; i < 256; i++) {
    j = (j + state[i]! + key[i % key.length]!) & 255
    ;[state[i], state[j]] = [state[j]!, state[i]!]
  }
  const out = Buffer.alloc(data.length)
  for (let index = 0, i = 0, j = 0; index < data.length; index++) {
    i = (i + 1) & 255
    j = (j + state[i]!) & 255
    ;[state[i], state[j]] = [state[j]!, state[i]!]
    out[index] = data[index]! ^ state[(state[i]! + state[j]!) & 255]!
  }
  return out
}

// The newest trailer's /Encrypt entry, either the dictionary itself or a reference to its object. The encryption
// dictionary is never in an object stream, so the object is found as plain text.
function encryptDictionary(text: string) {
  const value = lastValue(text, "Encrypt")
  if (value instanceof Map) return value
  if (typeof value !== "object" || !("ref" in value)) return
  const object = Array.from(
    text.matchAll(new RegExp(`(?<![0-9])${value.ref}\\s+${value.generation}\\s+obj(?![A-Za-z0-9])`, "g")),
  ).at(-1)
  if (!object) return
  const dictionary = parse(text, object.index + object[0].length)?.value
  return dictionary instanceof Map ? dictionary : undefined
}

function lastValue(text: string, key: string, accept?: (value: Value) => boolean) {
  for (const match of Array.from(text.matchAll(new RegExp(`/${key}(?![A-Za-z0-9#])`, "g"))).reverse()) {
    const value = parse(text, match.index + match[0].length)?.value
    if (!accept || accept(value)) return value
  }
}

type Value =
  | string
  | number
  | boolean
  | Buffer
  | Map<string, Value>
  | Array<Value>
  | { ref: number; generation: number }
  | undefined

const WHITESPACE = /[\0\t\n\f\r ]/

// Dictionaries and arrays parse recursively, so untrusted nesting deeper than this parses as unknown instead of
// overflowing the stack. Encryption dictionaries and /ID arrays nest only a few levels.
const MAX_DEPTH = 64

/** Reads the PDF object at `start`; names keep their slash, and anything unknown parses as `undefined`. */
function parse(text: string, start: number, depth = 0): { value: Value; end: number } | undefined {
  if (depth > MAX_DEPTH) return
  const index = skip(text, start)
  const char = text[index]
  if (char === undefined) return
  if (text.startsWith("<<", index)) {
    const map = new Map<string, Value>()
    let at = skip(text, index + 2)
    while (at < text.length && !text.startsWith(">>", at)) {
      const key = parse(text, at, depth + 1)
      if (typeof key?.value !== "string" || !key.value.startsWith("/")) return
      const value = parse(text, key.end, depth + 1)
      if (!value) return
      map.set(key.value.slice(1), value.value)
      at = skip(text, value.end)
    }
    return { value: map, end: at + 2 }
  }
  if (char === "<") {
    const end = text.indexOf(">", index)
    if (end === -1) return
    const hex = text.slice(index + 1, end).replace(/[^0-9a-fA-F]/g, "")
    return { value: Buffer.from(hex.length % 2 ? hex + "0" : hex, "hex"), end: end + 1 }
  }
  if (char === "(") return literal(text, index)
  if (char === "[") {
    const items: Array<Value> = []
    let at = skip(text, index + 1)
    while (at < text.length && text[at] !== "]") {
      const item = parse(text, at, depth + 1)
      if (!item) return
      items.push(item.value)
      at = skip(text, item.end)
    }
    return { value: items, end: at + 1 }
  }
  const token = /^\/?[^\0\t\n\f\r ()<>[\]{}/%]*/.exec(text.slice(index, index + 256))![0]
  const end = index + token.length
  if (token.startsWith("/")) return { value: token, end }
  if (token === "true" || token === "false") return { value: token === "true", end }
  if (!/^[+-]?(\d+\.?\d*|\.\d+)$/.test(token)) return token.length === 0 ? undefined : { value: undefined, end }
  const reference = /^\s+(\d+)\s+R(?![^\0\t\n\f\r ()<>[\]{}/%])/.exec(text.slice(end, end + 32))
  if (reference && /^\d+$/.test(token))
    return { value: { ref: Number(token), generation: Number(reference[1]) }, end: end + reference[0].length }
  return { value: Number(token), end }
}

function literal(text: string, start: number) {
  const bytes: Array<number> = []
  let depth = 1
  for (let at = start + 1; at < text.length; at++) {
    const char = text[at]!
    if (char === ")" && --depth === 0) return { value: Buffer.from(bytes), end: at + 1 }
    if (char === "(") depth++
    if (char !== "\\") {
      bytes.push(char.charCodeAt(0))
      continue
    }
    const next = text[++at]
    if (next === undefined) return
    const octal = /^[0-7]{1,3}/.exec(text.slice(at, at + 3))
    if (octal) {
      bytes.push(parseInt(octal[0], 8) & 255)
      at += octal[0].length - 1
      continue
    }
    if (next === "\r" && text[at + 1] === "\n") at++
    if (next === "\r" || next === "\n") continue
    const escaped = { n: 10, r: 13, t: 9, b: 8, f: 12 }[next]
    bytes.push(escaped ?? next.charCodeAt(0))
  }
}

function skip(text: string, start: number) {
  let at = start
  while (at < text.length) {
    if (WHITESPACE.test(text[at]!)) {
      at++
      continue
    }
    if (text[at] !== "%") return at
    while (at < text.length && text[at] !== "\n" && text[at] !== "\r") at++
  }
  return at
}
