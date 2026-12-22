import { describe, expect, test } from "bun:test"
import { startWire } from "./wire-fixture"

const key = "opencode.acp.clientInfo"

describe("acp client info over the wire", () => {
  test("stamps the client's name and version on the new session's metadata", async () => {
    await using acp = await startWire()
    // The fixture's initialize sends clientInfo { name: "test", version: "1" }.
    await acp.initialize()

    const created = await acp.request("session/new", { cwd: "/workspace", mcpServers: [] })

    expect(acp.server.sessions.get(created.sessionId)?.metadata).toEqual({ [key]: { name: "test", version: "1" } })
  })

  test("keeps the first client's identity when initialize runs again", async () => {
    await using acp = await startWire()
    await acp.initialize()
    // A second initialize (as a shared background service sees) must not overwrite the first identity.
    await acp.request("initialize", {
      protocolVersion: 1,
      clientCapabilities: {},
      clientInfo: { name: "other", version: "9" },
    })

    const created = await acp.request("session/new", { cwd: "/workspace", mcpServers: [] })

    expect(acp.server.sessions.get(created.sessionId)?.metadata).toEqual({ [key]: { name: "test", version: "1" } })
  })

  test("stamps alongside additional directories without clobbering either key", async () => {
    await using acp = await startWire()
    await acp.initialize()

    const created = await acp.request("session/new", {
      cwd: "/workspace",
      additionalDirectories: ["/shared/lib"],
      mcpServers: [],
    })

    const metadata = acp.server.sessions.get(created.sessionId)?.metadata
    expect(metadata).toMatchObject({ [key]: { name: "test", version: "1" } })
    expect(metadata?.["opencode.acp.additionalDirectories"]).toBeDefined()
  })

  test("omits the key when the client sends no clientInfo", async () => {
    await using acp = await startWire()
    await acp.request("initialize", { protocolVersion: 1, clientCapabilities: {} })

    const created = await acp.request("session/new", { cwd: "/workspace", mcpServers: [] })

    expect(acp.server.sessions.get(created.sessionId)?.metadata ?? {}).toEqual({})
  })
})
