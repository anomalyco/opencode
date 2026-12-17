export * as Mime from "./mime.js"

import path from "path"
import { extension } from "mime-types"
import { Media } from "@opencode/ai/effect"

export function detect(bytes: Uint8Array) {
  return detectMedia(bytes) ?? (isText(bytes) ? "text/plain" : "application/octet-stream")
}

export function detectMedia(bytes: Uint8Array) {
  if (startsWith(bytes, [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])) return "image/png"
  if (startsWith(bytes, [0xff, 0xd8, 0xff])) return "image/jpeg"
  const signature = ascii(bytes, 0, 6)
  if (signature === "GIF87a" || signature === "GIF89a") return "image/gif"
  if (bytes.length >= 18 && startsWith(bytes, [0x42, 0x4d])) {
    const header = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength)
    const pixels = header.getUint32(10, true)
    const dib = header.getUint32(14, true)
    // Pixels follow the 14-byte file header and a Windows or OS/2 DIB header, possibly beyond this sample.
    if ([12, 16, 40, 52, 56, 64, 108, 124].includes(dib) && pixels >= 14 + dib) return "image/bmp"
  }
  if (startsWith(bytes, [0x25, 0x50, 0x44, 0x46, 0x2d])) return "application/pdf"
  if (startsWith(bytes, [0x52, 0x49, 0x46, 0x46]) && startsWith(bytes.subarray(8), [0x57, 0x45, 0x42, 0x50]))
    return "image/webp"
  // Audio, video and ISO-BMFF images share the model layer's sniffer so attachments, reads and stored blobs agree.
  const container = Media.detectMediaType(bytes)
  if (container && (/^(audio|video)\//.test(container) || container === "image/avif" || container === "image/heic"))
    return container
  const pdf = ascii(bytes, 0, 1024).search(/%PDF-\d\.\d\s*%[\x80-\xff]{4}/)
  if (pdf > 0 && isText(bytes.subarray(0, pdf)) && !isText(bytes)) return "application/pdf"
  return undefined
}

/** The bare type, lowercased and without parameters: `Application/PDF; name=a.pdf` is `application/pdf`. */
export const essence = (mime: string) => mime.split(";", 1)[0].trim().toLowerCase()

// Only lowercase `;base64` data URIs are emitted internally and accepted as inline tool files.
const DATA_BASE64_URI = /^data:[^,]*;base64,(.*)$/s

/** Returns the base64 payload of a `data:...;base64,...` URI, or undefined for any other URI. */
export const dataUriBase64 = (uri: string) => DATA_BASE64_URI.exec(uri)?.[1]

const BASE64_PATTERN = /^[A-Za-z0-9+/]*={0,2}$/
const validBase64 = (value: string) =>
  value.length > 0 &&
  value.length % 4 !== 1 &&
  BASE64_PATTERN.test(value) &&
  (!value.endsWith("=") || value.length % 4 === 0)

/** Validates non-empty standard base64 (ignoring ASCII whitespace) without copying clean inputs. */
export function isValidBase64(value: string) {
  if (value.length === 0) return false
  if (!/\s/.test(value)) return validBase64(value)
  return validBase64(value.replace(/\s+/g, ""))
}

/** Sniffs media magic bytes from the leading 48 decoded bytes of a base64 string. */
export function detectMediaFromBase64(value: string) {
  const sample = /\s/.test(value.slice(0, 96)) ? value.slice(0, 256).replace(/\s+/g, "") : value
  const head = sample.slice(0, 64)
  if (head.length < 4) return undefined
  return detectMedia(Buffer.from(head.slice(0, head.length - (head.length % 4)), "base64"))
}

// Audio and video formats Gemini, the main model family that accepts them, documents. Other containers stay binary files,
// since a stored attachment the provider rejects would fail every later request.
export const audioVideo = new Set([
  "audio/wav",
  "audio/mpeg",
  "audio/aiff",
  "audio/aac",
  "audio/ogg",
  "audio/flac",
  "audio/mp4",
  "video/mp4",
  "video/mpeg",
  "video/quicktime",
  "video/x-msvideo",
  "video/x-flv",
  "video/webm",
  "video/x-ms-wmv",
  "video/3gpp",
])

/** Image and document formats accepted inline by read, MCP tools, and model requests. */
export const media = new Set(["image/png", "image/jpeg", "image/gif", "image/webp", "application/pdf"])

/** Media types models accept inline and that are governed by media/image size limits. */
export const isInlineMedia = (mime: string) => {
  const bare = essence(mime)
  return media.has(bare) || audioVideo.has(bare)
}

/** Leading-dot extension from a safe filename suffix, falling back to `mime-types` for `mime`. */
export function fileExtension(mime: string, name?: string) {
  const fromName = name ? path.extname(name) : ""
  if (/^\.[A-Za-z0-9]{1,8}$/.test(fromName)) return fromName
  const fromMime = extension(essence(mime))
  return fromMime ? `.${fromMime}` : ""
}

export const isTextual = (mime: string) =>
  !mime ||
  mime.startsWith("text/") ||
  mime === "application/json" ||
  mime.endsWith("+json") ||
  mime === "application/xml" ||
  mime.endsWith("+xml") ||
  mime === "application/javascript" ||
  mime === "application/x-javascript"

function ascii(bytes: Uint8Array, start: number, end: number) {
  return String.fromCharCode(...bytes.subarray(start, end))
}

function startsWith(bytes: Uint8Array, prefix: number[]) {
  return prefix.every((value, index) => bytes[index] === value)
}

function isText(bytes: Uint8Array) {
  if (bytes.length === 0) return true
  if (bytes.includes(0)) return false
  try {
    new TextDecoder("utf-8", { fatal: true }).decode(bytes, { stream: true })
  } catch {
    return false
  }
  const controls = bytes.reduce((count, byte) => count + Number(byte < 9 || (byte > 13 && byte < 32)), 0)
  return controls / bytes.length <= 0.3
}
