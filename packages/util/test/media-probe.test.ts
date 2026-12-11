import { describe, expect, test } from "bun:test"
import { PROBE_HEAD_BYTES, PROBE_TAIL_BYTES, needsTail, probe } from "../src/media-probe.js"

const raw = (...values: number[]) => new Uint8Array(values)

const ascii = (text: string) => new Uint8Array([...text].map((character) => character.charCodeAt(0)))

const concat = (...parts: Uint8Array[]) => {
  const result = new Uint8Array(parts.reduce((size, part) => size + part.byteLength, 0))
  let at = 0
  for (const part of parts) {
    result.set(part, at)
    at += part.byteLength
  }
  return result
}

const be16 = (value: number) => raw((value >>> 8) & 0xff, value & 0xff)
const le16 = (value: number) => raw(value & 0xff, (value >>> 8) & 0xff)
const be24 = (value: number) => raw((value >>> 16) & 0xff, (value >>> 8) & 0xff, value & 0xff)
const le24 = (value: number) => raw(value & 0xff, (value >>> 8) & 0xff, (value >>> 16) & 0xff)
const be32 = (value: number) => raw((value >>> 24) & 0xff, (value >>> 16) & 0xff, (value >>> 8) & 0xff, value & 0xff)
const le32 = (value: number) => raw(value & 0xff, (value >>> 8) & 0xff, (value >>> 16) & 0xff, (value >>> 24) & 0xff)
const be64 = (value: number) => concat(be32(Math.floor(value / 4294967296)), be32(value % 4294967296))
const le64 = (value: number) => concat(le32(value % 4294967296), le32(Math.floor(value / 4294967296)))

const float32be = (value: number) => {
  const buffer = new ArrayBuffer(4)
  new DataView(buffer).setFloat32(0, value, false)
  return new Uint8Array(buffer)
}

const float64be = (value: number) => {
  const buffer = new ArrayBuffer(8)
  new DataView(buffer).setFloat64(0, value, false)
  return new Uint8Array(buffer)
}

const box = (type: string, ...payload: Uint8Array[]) => {
  const content = concat(...payload)
  return concat(be32(content.byteLength + 8), ascii(type), content)
}

const png = (width: number, height: number) =>
  concat(
    raw(0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a),
    be32(13),
    ascii("IHDR"),
    be32(width),
    be32(height),
    raw(8, 2, 0, 0, 0),
  )

const jpegSegment = (marker: number, payload: Uint8Array) =>
  concat(raw(0xff, marker), be16(payload.byteLength + 2), payload)

const jpegSof = (marker: number, width: number, height: number) =>
  jpegSegment(marker, concat(raw(8), be16(height), be16(width), raw(3, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0)))

const jpegExif = (orientation: number, little: boolean) => {
  const tiff = little
    ? concat(
        ascii("II"),
        le16(42),
        le32(8),
        le16(1),
        le16(0x0112),
        le16(3),
        le32(1),
        le16(orientation),
        raw(0, 0),
        le32(0),
      )
    : concat(
        ascii("MM"),
        be16(42),
        be32(8),
        be16(1),
        be16(0x0112),
        be16(3),
        be32(1),
        be16(orientation),
        raw(0, 0),
        be32(0),
      )
  return jpegSegment(0xe1, concat(ascii("Exif\0\0"), tiff))
}

const jpeg = (...parts: Uint8Array[]) => concat(raw(0xff, 0xd8), ...parts, raw(0xff, 0xd9))

const gif = (signature: string, width: number, height: number) =>
  concat(ascii(signature), le16(width), le16(height), raw(0, 0, 0))

const webp = (chunk: string, payload: Uint8Array) => {
  const padding = payload.byteLength % 2 === 1 ? raw(0) : new Uint8Array()
  return concat(
    ascii("RIFF"),
    le32(4 + 8 + payload.byteLength + padding.byteLength),
    ascii("WEBP"),
    ascii(chunk),
    le32(payload.byteLength),
    payload,
    padding,
  )
}

const webpVp8 = (width: number, height: number) =>
  webp("VP8 ", concat(raw(0, 0, 0), raw(0x9d, 0x01, 0x2a), le16(width), le16(height), new Uint8Array(4)))

