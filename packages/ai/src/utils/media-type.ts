const ascii = (bytes: Uint8Array, start: number, end: number) => String.fromCharCode(...bytes.subarray(start, end))

const startsWith = (bytes: Uint8Array, prefix: ReadonlyArray<number>) =>
  bytes.length >= prefix.length && prefix.every((value, index) => bytes[index] === value)

// Callers sniff short prefixes (48–64 bytes), so cap `ftyp` size instead of requiring the full box to be present.
// 1024 bytes allows 252 compatible brands, forces two leading NUL bytes (rejecting plain text), and bounds scans.
const MAX_FTYP_BOX_SIZE = 1024

const isMp4Brand = (brand: string) =>
  brand.startsWith("mp4") || /^iso[m2-9]$/.test(brand) || ["avc1", "M4V ", "dash", "f4v "].includes(brand)

/**
 * Sniff a media type from leading magic bytes. Covers the containers media routes commonly return; anything else is
 * `undefined` so callers can fall back to a provider-declared type or `application/octet-stream`.
 */
export const detectMediaType = (bytes: Uint8Array): string | undefined => {
  if (startsWith(bytes, [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])) return "image/png"
  if (startsWith(bytes, [0xff, 0xd8, 0xff])) return "image/jpeg"
  const gif = ascii(bytes, 0, 6)
  if (gif === "GIF87a" || gif === "GIF89a") return "image/gif"
  if (bytes.length >= 12 && ascii(bytes, 0, 4) === "RIFF") {
    const riffType = ascii(bytes, 8, 12)
    if (riffType === "WEBP") return "image/webp"
    if (riffType === "WAVE") return "audio/wav"
    if (riffType === "AVI ") return "video/x-msvideo"
  }
  if (bytes.length >= 12 && ascii(bytes, 0, 4) === "FORM" && ["AIFF", "AIFC"].includes(ascii(bytes, 8, 12)))
    return "audio/aiff"
  if (startsWith(bytes, [0x25, 0x50, 0x44, 0x46, 0x2d])) return "application/pdf"
  if (bytes.length >= 12 && ascii(bytes, 4, 8) === "ftyp") {
    const boxSize = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength).getUint32(0)
    if (boxSize >= 12 && boxSize % 4 === 0 && boxSize <= MAX_FTYP_BOX_SIZE) {
      // AVIF, HEIC, QuickTime and M4A share MP4's container; the major brand tells them apart, and generic HEIF brands
      // list `avif`/`avis` among the compatible brands that follow the minor version.
      const brand = ascii(bytes, 8, 12)
      const boxEnd = Math.min(boxSize, bytes.length)
      const compatible = Array.from({ length: Math.max(0, Math.floor((boxEnd - 16) / 4)) }, (_, index) =>
        ascii(bytes, 16 + index * 4, 20 + index * 4),
      )
      const generic = brand === "mif1" || brand === "msf1"
      if (
        brand === "avif" ||
        brand === "avis" ||
        (generic && (compatible.includes("avif") || compatible.includes("avis")))
      )
        return "image/avif"
      if (generic || ["heic", "heix", "hevc", "hevx"].includes(brand)) return "image/heic"
      if (brand === "qt  ") return "video/quicktime"
      if (brand === "M4A ") return "audio/mp4"
      if (isMp4Brand(brand) || compatible.some(isMp4Brand)) return "video/mp4"
    }
  }
  // EBML header; its DocType element (ID 0x4282) names WebM or Matroska within the first few dozen bytes.
  if (startsWith(bytes, [0x1a, 0x45, 0xdf, 0xa3]))
    return ascii(bytes, 4, 64).includes("\x42\x82\x88matroska") ? "video/x-matroska" : "video/webm"
  // ID3v2 tag: "ID3" and a major version of 2 to 4.
  if (startsWith(bytes, [0x49, 0x44, 0x33]) && bytes[3] >= 2 && bytes[3] <= 4) return "audio/mpeg"
  if (bytes.length >= 3 && bytes[0] === 0xff) {
    // AAC ADTS: a 12-bit sync and layer bits `00`.
    if ((bytes[1] & 0xf6) === 0xf0) return "audio/aac"
    // MPEG audio Layer II or III frame: an 11-bit sync, a defined version and a valid bitrate and sample rate. Layer I is
    // left out because its header matches a UTF-16LE byte order mark.
    const layer = (bytes[1] >> 1) & 0x03
    if (
      (bytes[1] & 0xe0) === 0xe0 &&
      ((bytes[1] >> 3) & 0x03) !== 1 &&
      (layer === 1 || layer === 2) &&
      bytes[2] >> 4 !== 0x0f &&
      ((bytes[2] >> 2) & 0x03) !== 0x03
    )
      return "audio/mpeg"
  }
  // An Ogg page; a Theora identification header in the first packet marks video.
  if (startsWith(bytes, [0x4f, 0x67, 0x67, 0x53, 0x00]))
    return ascii(bytes, 28, 35) === "\x80theora" ? "video/ogg" : "audio/ogg"
  // FLAC stream marker followed by the mandatory 34-byte STREAMINFO metadata block header (RFC 9639 §8.1).
  if (
    bytes.length >= 8 &&
    startsWith(bytes, [0x66, 0x4c, 0x61, 0x43]) &&
    (bytes[4] & 0x7f) === 0 &&
    bytes[5] === 0x00 &&
    bytes[6] === 0x00 &&
    bytes[7] === 0x22
  )
    return "audio/flac"
  return undefined
}

