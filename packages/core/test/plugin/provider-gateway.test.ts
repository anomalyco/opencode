import { fingerprint } from "@opencode/core/plugin/provider/gateway"
import { SharedCache } from "@opencode/core/shared-cache"
import { gatewayURL } from "@opencode/core/util/gateway-url"
import { describe, expect, test } from "bun:test"

describe("gatewayURL", () => {
  test("keeps the URL as entered without its query, hash, trailing slashes or suffix", () => {
    expect(gatewayURL(" https://proxy.example.com/team/v1/?x=1#top ", "/v1")).toBe("https://proxy.example.com/team")
    expect(gatewayURL("http://localhost:4000", "/v1")).toBe("http://localhost:4000")
    expect(gatewayURL("https://kong.example.com/openai/chat/completions", "/chat/completions")).toBe(
      "https://kong.example.com/openai",
    )
  })

  test("strips the suffix once, only at the end", () => {
    expect(gatewayURL("https://proxy.example.com/v1/v1", "/v1")).toBe("https://proxy.example.com/v1")
    expect(gatewayURL("https://proxy.example.com/v1beta", "/v1")).toBe("https://proxy.example.com/v1beta")
  })

  test("rejects anything but an http(s) URL", () => {
    expect(gatewayURL(undefined, "/v1")).toBeUndefined()
    expect(gatewayURL(4000, "/v1")).toBeUndefined()
    expect(gatewayURL("proxy.example.com", "/v1")).toBeUndefined()
    expect(gatewayURL("ftp://proxy.example.com", "/v1")).toBeUndefined()
  })
})

describe("fingerprint", () => {
  test("is the shared cache's fingerprint, or empty without a secret", () => {
    expect(fingerprint("sk-secret")).toBe(SharedCache.fingerprint("sk-secret"))
    expect(fingerprint(undefined)).toBe("")
    expect(fingerprint("")).toBe("")
  })
})