const webpVp8l = (width: number, height: number) =>
  webp("VP8L", concat(raw(0x2f), le32((width - 1) | ((height - 1) << 14))))

const webpVp8x = (width: number, height: number) =>
  webp("VP8X", concat(raw(0, 0, 0, 0), le24(width - 1), le24(height - 1)))

const bmpInfo = (width: number, height: number) =>
  concat(
    ascii("BM"),
    le32(54),
    raw(0, 0, 0, 0),
    le32(54),
    le32(40),
    le32(width),
    le32(height),
    le16(1),
    le16(24),
    le32(0),
    le32(0),
  )

const bmpCore = (width: number, height: number) =>
  concat(ascii("BM"), le32(26), raw(0, 0, 0, 0), le32(26), le32(12), le16(width), le16(height), le16(1), le16(24))

const ispe = (width: number, height: number) => box("ispe", raw(0, 0, 0, 0), be32(width), be32(height))
const irot = (angle: number) => box("irot", raw(0, 0, 0, 0), raw(angle))

const heif = (brand: string, ...properties: Uint8Array[]) =>
  concat(
    box("ftyp", ascii(brand), be32(0), ascii("mif1")),
    box("meta", raw(0, 0, 0, 0), box("iprp", box("ipco", ...properties))),
  )

const ftyp = (brand: string, ...compatible: string[]) => box("ftyp", ascii(brand), be32(0), ...compatible.map(ascii))

const mvhd = (timescale: number, duration: number, version: number) =>
  version === 1
    ? box("mvhd", raw(1, 0, 0, 0), be64(0), be64(0), be32(timescale), be64(duration), new Uint8Array(80))
    : box("mvhd", raw(0, 0, 0, 0), be32(0), be32(0), be32(timescale), be32(duration), new Uint8Array(80))

const identity = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x40000000]
const rotated = [0, 0x10000, 0, -0x10000, 0, 0, 0, 0, 0x40000000]

const tkhd = (width: number, height: number, matrix: number[]) =>
  box(
    "tkhd",
    raw(0, 0, 0, 7),
    be32(0),
    be32(0),
    be32(1),
    be32(0),
    be32(0),
    be32(0),
    be32(0),
    be16(0),
    be16(0),
    be16(0),
    be16(0),
    ...matrix.map(be32),
    be32(width * 65536),
    be32(height * 65536),
  )

const mp4 = (...boxes: Uint8Array[]) => concat(ftyp("isom", "isom"), ...boxes)

const vint = (value: number) => {
  const length = value < 0x7f ? 1 : value < 0x3fff ? 2 : value < 0x1fffff ? 3 : value < 0x0fffffff ? 4 : 5
  const buffer = new Uint8Array(length)
  let remaining = value
  for (let index = length - 1; index >= 0; index -= 1) {
    buffer[index] = remaining & 0xff
    remaining = Math.floor(remaining / 256)
  }
  buffer[0] |= 0x80 >> (length - 1)
  return buffer
}

const element = (id: number[], payload: Uint8Array) => concat(raw(...id), vint(payload.byteLength), payload)

const uintBytes = (value: number) => {
  const digits: number[] = []
  let remaining = value
  while (remaining > 0) {
    digits.unshift(remaining & 0xff)
    remaining = Math.floor(remaining / 256)
  }
  return raw(...(digits.length > 0 ? digits : [0]))
}

const ebmlHeader = element([0x1a, 0x45, 0xdf, 0xa3], new Uint8Array())

const webmInfo = (scale: number, duration: Uint8Array) =>
  element(
    [0x15, 0x49, 0xa9, 0x66],
    concat(element([0x2a, 0xd7, 0xb1], uintBytes(scale)), element([0x44, 0x89], duration)),
  )

const webmTracks = (width: number, height: number) =>
  element(
    [0x16, 0x54, 0xae, 0x6b],
    element([0xae], element([0xe0], concat(element([0xb0], uintBytes(width)), element([0xba], uintBytes(height))))),
  )

