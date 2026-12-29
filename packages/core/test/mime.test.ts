import { describe, expect, test } from "bun:test"
import { Mime } from "@opencode/core/mime"

const ftyp = (hex: string) => Uint8Array.from(Buffer.from(hex, "hex"))

describe("Mime.detect", () => {
  test.each([
    [Uint8Array.of(65), "text/plain"],
    [Uint8Array.of(0xff), "application/octet-stream"],
    [Uint8Array.of(0xe2, 0x82), "text/plain"], // A sample may end inside a UTF-8 character.
    [Uint8Array.of(0xff, 0xfe, 0x61, 0x00), "application/octet-stream"], // A UTF-16LE byte order mark is not MPEG audio.
  ] as const)("leaves samples without media headers to the text fallback: %j", (bytes, mime) => {
    expect(Mime.detectMedia(bytes)).toBeUndefined()
    expect(Mime.detect(bytes)).toBe(mime)
  })

  test("keeps ordinary text starting with BM as text", () => {
    for (const text of ["BM", "BMW service schedule\n"]) expect(Mime.detect(Buffer.from(text))).toBe("text/plain")
  })

  test("keeps plain source starting with `let ftype` as text", () => {
    // `let ` is four ASCII bytes, so `ftyp` in `let ftype` lands where an ISO-BMFF box type would.
    for (const text of ["let ftype = 1\n", 'let ftype = "text/plain"\n', 'let ftype = "text/plain"']) {
      expect(Mime.detectMedia(Buffer.from(text))).toBeUndefined()
      expect(Mime.detect(Buffer.from(text))).toBe("text/plain")
    }
  })

  test("detects Windows and OS/2 bitmaps from a prefix", () => {
    // 1x1, 24-bit bitmaps with a four-byte padded pixel row.
    const windows = "424d3a000000000000003600000028000000010000000100000001001800" + "00".repeat(28)
    const os2 = "424d1e000000000000001a0000000c000000010001000100180000000000"
    for (const hex of [windows, os2]) {
      const bytes = Buffer.from(hex, "hex")
      expect(Mime.detect(bytes)).toBe("image/bmp")
      expect(Mime.detect(bytes.subarray(0, 18))).toBe("image/bmp")
    }
  })

  test("finds a PDF header within the first kilobyte", () => {
    const pdf = (prefix: string) =>
      Buffer.concat([
        Buffer.from(prefix),
        Buffer.from("%PDF-1.7\n%"),
        Buffer.from([0xe2, 0xe3, 0xcf, 0xd3]),
        Buffer.from("\n"),
      ])
    expect(Mime.detect(pdf(""))).toBe("application/pdf")
    expect(Mime.detect(pdf("\r\n"))).toBe("application/pdf")
    expect(Mime.detect(pdf("x".repeat(1000)))).toBe("application/pdf")
    expect(Mime.detect(pdf("x".repeat(2000)))).toBe("application/octet-stream")
    expect(Mime.detect(pdf("\uFEFF"))).toBe("application/pdf")
  })

  test("leaves containers with a PDF member to the binary fallback", () => {
    const pdf = Buffer.concat([Buffer.from("%PDF-1.7\n%"), Buffer.from([0xe2, 0xe3, 0xcf, 0xd3]), Buffer.from("\n")])
    const tar = Buffer.alloc(512)
    tar.write("doc.pdf")
    tar.write("0000644\0", 100)
    tar.write("ustar\0", 257)
    const zip = Buffer.concat([
      Buffer.from("504b03040a0000000000" + "00".repeat(16) + "07000000", "hex"),
      Buffer.from("doc.pdf"),
    ])
    for (const bytes of [tar, zip]) expect(Mime.detect(Buffer.concat([bytes, pdf]))).toBe("application/octet-stream")
  })

  test("keeps text mentioning a PDF header as text", () => {
    for (const text of ["Every PDF starts with %PDF-1.7 on its first line.\n", "header:\n%PDF-2.0\n"])
      expect(Mime.detect(Buffer.from(text))).toBe("text/plain")
    for (const text of [
      "Café notes: %PDF-1.4 header\n",
      "Notes: %PDF-1.4 header, café\n",
      "header:\n%PDF-1.4\nrésumé\n",
    ])
      expect(Mime.detectMedia(Buffer.from(text, "latin1"))).toBeUndefined()
  })

  test.each([
    ["ID3\x04\0\0\0\0\0\0", "audio/mpeg"],
    ["\xff\xfb\x90\x64", "audio/mpeg"],
    ["RIFF\0\0\0\0WAVEfmt ", "audio/wav"],
    ["\x1a\x45\xdf\xa3\x9f\x42\x86\x81\x01\x42\x82\x84webm", "video/webm"],
    ["\x1a\x45\xdf\xa3\xa3\x42\x86\x81\x01\x42\x82\x88matroska", "video/x-matroska"],
    ["OggS\0\x02", "audio/ogg"],
    ["fLaC\0\0\0\x22", "audio/flac"],
    ["\xff\xf1\x50\x80", "audio/aac"],
    ["FORM\0\0\0\0AIFFCOMM", "audio/aiff"],
  ] as const)("detects audio and video containers: %j", (header, mime) => {
    expect(Mime.detect(Buffer.from(header, "latin1"))).toBe(mime)
  })

  test("tells ISO-BMFF brands apart", () => {
    expect(Mime.detect(ftyp("000000206674797061766966000000004d695072617669666d6961666d696631"))).toBe("image/avif")
    expect(Mime.detect(ftyp("000000186674797061766973000000006d73663161766973"))).toBe("image/avif")
    expect(Mime.detect(ftyp("00000018667479706d69663100000000617669666d69663100000000"))).toBe("image/avif")
    expect(Mime.detect(ftyp("000000246674797068656963000000006d6966314d6950726d6961664d694842"))).toBe("image/heic")
    expect(Mime.detect(ftyp("00000018667479706d69663100000000686569636d69663100000000"))).toBe("image/heic")
    expect(Mime.detect(ftyp("000000206674797069736f6d0000020069736f6d69736f32617663316d703431"))).toBe("video/mp4")
    expect(Mime.detect(ftyp("00000014667479707174202000000200717420200000000877696465"))).toBe("video/quicktime")
    expect(Mime.detect(ftyp("0000001c667479704d344120000002004d34412069736f6d69736f3200000008"))).toBe("audio/mp4")
  })
})
