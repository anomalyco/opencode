export * as MediaProbe from "./media-probe.js"

/**
 * Reads the size and duration of a media file from its header, with no native decoder: only `Uint8Array` and
 * `DataView`, so the server, the desktop, and a Worker all get the same answer. Callers pass the first
 * `PROBE_HEAD_BYTES` and, when `needsTail` says so, the last `PROBE_TAIL_BYTES` of the file.
 */

export const PROBE_HEAD_BYTES = 64 * 1024
export const PROBE_TAIL_BYTES = 64 * 1024

export interface MediaMetadata {
  readonly width?: number
  readonly height?: number
  readonly durationMs?: number
}

export interface ProbeOptions {
  readonly mime?: string
  readonly tail?: Uint8Array
  readonly totalBytes?: number
}

const IMAGE_BRANDS = new Set(["avif", "avis", "heic", "heix", "hevc", "hevx", "mif1", "msf1"])
const ISO_MIMES = new Set(["video/quicktime", "video/mp4", "audio/mp4", "video/x-m4v"])
const ISO_LEAD_BOXES = new Set(["wide", "mdat", "free", "skip"])
const SOF_MARKERS = new Set([0xc0, 0xc1, 0xc2, 0xc3, 0xc5, 0xc6, 0xc7, 0xc9, 0xca, 0xcb, 0xcd, 0xce, 0xcf])
const DIMENSION_MAX = 1_000_000
const DURATION_MAX = 10_000_000_000

