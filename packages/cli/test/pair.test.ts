import { describe, expect, test } from "bun:test"
import { EOL } from "node:os"
import { renderUnicodeCompact } from "@opencode/util/qr"
import { formatPairOutput, isFourWordCode, remoteWarning } from "../src/commands/handlers/pair"

describe("isFourWordCode", () => {
  test("recognizes four lowercase hyphen-joined words", () => {
    expect(isFourWordCode("violin-garden-tiger-lamp")).toBe(true)
    expect(isFourWordCode("a-b-c-d")).toBe(true)
  })

  test("rejects legacy codes and malformed inputs", () => {
    expect(isFourWordCode("PAIRCODE42")).toBe(false)
    expect(isFourWordCode("XK7Q2M")).toBe(false)
    expect(isFourWordCode("Violin-garden-tiger-lamp")).toBe(false)
    expect(isFourWordCode("one-two-three")).toBe(false)
    expect(isFourWordCode("one-two-three-four-five")).toBe(false)
    expect(isFourWordCode("one-two-three-4")).toBe(false)
    expect(isFourWordCode("one--three-four")).toBe(false)
  })
})

describe("formatPairOutput", () => {
  test("legacy code omits QR on loopback-only URLs and does not print words line", () => {
    const out = formatPairOutput({
      urls: ["http://127.0.0.1:4096", "http://[::1]:4096/"],
      code: "PAIRCODE42",
      expiresIn: 600,
    })
    expect(out).toBe(
      [
        "",
        "  Open a link to connect. Links work once and expire in 10 minutes.",
        "",
        "  http://127.0.0.1:4096/auth/connect/PAIRCODE42",
        "  http://[::1]:4096/auth/connect/PAIRCODE42",
        "",
      ].join(EOL) + EOL,
    )
  })

  test("four-word code on loopback-only server shows links, QR with loopback URLs, and four words below QR", () => {
    const code = "violin-garden-tiger-lamp"
    const urls = ["http://127.0.0.1:4096", "http://[::1]:4096"]
    const out = formatPairOutput({ urls, code, expiresIn: 300 })
    const expectedQr = renderUnicodeCompact(JSON.stringify({ code, urls }), { border: 2 })
      .split("\n")
      .map((line) => "  " + line)
      .join(EOL)

    expect(out).toBe(
      [
        "",
        "  Open a link to connect. Links work once and expire in 5 minutes.",
        "",
        `  http://127.0.0.1:4096/auth/connect/${code}`,
        `  http://[::1]:4096/auth/connect/${code}`,
        "",
        expectedQr,
        "",
        `  ${code}`,
        "",
      ].join(EOL) + EOL,
    )
  })

  test("four-word code with reachable LAN URLs puts only non-loopback URLs in QR and prints four words below QR", () => {
    const code = "violin-garden-tiger-lamp"
    const urls = ["http://127.0.0.1:4096", "http://192.168.1.20:4096", "https://example.com"]
    const out = formatPairOutput({ urls, code, expiresIn: 300 })
    const expectedQr = renderUnicodeCompact(
      JSON.stringify({ code, urls: ["http://192.168.1.20:4096", "https://example.com"] }),
      { border: 2 },
    )
      .split("\n")
      .map((line) => "  " + line)
      .join(EOL)

    expect(out).toContain(`  http://127.0.0.1:4096/auth/connect/${code}`)
    expect(out).toContain(`  http://192.168.1.20:4096/auth/connect/${code}`)
    expect(out).toContain(`  https://example.com/auth/connect/${code}`)
    expect(out).toContain(expectedQr)
    expect(out.endsWith(`${EOL}${EOL}  ${code}${EOL}${EOL}`)).toBe(true)
  })

  test("four-word code with no URLs still prints placeholder and four words", () => {
    const code = "violin-garden-tiger-lamp"
    const out = formatPairOutput({ urls: [], code, expiresIn: 300 })
    expect(out).toBe(
      [
        "",
        "  Open a link to connect. Links work once and expire in 5 minutes.",
        "",
        "  (no server URLs)",
        "",
        `  ${code}`,
        "",
      ].join(EOL) + EOL,
    )
  })

  test("remoteWarning mentions paired devices and server password", () => {
    expect(remoteWarning).toContain("paired devices and your server password")
    expect(remoteWarning).not.toContain("requires your server password.")
  })
})
