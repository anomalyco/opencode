import { expect, test } from "bun:test"
import { parseAddress, remoteAddress } from "./remote"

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
  ["nothing while the tunnel is off or still connecting", ["http://127.0.0.1:49374", "http://192.168.10.248:49374"], undefined],
  ["nothing from a malformed address", ["not a url"], undefined],
])("remote address: %s", (_, urls, expected) => {
  expect(remoteAddress(urls)).toBe(expected)
})

test.each([
  ["an HTTPS origin", "https://computer.tailnet.ts.net", "https://computer.tailnet.ts.net"],
  ["without trailing slashes", "https://computer.tailnet.ts.net//", "https://computer.tailnet.ts.net"],
  ["with its port and path", " https://proxy.example:8443/opencode/ ", "https://proxy.example:8443/opencode"],
  ["an empty field as remote access", "  ", undefined],
])("pairing address: %s", (_, value, expected) => {
  expect(parseAddress(value)).toEqual({ address: expected })
})

test.each([
  ["plain HTTP", "http://computer.local:4096"],
  ["a user name", "https://me@computer.example"],
  ["a password", "https://me:secret@computer.example"],
  ["a query", "https://computer.example/?token=1"],
  ["an empty query", "https://computer.example?"],
  ["a fragment", "https://computer.example/#pair"],
  ["no scheme", "computer.tailnet.ts.net"],
  ["text that isn't an address", "not an address"],
])("pairing address refuses %s", (_, value) => {
  expect(parseAddress(value)).toBeUndefined()
})