const MPEG1_BITRATES: Record<number, number[]> = {
  3: [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448],
  2: [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384],
  1: [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320],
}
const MPEG2_BITRATES: Record<number, number[]> = {
  3: [0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256],
  2: [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
  1: [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
}
const SAMPLE_RATES: Record<number, number[]> = {
  3: [44100, 48000, 32000],
  2: [22050, 24000, 16000],
  0: [11025, 12000, 8000],
}

/** Whether a caller must also pass the file's tail for `probe` to find the duration. */
export function needsTail(head: Uint8Array, mime?: string): boolean {
  const bytes = headWindow(head)
  if (matches(bytes, 0, "OggS")) return !hasOggEndPage(bytes)
  if (!isoLead(bytes, mime)) return false
  if (mime?.startsWith("image/")) return false
  if (isoBrands(bytes).some((brand) => IMAGE_BRANDS.has(brand))) return false
  return !isoBoxes(bytes).some((box) => box.type === "moov")
}

/** The size and duration the header and optional tail carry, or nothing for bytes this prober does not know. */
export function probe(head: Uint8Array, options?: ProbeOptions): MediaMetadata | undefined {
  if (head.byteLength < 2) return undefined
  // A header is untrusted input: a malformed length must read as "unknown", never as an exception.
  try {
    const tail =
      options?.tail ??
      (head.byteLength > PROBE_HEAD_BYTES
        ? head.subarray(Math.max(PROBE_HEAD_BYTES, head.byteLength - PROBE_TAIL_BYTES))
        : undefined)
    return detect(headWindow(head), { mime: options?.mime, tail, totalBytes: options?.totalBytes ?? head.byteLength })
  } catch {
    return undefined
  }
}

// A caller sometimes passes a whole file: never scan more than one probe window of it.
function headWindow(head: Uint8Array) {
  return head.byteLength > PROBE_HEAD_BYTES ? head.subarray(0, PROBE_HEAD_BYTES) : head
}

// QuickTime files commonly open with `wide` or `mdat` and carry no `ftyp`, which the MIME type is the only clue for.
function isoLead(bytes: Uint8Array, mime?: string) {
  const type = ascii(bytes, 4, 4)
  if (type === "ftyp" || type === "moov") return true
  return ISO_MIMES.has(mime ?? "") && ISO_LEAD_BOXES.has(type)
}

function detect(bytes: Uint8Array, options?: ProbeOptions): MediaMetadata | undefined {
  if (matches(bytes, 0, "\x89PNG\r\n\x1a\n")) return png(bytes)
  if (u8(bytes, 0) === 0xff && u8(bytes, 1) === 0xd8) return jpeg(bytes)
  if (matches(bytes, 0, "GIF87a") || matches(bytes, 0, "GIF89a")) return gif(bytes)
  if (matches(bytes, 0, "RIFF") && matches(bytes, 8, "WEBP")) return webp(bytes)
  if (matches(bytes, 0, "BM")) return bmp(bytes)
  if (isoLead(bytes, options?.mime)) return iso(bytes, options)
  if (u8(bytes, 0) === 0x1a && u8(bytes, 1) === 0x45 && u8(bytes, 2) === 0xdf && u8(bytes, 3) === 0xa3)
    return webm(bytes)
  if (matches(bytes, 0, "RIFF") && matches(bytes, 8, "WAVE")) return wav(bytes)
  if (matches(bytes, 0, "fLaC")) return flac(bytes)
  if (matches(bytes, 0, "OggS")) return ogg(bytes, options)
  if (matches(bytes, 0, "ID3") || (u8(bytes, 0) === 0xff && ((u8(bytes, 1) ?? 0) & 0xe0) === 0xe0))
    return mp3(bytes, options)
  return undefined
}

function png(bytes: Uint8Array) {
  if (!matches(bytes, 12, "IHDR")) return undefined
  return metadata(u32be(bytes, 16), u32be(bytes, 20))
}

function jpeg(bytes: Uint8Array) {
  const segments = jpegSegments(bytes)
  const orientation = segments
    .filter((segment) => segment.marker === 0xe1 && matches(bytes, segment.start, "Exif\0\0"))
    .map((segment) => exifOrientation(bytes.subarray(segment.start + 6, segment.end)))
    .find((value) => value !== undefined)
  const frame = segments
    .filter((segment) => SOF_MARKERS.has(segment.marker))
    .map((segment) => ({ width: u16be(bytes, segment.start + 3), height: u16be(bytes, segment.start + 1) }))
    .find((size) => size.width !== undefined && size.height !== undefined)
  if (!frame) return undefined
  // Orientations 5-8 turn the stored frame a quarter turn, so the shown size is the stored size transposed.
  const swap = orientation === 5 || orientation === 6 || orientation === 7 || orientation === 8
  return swap ? metadata(frame.height, frame.width) : metadata(frame.width, frame.height)
}

function jpegSegments(bytes: Uint8Array) {
  const found: { marker: number; start: number; end: number }[] = []
  let at = 2
  while (at + 1 < bytes.byteLength) {
    if (bytes[at] !== 0xff) {
      at += 1
      continue
    }
    const marker = bytes[at + 1]!
    if (marker === 0xff) {
      at += 1
      continue
    }
    // Standalone markers: TEM, RSTn, and SOI.
    if (marker === 0x01 || (marker >= 0xd0 && marker <= 0xd8)) {
      at += 2
      continue
    }
    // End of image, or the entropy-coded scan: every frame header has been read by now.
    if (marker === 0xd9 || marker === 0xda) break
    const size = u16be(bytes, at + 2)
    if (size === undefined || size < 2) break
    const end = at + 2 + size
    if (end > bytes.byteLength) break
    found.push({ marker, start: at + 4, end })
    at = end
  }
  return found
}

function exifOrientation(tiff: Uint8Array) {
  const order = ascii(tiff, 0, 2)
  if (order !== "II" && order !== "MM") return undefined
  const little = order === "II"
  const read16 = (at: number) => (little ? u16le(tiff, at) : u16be(tiff, at))
  const read32 = (at: number) => (little ? u32le(tiff, at) : u32be(tiff, at))
  if (read16(2) !== 42) return undefined
  const ifd = read32(4)
  if (ifd === undefined) return undefined
  const count = read16(ifd)
  if (count === undefined || count < 1 || count > 1024) return undefined
  const orientation = Array.from({ length: count }, (_, index) => ifd + 2 + index * 12)
    .filter((entry) => read16(entry) === 0x0112)
    .map((entry) => read16(entry + 8))
    .find((value) => value !== undefined)
  if (orientation === undefined) return undefined
  return orientation >= 1 && orientation <= 8 ? orientation : undefined
}

function gif(bytes: Uint8Array) {
  return metadata(u16le(bytes, 6), u16le(bytes, 8))
}

function webp(bytes: Uint8Array) {
  const chunk = ascii(bytes, 12, 4)
  if (chunk === "VP8 ") {
    if (bytes[23] !== 0x9d || bytes[24] !== 0x01 || bytes[25] !== 0x2a) return undefined
    const width = u16le(bytes, 26)
    const height = u16le(bytes, 28)
    if (width === undefined || height === undefined) return undefined
    return metadata(width & 0x3fff, height & 0x3fff)
  }
  if (chunk === "VP8L") {
    if (bytes[20] !== 0x2f) return undefined
    const bits = u32le(bytes, 21)
    if (bits === undefined) return undefined
    return metadata((bits & 0x3fff) + 1, ((bits >>> 14) & 0x3fff) + 1)
  }
  if (chunk === "VP8X") {
    const width = u24le(bytes, 24)
    const height = u24le(bytes, 27)
    if (width === undefined || height === undefined) return undefined
    return metadata(width + 1, height + 1)
  }
  return undefined
}

function bmp(bytes: Uint8Array) {
  const header = u32le(bytes, 14)
  if (header === undefined) return undefined
  if (header === 12) return metadata(u16le(bytes, 18), u16le(bytes, 20))
  if (header < 40) return undefined
  const height = i32le(bytes, 22)
  return metadata(i32le(bytes, 18), height === undefined ? undefined : Math.abs(height))
}

function iso(bytes: Uint8Array, options?: ProbeOptions) {
  if (isoBrands(bytes).some((brand) => IMAGE_BRANDS.has(brand))) return heif(bytes)
  const tail = options?.tail
  const candidates = [
    ...findIsoBoxes(bytes, "moov", false).map((box) => ({ bytes, box })),
    ...(tail ? findIsoBoxes(tail, "moov", true).map((box) => ({ bytes: tail, box })) : []),
  ]
  return candidates.map((candidate) => movie(candidate.bytes, candidate.box)).find((value) => value !== undefined)
}

function isoBrands(bytes: Uint8Array) {
  const ftyp = isoBoxes(bytes).find((box) => box.type === "ftyp")
  if (!ftyp) return []
  const count = Math.max(0, Math.floor((ftyp.end - ftyp.content - 8) / 4))
  const compatible = Array.from({ length: count }, (_, index) => ascii(bytes, ftyp.content + 8 + index * 4, 4))
  return [ascii(bytes, ftyp.content, 4), ...compatible]
}

function heif(bytes: Uint8Array) {
  const meta = findIsoBoxes(bytes, "meta", false).find((box) => box.end - box.content > 4)
  if (!meta) return undefined
  const iprp = isoBoxes(bytes, meta.content + 4, meta.end).find((box) => box.type === "iprp")
  if (!iprp) return undefined
  const ipco = isoBoxes(bytes, iprp.content, iprp.end).find((box) => box.type === "ipco")
  if (!ipco) return undefined
  const properties = isoBoxes(bytes, ipco.content, ipco.end)
  const ispe = properties.find((box) => box.type === "ispe")
  if (!ispe || ispe.content + 12 > ispe.end) return undefined
  const rotation = properties.find((box) => box.type === "irot")
  const angle = rotation ? (u8(bytes, rotation.content + 4) ?? 0) & 3 : 0
  const width = u32be(bytes, ispe.content + 4)
  const height = u32be(bytes, ispe.content + 8)
  // A quarter or three-quarter turn: irot stores the angle counter-clockwise in units of 90 degrees.
  const swap = angle === 1 || angle === 3
  return swap ? metadata(height, width) : metadata(width, height)
}

function movie(bytes: Uint8Array, moov: IsoBox) {
  const children = isoBoxes(bytes, moov.content, moov.end)
  const mvhd = children.find((box) => box.type === "mvhd")
  const duration = mvhd ? movieDuration(bytes, mvhd) : undefined
  const size = children
    .filter((box) => box.type === "trak")
    .flatMap((box) => isoBoxes(bytes, box.content, box.end))
    .filter((box) => box.type === "tkhd")
    .map((box) => trackSize(bytes, box))
    .find((value) => value !== undefined)
  return metadata(size?.width, size?.height, duration)
}

function movieDuration(bytes: Uint8Array, mvhd: IsoBox) {
  const version = u8(bytes, mvhd.content)
  if (version === 1) {
    const timescale = u32be(bytes, mvhd.content + 20)
    const duration = u64be(bytes, mvhd.content + 24)
    return durationMs(duration, timescale)
  }
  return durationMs(u32be(bytes, mvhd.content + 16), u32be(bytes, mvhd.content + 12))
}

function durationMs(duration?: number, timescale?: number) {
  if (duration === undefined || timescale === undefined) return undefined
  if (!Number.isFinite(duration) || duration <= 0 || duration >= 0xffffffff) return undefined
  if (!Number.isFinite(timescale) || timescale <= 0) return undefined
  return Math.round((duration / timescale) * 1000)
}

function trackSize(bytes: Uint8Array, tkhd: IsoBox) {
  const version = u8(bytes, tkhd.content)
  const widthAt = version === 1 ? tkhd.content + 88 : tkhd.content + 76
  const heightAt = version === 1 ? tkhd.content + 92 : tkhd.content + 80
  const matrixAt = version === 1 ? tkhd.content + 52 : tkhd.content + 40
  const rawWidth = u32be(bytes, widthAt)
  const rawHeight = u32be(bytes, heightAt)
  const a = i32be(bytes, matrixAt)
  const b = i32be(bytes, matrixAt + 4)
  const c = i32be(bytes, matrixAt + 12)
  const d = i32be(bytes, matrixAt + 16)
  if (rawWidth === undefined || rawHeight === undefined) return undefined
  const width = Math.round(rawWidth / 65536)
  const height = Math.round(rawHeight / 65536)
  // A 90 or 270 degree display matrix has no scale on x or y, only the shear terms.
  if (a === 0 && d === 0 && b !== 0 && c !== 0) return { width: height, height: width }
  return width > 0 && height > 0 ? { width, height } : undefined
}

interface IsoBox {
  readonly type: string
  readonly start: number
  readonly content: number
  readonly end: number
}

function isoBoxes(bytes: Uint8Array, start = 0, end = bytes.byteLength): IsoBox[] {
  const found: IsoBox[] = []
  let at = start
  while (at + 8 <= end) {
    const box = isoBoxAt(bytes, at, end)
    if (!box) break
    found.push(box)
    if (box.end <= at) break
    at = box.end
  }
  return found
}

function isoBoxAt(bytes: Uint8Array, start: number, end: number): IsoBox | undefined {
  if (start < 0 || start + 8 > end) return undefined
  const size = u32be(bytes, start)
  if (size === undefined) return undefined
  const type = ascii(bytes, start + 4, 4)
  if (size === 0) return { type, start, content: start + 8, end }
  if (size === 1) {
    const large = u64be(bytes, start + 8)
    if (large === undefined || large < 16 || start + large > end) return undefined
    return { type, start, content: start + 16, end: start + large }
  }
  if (size < 8 || start + size > end) return undefined
  return { type, start, content: start + 8, end: start + size }
}

// A tail often begins in the middle of `mdat`, so an aligned walk alone misses `moov`: 4CC scanning with a valid
// preceding size catches it. Only a tail may be scanned, because a head starts at file offset 0 where the aligned walk
// already sees every top-level box, and only a candidate that runs to the end of the file counts, so a `moov` that is
// really `mdat` payload can never shadow the trailing one.
function findIsoBoxes(bytes: Uint8Array, type: string, allowScan: boolean) {
  const found = isoBoxes(bytes).filter((box) => box.type === type)
  if (!allowScan) return found
  const starts = new Set(found.map((box) => box.start))
  for (let at = 4; at + 4 <= bytes.byteLength; at += 1) {
    if (!matches(bytes, at, type) || starts.has(at - 4)) continue
    const box = isoBoxAt(bytes, at - 4, bytes.byteLength)
    if (box?.type !== type || !runsToEnd(bytes, box.end)) continue
    found.push(box)
    starts.add(box.start)
  }
  return found
}

// Whether `mdat` payload from `start` on is really a chain of whole top-level boxes ending exactly at the buffer end.
function runsToEnd(bytes: Uint8Array, start: number) {
  let at = start
  while (at < bytes.byteLength) {
    const box = isoBoxAt(bytes, at, bytes.byteLength)
    if (!box || box.end <= at) return false
    at = box.end
  }
  return at === bytes.byteLength
}

function webm(bytes: Uint8Array) {
  const range = segmentRange(bytes)
  if (!range) return undefined
  const children = ebmlElements(bytes, range.start, range.end)
  const info = children.find((element) => element.id === 0x1549a966)
  const tracks = children.find((element) => element.id === 0x1654ae6b)
  const scale = (info && ebmlTimestampScale(bytes, info)) ?? 1_000_000
  const duration = info ? ebmlDuration(bytes, info, scale) : undefined
  const size = tracks ? ebmlTrackSize(bytes, tracks) : undefined
  return metadata(size?.width, size?.height, duration)
}

function segmentRange(bytes: Uint8Array) {
  const segment = ebmlElements(bytes, 0, bytes.byteLength).find((element) => element.id === 0x18538067)
  if (segment) return { start: segment.content, end: segment.end }
  for (let at = 0; at + 4 <= bytes.byteLength; at += 1) {
    if (!matches(bytes, at, "\x18\x53\x80\x67")) continue
    const size = ebmlVint(bytes, at + 4, false)
    if (!size) continue
    const start = at + 4 + size.length
    const end = size.value === ebmlUnknownSize(size.length) ? bytes.byteLength : start + size.value
    if (end > bytes.byteLength || end <= start) continue
    return { start, end }
  }
  return undefined
}

function ebmlTimestampScale(bytes: Uint8Array, info: EbmlElement) {
  const element = ebmlElements(bytes, info.content, info.end).find((child) => child.id === 0x2ad7b1)
  return element ? ebmlUint(bytes, element) : undefined
}

function ebmlDuration(bytes: Uint8Array, info: EbmlElement, scale: number) {
  const element = ebmlElements(bytes, info.content, info.end).find((child) => child.id === 0x4489)
  if (!element) return undefined
  const length = element.end - element.content
  if (length !== 4 && length !== 8) return undefined
  const duration = length === 8 ? float64be(bytes, element.content) : float32be(bytes, element.content)
  if (duration === undefined) return undefined
  return Math.round((duration * scale) / 1_000_000)
}

function ebmlTrackSize(bytes: Uint8Array, tracks: EbmlElement) {
  return ebmlElements(bytes, tracks.content, tracks.end)
    .filter((entry) => entry.id === 0xae)
    .flatMap((entry) => ebmlElements(bytes, entry.content, entry.end))
    .filter((element) => element.id === 0xe0)
    .map((video) => {
      const properties = ebmlElements(bytes, video.content, video.end)
      const width = properties.find((property) => property.id === 0xb0)
      const height = properties.find((property) => property.id === 0xba)
      if (!width || !height) return undefined
      const w = ebmlUint(bytes, width)
      const h = ebmlUint(bytes, height)
      return w !== undefined && h !== undefined ? { width: w, height: h } : undefined
    })
    .find((value) => value !== undefined)
}

function ebmlUint(bytes: Uint8Array, element: EbmlElement) {
  return uint(bytes, element.content, Math.min(element.end - element.content, 8))
}

interface EbmlElement {
  readonly id: number
  readonly start: number
  readonly content: number
  readonly end: number
}

function ebmlElements(bytes: Uint8Array, start: number, end: number): EbmlElement[] {
  const found: EbmlElement[] = []
  let at = start
  while (at + 2 <= end) {
    const id = ebmlVint(bytes, at, true)
    if (!id) break
    const size = ebmlVint(bytes, at + id.length, false)
    if (!size) break
    const content = at + id.length + size.length
    const boxEnd = size.value === ebmlUnknownSize(size.length) ? end : content + size.value
    if (content > end || boxEnd > end || boxEnd <= at) break
    found.push({ id: id.value, start: at, content, end: boxEnd })
    at = boxEnd
  }
  return found
}

function ebmlVint(bytes: Uint8Array, at: number, keepMarker: boolean) {
  const first = u8(bytes, at)
  if (first === undefined || first === 0) return undefined
  let length = 1
  let mask = 0x80
  while (length <= 8 && (first & mask) === 0) {
    mask >>= 1
    length += 1
  }
  if (length > 8 || at + length > bytes.byteLength) return undefined
  let value = keepMarker ? first : first & (mask - 1)
  for (let index = 1; index < length; index += 1) value = value * 256 + bytes[at + index]!
  return { value, length }
}

function ebmlUnknownSize(length: number) {
  return 2 ** (7 * length) - 1
}

function wav(bytes: Uint8Array) {
  const chunks = riffChunks(bytes, 12)
  const fmt = chunks.find((chunk) => chunk.type === "fmt ")
  const data = chunks.find((chunk) => chunk.type === "data")
  if (!fmt || !data) return undefined
  // A streaming writer leaves the length unset, so the data size says nothing about the duration.
  if (data.size === 0xffffffff || data.size === 0) return undefined
  const byteRate = u32le(bytes, fmt.start + 8)
  const sampleRate = u32le(bytes, fmt.start + 4)
  const channels = u16le(bytes, fmt.start + 2)
  const bits = u16le(bytes, fmt.start + 14)
  const computed = sampleRate && channels && bits ? (sampleRate * channels * bits) / 8 : undefined
  const rate = byteRate || computed
  if (!rate) return undefined
  return metadata(undefined, undefined, (data.size / rate) * 1000)
}

function riffChunks(bytes: Uint8Array, start: number) {
  const found: { type: string; start: number; size: number }[] = []
  let at = start
  while (at + 8 <= bytes.byteLength) {
    const size = u32le(bytes, at + 4)
    if (size === undefined) break
    found.push({ type: ascii(bytes, at, 4), start: at + 8, size })
    at = at + 8 + size + (size & 1)
  }
  return found
}

function flac(bytes: Uint8Array) {
  let at = 4
  while (at + 4 <= bytes.byteLength) {
    const header = bytes[at]!
    const type = header & 0x7f
    const length = u24be(bytes, at + 1)
    if (length === undefined) return undefined
    const start = at + 4
    if (type === 0) return streamInfo(bytes, start, length)
    if ((header & 0x80) !== 0) return undefined
    at = start + length
  }
  return undefined
}

function streamInfo(bytes: Uint8Array, start: number, length: number) {
  if (length < 34 || start + 34 > bytes.byteLength) return undefined
  const high = u32be(bytes, start + 10)
  const low = u32be(bytes, start + 14)
  if (high === undefined || low === undefined) return undefined
  const sampleRate = high >>> 12
  const totalSamples = (high & 0xf) * 4294967296 + low
  if (sampleRate === 0 || totalSamples === 0) return undefined
  return metadata(undefined, undefined, (totalSamples / sampleRate) * 1000)
}

function mp3(bytes: Uint8Array, options?: ProbeOptions) {
  const frame = findMp3Frame(bytes, id3Offset(bytes))
  if (!frame) return undefined
  const frames = mp3VbrFrames(bytes, frame)
  if (frames !== undefined) return metadata(undefined, undefined, (frames * frame.samples * 1000) / frame.sampleRate)
  const total = positive(options?.totalBytes, Number.MAX_SAFE_INTEGER) ?? bytes.byteLength
  if (total <= frame.start) return undefined
  // Without a VBR header the bit rate is taken as constant, so a second frame must begin where the first one ends;
  // otherwise the sync pattern came from another format's payload.
  const frameLength = Math.floor((frame.samples * frame.bitrate * 1000) / (frame.sampleRate * 8))
  if (
    frameLength > 0 &&
    frame.start + frameLength + 4 <= bytes.byteLength &&
    !mp3Header(bytes, frame.start + frameLength)
  )
    return undefined
  return metadata(undefined, undefined, ((total - frame.start) * 8) / frame.bitrate)
}

function id3Offset(bytes: Uint8Array) {
  if (!matches(bytes, 0, "ID3")) return 0
  const size = syncsafe(bytes, 6)
  if (size === undefined) return 0
  const footer = ((u8(bytes, 5) ?? 0) & 0x10) === 0 ? 0 : 10
  return 10 + size + footer
}

function syncsafe(bytes: Uint8Array, at: number) {
  const a = u8(bytes, at)
  const b = u8(bytes, at + 1)
  const c = u8(bytes, at + 2)
  const d = u8(bytes, at + 3)
  if (a === undefined || b === undefined || c === undefined || d === undefined) return undefined
  return ((a & 0x7f) << 21) | ((b & 0x7f) << 14) | ((c & 0x7f) << 7) | (d & 0x7f)
}

function findMp3Frame(bytes: Uint8Array, start: number) {
  for (let at = Math.max(0, start); at + 4 <= bytes.byteLength; at += 1) {
    const frame = mp3Header(bytes, at)
    if (frame) return frame
  }
  return undefined
}

function mp3Header(bytes: Uint8Array, at: number) {
  if (u8(bytes, at) !== 0xff) return undefined
  const b1 = u8(bytes, at + 1)
  const b2 = u8(bytes, at + 2)
  const b3 = u8(bytes, at + 3)
  if (b1 === undefined || b2 === undefined || b3 === undefined) return undefined
  if ((b1 & 0xe0) !== 0xe0) return undefined
  const version = (b1 >> 3) & 3
  const layer = (b1 >> 1) & 3
  if (version === 1 || layer === 0) return undefined
  const bitrateIndex = (b2 >> 4) & 0xf
  const sampleRateIndex = (b2 >> 2) & 3
  if (bitrateIndex === 0 || bitrateIndex === 0xf || sampleRateIndex === 3) return undefined
  const bitrate = (version === 3 ? MPEG1_BITRATES : MPEG2_BITRATES)[layer]?.[bitrateIndex]
  const sampleRate = SAMPLE_RATES[version]?.[sampleRateIndex]
  if (bitrate === undefined || sampleRate === undefined) return undefined
  const samples = layer === 3 ? 384 : layer === 2 ? 1152 : version === 3 ? 1152 : 576
  return {
    start: at,
    bitrate,
    sampleRate,
    samples,
    mono: ((b3 >> 6) & 3) === 3,
    version,
    layer,
    crc: (b1 & 1) === 0,
  }
}

function mp3VbrFrames(bytes: Uint8Array, frame: ReturnType<typeof mp3Header>) {
  if (!frame || frame.layer !== 1) return undefined
  const side = frame.version === 3 ? (frame.mono ? 17 : 32) : frame.mono ? 9 : 17
  const xing = frame.start + 4 + (frame.crc ? 2 : 0) + side
  if (matches(bytes, xing, "Xing") || matches(bytes, xing, "Info")) {
    const flags = u32be(bytes, xing + 4)
    if (flags === undefined || (flags & 1) === 0) return undefined
    return u32be(bytes, xing + 8)
  }
  const vbri = frame.start + 4 + (frame.crc ? 2 : 0) + 32
  if (!matches(bytes, vbri, "VBRI")) return undefined
  return u32be(bytes, vbri + 14)
}

function ogg(bytes: Uint8Array, options?: ProbeOptions) {
  const payload = oggPayload(bytes, 0)
  if (!payload) return undefined
  const opus = matches(payload, 0, "OpusHead")
  const vorbis = u8(payload, 0) === 1 && matches(payload, 1, "vorbis")
  const rate = opus ? 48000 : vorbis ? u32le(payload, 12) : undefined
  if (rate === undefined || rate === 0) return undefined
  const preSkip = opus ? (u16le(payload, 10) ?? 0) : 0
  const tail = options?.tail
  const granule = lastGranule(tail) ?? lastGranule(bytes)
  if (granule === undefined || granule <= preSkip) return undefined
  return metadata(undefined, undefined, ((granule - preSkip) / rate) * 1000)
}

function oggPayload(bytes: Uint8Array, at: number) {
  if (!matches(bytes, at, "OggS") || u8(bytes, at + 4) !== 0) return undefined
  const segments = u8(bytes, at + 26)
  if (segments === undefined) return undefined
  const header = at + 27 + segments
  if (header > bytes.byteLength) return undefined
  return bytes.subarray(header)
}

function lastGranule(bytes?: Uint8Array) {
  if (!bytes) return undefined
  for (let at = bytes.byteLength - 27; at >= 0; at -= 1) {
    if (!matches(bytes, at, "OggS") || u8(bytes, at + 4) !== 0) continue
    const segments = u8(bytes, at + 26)
    if (segments === undefined || at + 27 + segments > bytes.byteLength) continue
    const low = u32le(bytes, at + 6)
    const high = u32le(bytes, at + 10)
    if (low === undefined || high === undefined || high >= 0x80000000) continue
    const granule = high * 4294967296 + low
    if (granule > 0) return granule
  }
  return undefined
}

function hasOggEndPage(bytes: Uint8Array) {
  let at = 0
  while (matches(bytes, at, "OggS")) {
    const segments = u8(bytes, at + 26)
    if (segments === undefined) return false
    const header = at + 27 + segments
    if (header > bytes.byteLength) return false
    if (((u8(bytes, at + 5) ?? 0) & 0x04) !== 0) return true
    const payload = bytes.subarray(at + 27, header).reduce((size, value) => size + value, 0)
    at = header + payload
  }
  return false
}

function metadata(width?: number, height?: number, durationMs?: number): MediaMetadata | undefined {
  const w = positive(width, DIMENSION_MAX)
  const h = positive(height, DIMENSION_MAX)
  const ms = positive(durationMs === undefined ? undefined : Math.round(durationMs), DURATION_MAX)
  if (w === undefined || h === undefined) return ms === undefined ? undefined : { durationMs: ms }
  return ms === undefined ? { width: w, height: h } : { width: w, height: h, durationMs: ms }
}

function positive(value: number | undefined, max: number) {
  if (value === undefined || !Number.isFinite(value) || value <= 0 || value > max) return undefined
  return value
}

function ascii(bytes: Uint8Array, at: number, length: number) {
  if (at < 0 || at + length > bytes.byteLength) return ""
  let text = ""
  for (let index = 0; index < length; index += 1) text += String.fromCharCode(bytes[at + index]!)
  return text
}

function matches(bytes: Uint8Array, at: number, text: string) {
  if (at < 0 || at + text.length > bytes.byteLength) return false
  for (let index = 0; index < text.length; index += 1) if (bytes[at + index] !== text.charCodeAt(index)) return false
  return true
}

function u8(bytes: Uint8Array, at: number) {
  return at >= 0 && at < bytes.byteLength ? bytes[at] : undefined
}

function u16be(bytes: Uint8Array, at: number) {
  if (at < 0 || at + 2 > bytes.byteLength) return undefined
  return bytes[at]! * 256 + bytes[at + 1]!
}

function u16le(bytes: Uint8Array, at: number) {
  if (at < 0 || at + 2 > bytes.byteLength) return undefined
  return bytes[at]! + bytes[at + 1]! * 256
}

function u24be(bytes: Uint8Array, at: number) {
  if (at < 0 || at + 3 > bytes.byteLength) return undefined
  return bytes[at]! * 65536 + bytes[at + 1]! * 256 + bytes[at + 2]!
}

function u24le(bytes: Uint8Array, at: number) {
  if (at < 0 || at + 3 > bytes.byteLength) return undefined
  return bytes[at]! + bytes[at + 1]! * 256 + bytes[at + 2]! * 65536
}

function u32be(bytes: Uint8Array, at: number) {
  if (at < 0 || at + 4 > bytes.byteLength) return undefined
  return bytes[at]! * 16777216 + bytes[at + 1]! * 65536 + bytes[at + 2]! * 256 + bytes[at + 3]!
}

function u32le(bytes: Uint8Array, at: number) {
  if (at < 0 || at + 4 > bytes.byteLength) return undefined
  return bytes[at]! + bytes[at + 1]! * 256 + bytes[at + 2]! * 65536 + bytes[at + 3]! * 16777216
}

function i32be(bytes: Uint8Array, at: number) {
  const value = u32be(bytes, at)
  return value === undefined ? undefined : value >= 0x80000000 ? value - 0x100000000 : value
}

function i32le(bytes: Uint8Array, at: number) {
  const value = u32le(bytes, at)
  return value === undefined ? undefined : value >= 0x80000000 ? value - 0x100000000 : value
}

function u64be(bytes: Uint8Array, at: number) {
  const high = u32be(bytes, at)
  const low = u32be(bytes, at + 4)
  if (high === undefined || low === undefined) return undefined
  return high * 4294967296 + low
}

function uint(bytes: Uint8Array, at: number, length: number) {
  if (length < 1 || at < 0 || at + length > bytes.byteLength) return undefined
  return bytes.subarray(at, at + length).reduce((value, byte) => value * 256 + byte, 0)
}

function float32be(bytes: Uint8Array, at: number) {
  if (at < 0 || at + 4 > bytes.byteLength) return undefined
  return new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength).getFloat32(at, false)
}

function float64be(bytes: Uint8Array, at: number) {
  if (at < 0 || at + 8 > bytes.byteLength) return undefined
  return new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength).getFloat64(at, false)
}
