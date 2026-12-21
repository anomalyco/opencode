import { expect, test } from "bun:test"
import { ServerInfo } from "@opencode/server/server-info"

test("lists non-internal interfaces of the bound family after loopback", () => {
  expect(
    ServerInfo.connectionURLs("http://0.0.0.0:4096", undefined, () => ({
      lo: [{ address: "127.0.0.1", netmask: "255.0.0.0", family: "IPv4", mac: "", internal: true, cidr: null }],
      eth0: [{ address: "10.0.0.2", netmask: "255.255.255.0", family: "IPv4", mac: "", internal: false, cidr: null }],
    })),
  ).toEqual(["http://127.0.0.1:4096", "http://10.0.0.2:4096"])
})

test("falls back to loopback when interface enumeration fails", () => {
  const fail = () => {
    throw new Error("A system error occurred: getifaddrs returned an error")
  }
  expect(ServerInfo.connectionURLs("http://0.0.0.0:4096", undefined, fail)).toEqual(["http://127.0.0.1:4096"])
  expect(ServerInfo.connectionURLs("http://[::]:4096", "::", fail)).toEqual(["http://[::1]:4096"])
})