const webm = (info: Uint8Array, tracks?: Uint8Array) =>
  concat(ebmlHeader, element([0x18, 0x53, 0x80, 0x67], concat(info, tracks ?? new Uint8Array())))

const wav = (channels: number, sampleRate: number, bits: number, dataSize: number, byteRate?: number) =>
  concat(
    ascii("RIFF"),
    le32(36 + dataSize),
    ascii("WAVE"),
    ascii("fmt "),
    le32(16),
    le16(1),
    le16(channels),
    le32(sampleRate),
    le32(byteRate ?? (sampleRate * channels * bits) / 8),
    le16((channels * bits) / 8),
    le16(bits),
    ascii("data"),
    le32(dataSize),
  )

const flac = (sampleRate: number, totalSamples: number) => {
  const high = ((sampleRate << 12) | (1 << 9) | (15 << 4) | Math.floor(totalSamples / 4294967296)) >>> 0
  const stream = concat(
    be16(4096),
    be16(4096),
    new Uint8Array(6),
    be32(high),
    be32(totalSamples % 4294967296),
    new Uint8Array(16),
  )
  return concat(ascii("fLaC"), raw(0x80), be24(stream.byteLength), stream)
}

const mp3Header = (bitrateIndex: number, sampleRateIndex: number) =>
  raw(0xff, 0xfb, (bitrateIndex << 4) | (sampleRateIndex << 2), 0)

const id3 = (size: number) =>
  concat(
    ascii("ID3"),
    raw(4, 0, 0),
    raw((size >>> 21) & 0x7f, (size >>> 14) & 0x7f, (size >>> 7) & 0x7f, size & 0x7f),
    new Uint8Array(size),
  )

const mp3FrameWith = (marker: string, fields: Uint8Array, bitrateIndex = 9) => {
  const frame = new Uint8Array(36 + 4 + fields.byteLength)
  frame.set(mp3Header(bitrateIndex, 0), 0)
  frame.set(ascii(marker), 36)
  frame.set(fields, 40)
  return frame
}

const oggPage = (granule: number, headerType: number, payload: Uint8Array) =>
  concat(
    ascii("OggS"),
    raw(0, headerType),
    le64(granule),
    le32(1),
    le32(0),
    le32(0),
    raw(1, payload.byteLength),
    payload,
  )

const opusHead = (preSkip: number) => concat(ascii("OpusHead"), raw(1, 2), le16(preSkip), le32(48000), le16(0), raw(0))

const vorbisHead = (sampleRate: number) =>
  concat(raw(1), ascii("vorbis"), le32(0), raw(1), le32(sampleRate), le32(0), le32(128000), le32(0), raw(0xb8))

describe("constants", () => {
  test("probe windows are 64 KiB each", () => {
    expect(PROBE_HEAD_BYTES).toBe(65536)
    expect(PROBE_TAIL_BYTES).toBe(65536)
  })
})

describe("images", () => {
  test("PNG IHDR size", () => {
    expect(probe(png(800, 600))).toEqual({ width: 800, height: 600 })
  })

  test("JPEG baseline and progressive frame headers", () => {
    expect(probe(jpeg(jpegSof(0xc0, 1024, 768)))).toEqual({ width: 1024, height: 768 })
    expect(probe(jpeg(jpegSof(0xc2, 320, 240)))).toEqual({ width: 320, height: 240 })
  })

  test("JPEG EXIF orientation 1 keeps the stored size", () => {
    expect(probe(jpeg(jpegExif(1, true), jpegSof(0xc0, 400, 300)))).toEqual({ width: 400, height: 300 })
  })

  test("JPEG EXIF orientation 6 little-endian swaps the shown size", () => {
    expect(probe(jpeg(jpegExif(6, true), jpegSof(0xc0, 400, 300)))).toEqual({ width: 300, height: 400 })
  })

  test("JPEG EXIF orientation 8 big-endian swaps the shown size", () => {
    expect(probe(jpeg(jpegExif(8, false), jpegSof(0xc0, 400, 300)))).toEqual({ width: 300, height: 400 })
  })

  test("GIF87a and GIF89a logical screen size", () => {
    expect(probe(gif("GIF87a", 64, 32))).toEqual({ width: 64, height: 32 })
    expect(probe(gif("GIF89a", 1280, 720))).toEqual({ width: 1280, height: 720 })
  })

  test("WebP VP8, VP8L and VP8X canvases", () => {
    expect(probe(webpVp8(640, 480))).toEqual({ width: 640, height: 480 })
    expect(probe(webpVp8l(640, 480))).toEqual({ width: 640, height: 480 })
    expect(probe(webpVp8x(640, 480))).toEqual({ width: 640, height: 480 })
  })

  test("BMP info header with positive and negative height, and core header", () => {
    expect(probe(bmpInfo(640, 480))).toEqual({ width: 640, height: 480 })
    expect(probe(bmpInfo(640, -480))).toEqual({ width: 640, height: 480 })
    expect(probe(bmpCore(320, 200))).toEqual({ width: 320, height: 200 })
  })
})

