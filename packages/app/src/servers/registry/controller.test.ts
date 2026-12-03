import { describe, expect, test } from "bun:test"
import { ServerConnection } from "@/runtime/server/registry"
import { canHideServer, sortServerConnections } from "./controller"

const server = (url: string): ServerConnection.Http => ({ type: "http", http: { url } })

describe("sortServerConnections", () => {
  test("orders by health and preserves insertion ordering", () => {
    const first = server("http://first")
    const offline = server("http://offline")
    const unknown = server("http://unknown")
    // A tunnel that just moved is still being checked, not failed.
    const checking = server("http://checking")

    const result = sortServerConnections({
      servers: [first, offline, unknown, checking],
      health: {
        [ServerConnection.key(first)]: { type: "healthy" },
        [ServerConnection.key(offline)]: { type: "unreachable" },
        [ServerConnection.key(checking)]: { type: "checking", managed: true },
      },
    })

    expect(result).toEqual([first, unknown, checking, offline])
  })
})

describe("canHideServer", () => {
  const sidecar: ServerConnection.Sidecar = { type: "sidecar", variant: "base", http: { url: "http://127.0.0.1:4096" } }
  const remote = server("https://remote.example.test")

  const ssh: ServerConnection.Plugin = {
    type: "plugin",
    key: "ssh:devbox",
    plugin: "ssh",
    status: { type: "ready", http: { url: "http://127.0.0.1:5000" } },
    managed: true,
    authenticate: () => false,
  }

  test("allows hiding any server when at least one other visible server remains", () => {
    const visible = [sidecar, remote, ssh]

    expect(canHideServer({ key: ServerConnection.key(sidecar), visible, hidden: false })).toBe(true)
    expect(canHideServer({ key: ServerConnection.key(remote), visible, hidden: false })).toBe(true)
    expect(canHideServer({ key: ServerConnection.key(ssh), visible, hidden: false })).toBe(true)
  })

  test("prevents hiding the only visible server or an already-hidden server", () => {
    expect(canHideServer({ key: ServerConnection.key(sidecar), visible: [sidecar], hidden: false })).toBe(false)
    expect(canHideServer({ key: ServerConnection.key(remote), visible: [sidecar], hidden: true })).toBe(false)
  })

  test("allows pre-hiding an unlisted plugin server when another visible server exists", () => {
    expect(canHideServer({ key: ServerConnection.key(ssh), visible: [sidecar], hidden: false })).toBe(true)
  })
})
