import { describe, expect, test } from "bun:test"
import { EOL } from "node:os"
import { renderUnicodeCompact } from "@opencode/util/qr"
import { formatPairOutput, remoteWarning } from "../src/commands/handlers/pair"

describe("formatPairOutput", () => {
  test("legacy code omits QR on loopback-only URLs and does not print code line (even for 22-char base64url)", () => {
    const code = "ABEiM0RVZneImaq7zN3u_w"
    const out = formatPairOutput({
      urls: ["http://127.0.0.1:4096", "http://[::1]:4096/"],
      code,
      expiresIn: 600,
    })
    expect(out).toBe(
      [
        "",
        "  Open a link to connect. Links work once and expire in 10 minutes.",
        "",
        `  http://127.0.0.1:4096/auth/connect/${code}`,
        `  http://[::1]:4096/auth/connect/${code}`,
        "",
      ].join(EOL) + EOL,
    )
  })

  test("device pairing code on loopback-only server shows links, QR with loopback URLs, and pairing code below QR", () => {
    const code = "ABEiM0RVZneImaq7zN3u_w"
    const urls = ["http://127.0.0.1:4096", "http://[::1]:4096"]
    const out = formatPairOutput({ urls, code, expiresIn: 300, devices: true })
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

  test("device pairing code with reachable LAN URLs puts only non-loopback URLs in QR and prints pairing code below QR", () => {
    const code = "ABEiM0RVZneImaq7zN3u_w"
    const urls = ["http://127.0.0.1:4096", "http://192.168.1.20:4096", "https://example.com"]
    const out = formatPairOutput({ urls, code, expiresIn: 300, devices: true })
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

  test("device pairing code with no URLs still prints placeholder and pairing code", () => {
    const code = "ABEiM0RVZneImaq7zN3u_w"
    const out = formatPairOutput({ urls: [], code, expiresIn: 300, devices: true })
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