describe("AVIF and HEIF", () => {
  test("AVIF ispe is the coded size", () => {
    expect(probe(heif("avif", ispe(640, 480)))).toEqual({ width: 640, height: 480 })
  })

  test("HEIF irot quarter turn swaps the shown size", () => {
    expect(probe(heif("heic", ispe(640, 480), irot(1)))).toEqual({ width: 480, height: 640 })
    expect(probe(heif("mif1", ispe(640, 480), irot(3)))).toEqual({ width: 480, height: 640 })
    expect(probe(heif("heic", ispe(640, 480), irot(0)))).toEqual({ width: 640, height: 480 })
  })
})

describe("MP4 and friends", () => {
  test("moov in the header, version 0 mvhd and tkhd", () => {
    const video = mp4(box("moov", mvhd(1000, 5000, 0), box("trak", tkhd(1920, 1080, identity))))
    expect(needsTail(video)).toBe(false)
    expect(probe(video)).toEqual({ width: 1920, height: 1080, durationMs: 5000 })
  })

  test("version 1 mvhd and tkhd", () => {
    const video = mp4(box("moov", mvhd(90000, 180000, 1), box("trak", tkhd(1280, 720, identity))))
    expect(probe(video)).toEqual({ width: 1280, height: 720, durationMs: 2000 })
  })

  test("a moov at the end of the file is found in the tail", () => {
    const head = concat(ftyp("isom", "isom"), be32(100000), ascii("mdat"), new Uint8Array(64))
    const tail = concat(
      raw(1, 2, 3, 5, 8, 13, 21),
      box("moov", mvhd(1000, 4000, 0), box("trak", tkhd(640, 480, identity))),
    )
    expect(needsTail(head)).toBe(true)
    expect(probe(head)).toBeUndefined()
    expect(probe(head, { tail })).toEqual({ width: 640, height: 480, durationMs: 4000 })
  })

  test("a rotated tkhd matrix swaps width and height", () => {
    const video = mp4(box("moov", mvhd(1000, 5000, 0), box("trak", tkhd(640, 480, rotated))))
    expect(probe(video)).toEqual({ width: 480, height: 640, durationMs: 5000 })
  })

  test("an audio-only M4A has a duration and no size", () => {
    const audio = concat(ftyp("M4A "), box("moov", mvhd(44100, 220500, 0)))
    expect(probe(audio)).toEqual({ durationMs: 5000 })
  })

  test("a fake moov inside mdat payload never shadows the trailing moov", () => {
    const filler = new Uint8Array(4096).fill(0xff)
    const fake = box("moov", mvhd(1000, 1000, 0), box("trak", tkhd(320, 240, identity)))
    const real = box("moov", mvhd(1000, 4000, 0), box("trak", tkhd(640, 480, identity)))
    const head = concat(ftyp("isom", "isom"), be32(1000000), ascii("mdat"), filler, fake, filler)
    const tail = concat(filler, fake, filler, real)
    expect(needsTail(head)).toBe(true)
    expect(probe(head)).toBeUndefined()
    expect(probe(head, { tail })).toEqual({ width: 640, height: 480, durationMs: 4000 })
  })

  test("a QuickTime MOV opening with a wide box probes with its MIME type", () => {
    const mov = concat(box("wide"), box("moov", mvhd(600, 3000, 0), box("trak", tkhd(1920, 1080, identity))))
    expect(probe(mov)).toBeUndefined()
    expect(probe(mov, { mime: "video/quicktime" })).toEqual({ width: 1920, height: 1080, durationMs: 5000 })
    expect(needsTail(mov, "video/quicktime")).toBe(false)
    const trailer = concat(box("wide"), be32(200000), ascii("mdat"), new Uint8Array(16))
    expect(needsTail(trailer, "video/quicktime")).toBe(true)
  })

  test("a moov at the start of the file is read directly", () => {
    expect(probe(box("moov", mvhd(1000, 3000, 0)))).toEqual({ durationMs: 3000 })
  })
})

