import { expect, test } from "bun:test"
import { pairingAddresses, readOptionalInfo, remoteAddress } from "./remote"

test.each([
  [
    "the tunnel among the server's own addresses",
    [
      "http://127.0.0.1:49374",
      "http://192.168.10.248:49374",
      "http://100.87.251.43:49374",
      "https://cbf8424f2044b16d.vcybm3xt4hhu.opentunnel.xyz",
    ],
    "https://cbf8424f2044b16d.vcybm3xt4hhu.opentunnel.xyz",
  ],
  [
    "nothing while the tunnel is off or still connecting",
    ["http://127.0.0.1:49374", "http://192.168.10.248:49374"],
    undefined,
  ],
  [
    "nothing from loopback or credential-bearing https addresses",
    ["https://localhost:49374", "https://u:p@example.com"],
    undefined,
  ],
  ["nothing from a malformed address", ["not a url"], undefined],
])("remote address: %s", (_, urls, expected) => {
  expect(remoteAddress(urls)).toBe(expected)
})

test.each([
  [
    "puts the tunnel first and keeps LAN and tailnet addresses for local fallback",
    [
      "http://127.0.0.1:49374",
      "http://192.168.10.248:49374",
      "http://100.87.251.43:49374",
      "https://cbf8424f2044b16d.vcybm3xt4hhu.opentunnel.xyz",
    ],
    [
      "https://cbf8424f2044b16d.vcybm3xt4hhu.opentunnel.xyz",
      "http://192.168.10.248:49374",
      "http://100.87.251.43:49374",
    ],
  ],
  [
    "keeps reachable LAN addresses while the tunnel is not up",
    ["http://127.0.0.1:49374", "http://localhost:49374", "http://192.168.10.248:49374/"],
    ["http://192.168.10.248:49374"],
  ],
  [
    "empty when only loopback or malformed addresses are present",
    ["http://127.0.0.1:49374", "https://localhost:49374", "not a url"],
    [],
  ],
])("pairing addresses: %s", (_, urls, expected) => {
  expect(pairingAddresses(urls)).toEqual(expected)
})

test("readOptionalInfo times out independently without aborting the outer pairing signal", async () => {
  const outer = new AbortController()
  let innerAborted = false

  const stalled = await readOptionalInfo(
    ({ signal }) =>
      new Promise<string>(() => {
        signal.addEventListener("abort", () => {
          innerAborted = true
        })
      }),
    outer.signal,
    20,
  )

  expect(stalled).toBeUndefined()
  expect(innerAborted).toBe(true)
  expect(outer.signal.aborted).toBe(false)

  const fast = await readOptionalInfo(async () => ({ urls: ["http://192.168.1.2:4096"] }), outer.signal, 1_000)

  expect(fast).toEqual({ urls: ["http://192.168.1.2:4096"] })
})