const EXTENSIONS: Readonly<Record<string, string>> = {
  png: "image/png",
  jpg: "image/jpeg",
  jpeg: "image/jpeg",
  gif: "image/gif",
  webp: "image/webp",
  avif: "image/avif",
  heic: "image/heic",
  heif: "image/heif",
  pdf: "application/pdf",
  mp4: "video/mp4",
  mov: "video/quicktime",
  webm: "video/webm",
  mkv: "video/x-matroska",
  avi: "video/x-msvideo",
  mp3: "audio/mpeg",
  m4a: "audio/mp4",
  wav: "audio/wav",
  ogg: "audio/ogg",
  flac: "audio/flac",
  aac: "audio/aac",
  aif: "audio/aiff",
  aiff: "audio/aiff",
  txt: "text/plain",
  md: "text/markdown",
  csv: "text/csv",
}

const extensionMediaType = (path: string): string | undefined => {
  const name = path.slice(Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\")) + 1)
  const dot = name.lastIndexOf(".")
  if (dot <= 0 || dot === name.length - 1) return undefined
  const ext = name.slice(dot + 1).toLowerCase()
  return Object.hasOwn(EXTENSIONS, ext) ? EXTENSIONS[ext] : undefined
}

/** Media type of a file's contents: sniffed magic bytes, then the path's extension. */
export const fileMediaType = (bytes: Uint8Array, path: string) => detectMediaType(bytes) ?? extensionMediaType(path)

const EXTENSION_ALIASES: Readonly<Record<string, string>> = {
  "audio/mp3": "mp3",
  "audio/m4a": "m4a",
  "audio/x-m4a": "m4a",
  "audio/webm": "webm",
  "audio/wave": "wav",
  "audio/x-wav": "wav",
  "audio/x-flac": "flac",
}

/** Lowercase bare MIME essence with any `; ...` parameters stripped. */
export const mimeEssence = (mediaType: string): string => mediaType.split(";", 1)[0].trim().toLowerCase()

export const mediaTypeExtension = (mediaType: string): string | undefined => {
  const type = mimeEssence(mediaType)
  if (Object.hasOwn(EXTENSION_ALIASES, type)) return EXTENSION_ALIASES[type]
  return Object.entries(EXTENSIONS).find(([, known]) => known === type)?.[0]
}