describe("WebM and MKV", () => {
  test("EBML info and video track", () => {
    const clip = webm(webmInfo(1_000_000, float64be(2500)), webmTracks(1920, 1080))
    expect(probe(clip)).toEqual({ width: 1920, height: 1080, durationMs: 2500 })
  })

  test("float32 duration with a millisecond timestamp scale", () => {
    const clip = webm(webmInfo(1_000_000, float32be(2500)), webmTracks(640, 360))
    expect(probe(clip)).toEqual({ width: 640, height: 360, durationMs: 2500 })
  })

  test("timestamp scale defaults to one million", () => {
    const info = element([0x15, 0x49, 0xa9, 0x66], element([0x44, 0x89], float64be(4000)))
    expect(probe(webm(info, webmTracks(320, 240)))).toEqual({ width: 320, height: 240, durationMs: 4000 })
  })
})

describe("audio", () => {
  test("WAV duration from fmt byte rate and data size", () => {
    expect(probe(wav(1, 8000, 16, 32000))).toEqual({ durationMs: 2000 })
    expect(probe(wav(2, 44100, 16, 176400))).toEqual({ durationMs: 1000 })
  })

  test("a streaming WAV with an unset data size has no duration", () => {
    expect(probe(wav(2, 44100, 16, 0xffffffff))).toBeUndefined()
    expect(probe(wav(2, 44100, 16, 0))).toBeUndefined()
  })

  test("WAV falls back to sample rate, channels and bits", () => {
    expect(probe(wav(2, 44100, 16, 176400, 0))).toEqual({ durationMs: 1000 })
  })

  test("FLAC STREAMINFO sample rate and total samples", () => {
    expect(probe(flac(44100, 441000))).toEqual({ durationMs: 10000 })
    expect(probe(flac(48000, 96000))).toEqual({ durationMs: 2000 })
  })

  test("MP3 with an ID3v2 tag and a Xing VBR header", () => {
    expect(probe(concat(id3(64), mp3FrameWith("Xing", concat(be32(1), be32(100)))))).toEqual({ durationMs: 2612 })
  })

  test("MP3 with a VBRI header", () => {
    const fields = concat(be16(1), be16(0), be16(0), be32(0), be32(40))
    expect(probe(mp3FrameWith("VBRI", fields))).toEqual({ durationMs: 1045 })
  })

  test("MP3 without a VBR header uses totalBytes at the frame bit rate", () => {
    expect(probe(mp3Header(9, 0), { totalBytes: 16000 })).toEqual({ durationMs: 1000 })
  })
})

describe("Ogg", () => {
  test("Opus uses the pre-skip and the last page in the tail", () => {
    const head = oggPage(0, 0x02, opusHead(312))
    const tail = oggPage(312 + 96000, 0x04, raw(1, 2, 3))
    expect(needsTail(head)).toBe(true)
    expect(probe(head)).toBeUndefined()
    expect(probe(head, { tail })).toEqual({ durationMs: 2000 })
  })

  test("Opus does not ask for a tail once the stream end page is in the header", () => {
    const complete = concat(oggPage(0, 0x02, opusHead(0)), oggPage(48000, 0x04, raw(1, 2, 3)))
    expect(needsTail(complete)).toBe(false)
    expect(probe(complete)).toEqual({ durationMs: 1000 })
  })

  test("Vorbis reads its sample rate and final granule", () => {
    const head = oggPage(0, 0x02, vorbisHead(44100))
    const stream = concat(head, oggPage(220500, 0x04, raw(1, 2, 3)))
    expect(needsTail(stream)).toBe(false)
    expect(probe(stream)).toEqual({ durationMs: 5000 })
  })
})

