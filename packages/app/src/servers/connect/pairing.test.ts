import { describe, expect, test } from "bun:test"
import { pairPageLink } from "@opencode/util/pairing-link"
import { bareServerAddress, legacyPairingLink, pairingLink } from "./pairing"

describe("pairing link", () => {
  test("reads the server address and code from opencode pair links", () => {
    expect(pairingLink(" http://192.168.1.2:49374/auth/connect/abc_DEF-123 ")).toEqual({
      urls: ["http://192.168.1.2:49374"],
      code: "abc_DEF-123",
    })
  })

  test("reads every server address from opencode pair QR codes", () => {
    expect(
      pairingLink(
        JSON.stringify({
          code: "abc_DEF-123",
          urls: ["http://192.168.1.2:49374/", "http://192.168.1.2:49374", "http://100.64.0.3:49374"],
        }),
      ),
    ).toEqual({
      urls: ["http://192.168.1.2:49374", "http://100.64.0.3:49374"],
      code: "abc_DEF-123",
    })
  })

  test("reads every server address and optional name from opencode.ai/pair QR links", () => {
    const urls = ["https://r1.example.opentunnel.xyz", "http://192.168.1.2:49374"]

    expect(pairingLink(pairPageLink({ code: "abc_DEF-123", urls }))).toEqual({ urls, code: "abc_DEF-123" })
    expect(pairingLink(pairPageLink({ code: "abc_DEF-123", urls, name: " Anomaly Box " }))).toEqual({
      urls,
      code: "abc_DEF-123",
      name: "Anomaly Box",
    })
    expect(pairingLink(pairPageLink({ code: "a/b", urls }))).toBeUndefined()
    expect(pairingLink(pairPageLink({ code: "abc", urls: [] }))).toBeUndefined()

    const nonJsonFragment = Buffer.from("http://192.168.1.2:49374/auth/connect/abc").toString("base64url")

    expect(pairingLink(`https://opencode.ai/pair#${nonJsonFragment}`)).toBeUndefined()
  })

  test("reads the server name a legacy JSON QR code carries", () => {
    expect(
      pairingLink(JSON.stringify({ code: "abc", urls: ["http://192.168.1.2:49374"], name: "Anomaly Box" })),
    ).toEqual({
      urls: ["http://192.168.1.2:49374"],
      code: "abc",
      name: "Anomaly Box",
    })
  })

  test("rejects other URLs", () => {
    expect(pairingLink("http://192.168.1.2:49374/auth/connect/")).toBeUndefined()
    expect(pairingLink("http://192.168.1.2:49374/auth/connect/abc/extra")).toBeUndefined()
    expect(pairingLink("http://192.168.1.2:49374/connect#abc")).toBeUndefined()
    expect(pairingLink("opencode-ios://auth/connect/abc")).toBeUndefined()
    expect(pairingLink("192.168.1.2:49374")).toBeUndefined()
  })

  test("rejects malformed QR payloads", () => {
    expect(pairingLink(JSON.stringify({ code: "abc", urls: [] }))).toBeUndefined()
    expect(pairingLink(JSON.stringify({ code: "a/b", urls: ["http://192.168.1.2:49374"] }))).toBeUndefined()
    expect(pairingLink(JSON.stringify({ code: "abc", urls: ["opencode-ios://host"] }))).toBeUndefined()
    expect(pairingLink(JSON.stringify({ urls: ["http://192.168.1.2:49374"] }))).toBeUndefined()
    expect(pairingLink("{not json")).toBeUndefined()
  })

  test("treats only a host without a path as a server address typed into the pairing link field", () => {
    expect(bareServerAddress("192.168.1.2:4096")).toBe("http://192.168.1.2:4096")
    expect(bareServerAddress("https://opencode.example.com/")).toBe("https://opencode.example.com")
    expect(bareServerAddress("localhost")).toBe("http://localhost")
    expect(bareServerAddress("devbox:4096")).toBe("http://devbox:4096")
    expect(bareServerAddress("[::1]:4096")).toBe("http://[::1]:4096")
    expect(bareServerAddress("abc_DEF-123")).toBeUndefined()
    expect(bareServerAddress("http://192.168.1.2:4096/auth/connect/")).toBeUndefined()
    expect(bareServerAddress("http://192.168.1.2:4096/auth/connect/…")).toBeUndefined()
    expect(bareServerAddress("http://192.168.1.2:4096/connect")).toBeUndefined()
  })

  test("recognizes the credential links that servers printed before one-time links", () => {
    expect(legacyPairingLink("http://192.168.1.2:49374/connect#eyJ1c2VybmFtZSI6Im9wZW5jb2RlIn0")).toBe(true)
    expect(legacyPairingLink("http://192.168.1.2:49374/connect?data=eyJ1c2VybmFtZSI6Im9wZW5jb2RlIn0")).toBe(true)
    expect(legacyPairingLink("http://192.168.1.2:49374/connect")).toBe(false)
    expect(legacyPairingLink("http://192.168.1.2:49374/auth/connect/abc")).toBe(false)
  })
})
