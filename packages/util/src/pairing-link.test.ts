import { describe, expect, test } from "bun:test"
import { isLoopbackHost, pairingQRLink, pairPageLink, pairPagePayload, reachableURLs } from "./pairing-link.js"

describe("pair page link", () => {
  const payload = { code: "abc_DEF-123", urls: ["https://r1.example.opentunnel.xyz", "http://192.168.1.2:49374"] }

  test("carries the code, addresses, and optional trimmed name as unpadded base64url JSON in the fragment", () => {
    const link = pairPageLink({ ...payload, name: "  Anomaly Box  " })
    const fragment = new URL(link).hash.slice(1)

    expect(link.startsWith("https://opencode.ai/pair#")).toBe(true)
    expect(fragment).toMatch(/^[A-Za-z0-9_-]+$/)
    expect(JSON.parse(Buffer.from(fragment, "base64url").toString("utf8"))).toEqual({
      ...payload,
      name: "Anomaly Box",
    })

    // Matches OpenCodePairingLink.swift PairPageLinkTests exact vector.
    const iosVector = pairPageLink({
      code: "Ab3_x-9Q",
      urls: ["https://abc.opentunnel.xyz", "http://192.168.1.10:4096"],
    })
    const expectedFragment = Buffer.from(
      JSON.stringify({ code: "Ab3_x-9Q", urls: ["https://abc.opentunnel.xyz", "http://192.168.1.10:4096"] }),
    )
      .toString("base64")
      .replaceAll("+", "-")
      .replaceAll("/", "_")
      .replace(/=+$/, "")
    expect(iosVector).toBe(`https://opencode.ai/pair#${expectedFragment}`)
  })

  test("omits blank names and round-trips UTF-8 names", () => {
    expect(JSON.parse(pairPagePayload(pairPageLink({ ...payload, name: "   " })) ?? "")).toEqual(payload)
    expect(JSON.parse(pairPagePayload(` ${pairPageLink({ ...payload, name: "Ada’s Mac" })} `) ?? "")).toEqual({
      ...payload,
      name: "Ada’s Mac",
    })
  })

  test("reads padded fragments and a trailing slash", () => {
    const fragment = Buffer.from(JSON.stringify(payload)).toString("base64").replaceAll("+", "-").replaceAll("/", "_")

    expect(pairPagePayload(`https://opencode.ai/pair/#${fragment}`)).toBe(JSON.stringify(payload))
  })

  test("classifies loopback hosts consistently with CLI and iOS", () => {
    for (const [host, expected] of [
      ["localhost", true],
      ["localhost.", true],
      ["api.localhost", true],
      ["api.localhost.", true],
      ["127.0.0.1", true],
      ["127.255.255.254", true],
      ["127.example.com", false],
      ["::1", true],
      ["[::1]", true],
      ["[::ffff:7f00:1]", true],
      ["0.0.0.0", true],
      ["[::]", true],
      ["192.168.1.2", false],
      ["100.64.0.3", false],
      ["example.com", false],
    ] as const) {
      expect(isLoopbackHost(host)).toBe(expected)
    }
  })

  test("keeps only clean origins another device can reach", () => {
    expect(
      reachableURLs([
        "http://127.0.0.1:4096",
        "http://localhost:4096",
        "http://localhost.:4096",
        "http://box.localhost:4096",
        "http://[::1]:4096",
        "http://0.0.0.0:4096",
        "http://192.168.1.2:4096/",
        "http://192.168.1.2:4096",
        "http://100.64.0.3:4096",
        "https://127.example.com/base/",
        "https://r1.example.opentunnel.xyz",
        "ftp://192.168.1.2:4096",
        "http://user:pass@192.168.1.9:4096",
        "http://192.168.1.9:0",
        "http://192.168.1.9:4096?",
        "http://192.168.1.9:4096#",
        "http://192.168.1.9:4096?x=1",
        "http://192.168.1.9:4096#frag",
        "not a url",
      ]),
    ).toEqual([
      "http://192.168.1.2:4096",
      "http://100.64.0.3:4096",
      "https://127.example.com",
      "https://r1.example.opentunnel.xyz",
    ])
  })

  test("a QR link leaves out container bridges and keeps what fits a scannable code, in the original order", () => {
    const bridges = Array.from({ length: 84 }, (_, i) => `http://172.${17 + (i % 15)}.${i}.1:4096`)
    const urls = [
      "http://127.0.0.1:4096",
      "http://169.254.10.20:4096",
      "http://[fe80::1]:4096",
      ...bridges.slice(0, 40),
      "http://192.168.1.2:4096",
      "http://100.64.0.3:4096",
      ...bridges.slice(40),
      "https://r1.example.opentunnel.xyz",
    ]
    const link = pairingQRLink({ code: "abc_DEF-123_4567890123", urls, name: "Workstation" }) ?? ""
    const decoded = JSON.parse(pairPagePayload(link) ?? "")

    expect(link.length).toBeLessThanOrEqual(321)
    expect(decoded).toEqual({
      code: "abc_DEF-123_4567890123",
      urls: ["http://192.168.1.2:4096", "http://100.64.0.3:4096", "https://r1.example.opentunnel.xyz"],
      name: "Workstation",
    })
    const only = JSON.parse(
      pairPagePayload(pairingQRLink({ code: "abc_DEF-123_4567890123", urls: bridges }) ?? "") ?? "",
    )
    expect(only.urls.length).toBeGreaterThan(0)
    expect(only.urls).toEqual(bridges.slice(0, only.urls.length))
    expect(pairingQRLink({ code: "abc_DEF-123_4567890123", urls: bridges })?.length).toBeLessThanOrEqual(321)
    expect(pairingQRLink({ code: "abc", urls: ["http://192.168.1.2:4096"] })).toBe(
      pairPageLink({ code: "abc", urls: ["http://192.168.1.2:4096"] }),
    )
  })

  test("drops an oversized name before giving up on a reachable address, and returns undefined when none fit", () => {
    const fitWithoutName = pairingQRLink({
      code: "abc",
      urls: ["http://192.168.1.2:4096"],
      name: "x".repeat(300),
    })
    expect(fitWithoutName).toBe(pairPageLink({ code: "abc", urls: ["http://192.168.1.2:4096"] }))
    expect(pairingQRLink({ code: "abc", urls: ["http://127.0.0.1:4096"] })).toBeUndefined()
    expect(pairingQRLink({ code: "abc", urls: [`http://${"a".repeat(400)}.example:4096`] })).toBeUndefined()
  })

  test("ignores other links", () => {
    const fragment = new URL(pairPageLink(payload)).hash

    expect(pairPagePayload(`http://opencode.ai/pair${fragment}`)).toBeUndefined()
    expect(pairPagePayload(`https://opencode.ai:443/pair${fragment}`)).toBeUndefined()
    expect(pairPagePayload(`https://opencode.ai:8443/pair${fragment}`)).toBeUndefined()
    expect(pairPagePayload(`https://example.com/pair${fragment}`)).toBeUndefined()
    expect(pairPagePayload(`https://opencode.ai/pairing${fragment}`)).toBeUndefined()
    expect(pairPagePayload(`https://opencode.ai/pair?${fragment}`)).toBeUndefined()
    expect(pairPagePayload(`https://opencode.ai/pair?x=1${fragment}`)).toBeUndefined()
    expect(pairPagePayload("https://opencode.ai/pair")).toBeUndefined()
    expect(pairPagePayload("https://opencode.ai/pair#not base64!")).toBeUndefined()
    expect(pairPagePayload("http://192.168.1.2:49374/auth/connect/abc")).toBeUndefined()
    expect(pairPagePayload("not a url")).toBeUndefined()
  })
})
