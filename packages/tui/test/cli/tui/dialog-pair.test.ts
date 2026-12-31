import { describe, expect, test } from "bun:test"
import { buildPairView, isFourWordCode } from "../../../src/component/dialog-pair"

describe("DialogPair.buildPairView", () => {
  test("detects four-word pairing codes and uses reachable URLs in QR payload with loopback fallback", () => {
    expect(isFourWordCode("violin-garden-tiger-lamp")).toBe(true)
    expect(isFourWordCode("deadbeef01234567")).toBe(false)

    const loopback = buildPairView(
      { urls: ["http://127.0.0.1:4096"] },
      { code: "violin-garden-tiger-lamp", expires_in: 300 },
    )
    expect(loopback.fourWords).toBe(true)
    expect(loopback.code).toBe("violin-garden-tiger-lamp")
    expect(loopback.links).toEqual(["http://127.0.0.1:4096/auth/connect/violin-garden-tiger-lamp"])
    expect(loopback.qrPayload).toBe(
      JSON.stringify({ code: "violin-garden-tiger-lamp", urls: ["http://127.0.0.1:4096"] }),
    )

    const mixed = buildPairView(
      { urls: ["http://127.0.0.1:4096", "http://192.168.1.20:4096"] },
      { code: "violin-garden-tiger-lamp", expires_in: 300, words: true },
    )
    expect(mixed.fourWords).toBe(true)
    expect(mixed.qrPayload).toBe(
      JSON.stringify({ code: "violin-garden-tiger-lamp", urls: ["http://192.168.1.20:4096"] }),
    )
  })

  test("preserves legacy pairing view when devices four-word mode is off", () => {
    const legacy = buildPairView(
      { urls: ["http://127.0.0.1:4096"] },
      { code: "AbCdEf0123456789", expires_in: 300 },
    )
    expect(legacy.fourWords).toBe(false)
    expect(legacy.loopback).toBe(true)
    expect(legacy.localhost).toBe("http://localhost:4096/auth/connect/AbCdEf0123456789")
    expect(legacy.qrPayload).toBe("http://127.0.0.1:4096/auth/connect/AbCdEf0123456789")
  })
})