describe("needsTail", () => {
  test("is false for formats whose metadata is in the header", () => {
    expect(needsTail(png(10, 10))).toBe(false)
    expect(needsTail(webpVp8(10, 10))).toBe(false)
    expect(needsTail(new Uint8Array())).toBe(false)
  })

  test("is false for an AVIF image", () => {
    expect(needsTail(heif("avif", ispe(10, 10)))).toBe(false)
  })
})

describe("safety", () => {
  test("returns nothing for empty and truncated headers", () => {
    expect(probe(new Uint8Array())).toBeUndefined()
    expect(probe(raw(0x89))).toBeUndefined()
    expect(
      probe(concat(raw(0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a), be32(13), ascii("IHDR"), be32(100))),
    ).toBeUndefined()
    expect(probe(raw(0xff, 0xd8, 0xff))).toBeUndefined()
    expect(probe(concat(raw(0x1a, 0x45, 0xdf, 0xa3), raw(0x18)))).toBeUndefined()
    expect(probe(box("moov", be32(1000000)))).toBeUndefined()
  })

  test("rejects impossible or corrupted values", () => {
    expect(probe(png(0, 0))).toBeUndefined()
    expect(probe(png(0xffffffff, 10))).toBeUndefined()
    expect(probe(concat(be32(3), ascii("ftyp"), ascii("isom")))).toBeUndefined()
    expect(
      probe(concat(ascii("RIFF"), le32(0xffffffff), ascii("WAVE"), ascii("fmt "), be32(0xffffffff))),
    ).toBeUndefined()
    expect(
      probe(
        concat(
          ascii("OggS"),
          raw(0),
          le64(5),
          raw(1, 0, 0, 0),
          raw(0, 0, 0, 0),
          raw(0, 0, 0, 0),
          raw(255),
          new Uint8Array(10),
        ),
      ),
    ).toBeUndefined()
    expect(probe(heif("avif", box("ispe", raw(0, 0, 0, 0), be32(10))))).toBeUndefined()
  })

  test("returns nothing for random bytes without throwing", () => {
    const random = new Uint8Array(4096)
    let state = 0x12345678
    for (let index = 0; index < random.byteLength; index += 1) {
      state = (state * 1664525 + 1013904223) >>> 0
      random[index] = state >>> 24
    }
    random[0] = 0
    expect(() => probe(random)).not.toThrow()
    expect(probe(random)).toBeUndefined()
    expect(() => needsTail(random)).not.toThrow()
  })

  test("never throws on truncated versions of every format", () => {
    const samples = [
      png(640, 480),
      jpeg(jpegExif(6, true), jpegSof(0xc0, 640, 480)),
      gif("GIF89a", 640, 480),
      webpVp8(640, 480),
      webpVp8l(640, 480),
      webpVp8x(640, 480),
      bmpInfo(640, 480),
      heif("avif", ispe(640, 480)),
      mp4(box("moov", mvhd(1000, 5000, 0), box("trak", tkhd(640, 480, identity)))),
      webm(webmInfo(1_000_000, float64be(2.5)), webmTracks(640, 480)),
      wav(1, 8000, 16, 32000),
      flac(44100, 441000),
      concat(id3(16), mp3FrameWith("Xing", concat(be32(1), be32(100)))),
      oggPage(0, 0x02, opusHead(312)),
    ]
    const lengths = [0, 1, 2, 3, 4, 7, 8, 11, 16, 27, 32, 64]
    for (const sample of samples) {
      for (const length of [...lengths, sample.byteLength - 1]) {
        expect(() => probe(sample.subarray(0, length))).not.toThrow()
        expect(() => probe(sample.subarray(0, length), { tail: sample })).not.toThrow()
        expect(() => needsTail(sample.subarray(0, length))).not.toThrow()
      }
    }
  })
})
