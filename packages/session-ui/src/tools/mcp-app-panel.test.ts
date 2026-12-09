import { afterEach, describe, expect, test } from "bun:test"
import type { McpAppSource } from "../context/data"
import { McpAppPanel, type McpAppPanelView } from "./mcp-app-panel"

const source: McpAppSource = {
  read: () => Promise.reject(new Error("unused")),
  call: () => Promise.reject(new Error("unused")),
  openLink: () => {},
  version: "test",
}

const view = (id: string, sessionID = "ses_a"): McpAppPanelView => ({
  id,
  sessionID,
  call: { server: "charts", resourceUri: "ui://charts/view", content: [] },
  input: {},
  source,
})

afterEach(() => ["call_a-0", "call_b-0", "call_c-0"].forEach((id) => McpAppPanel.release(id)))

describe("MCP App side panel", () => {
  test("moves views there per session and shows their tabs", () => {
    const shown: string[] = []
    const disconnect = McpAppPanel.connect({ show: (item) => shown.push(item.id), close: () => {} })

    McpAppPanel.open(view("call_a-0"))
    McpAppPanel.open(view("call_b-0", "ses_b"))
    McpAppPanel.show("call_a-0")
    McpAppPanel.show("call_missing-0")
    disconnect()

    expect(McpAppPanel.has("call_a-0")).toBe(true)
    expect(McpAppPanel.list("ses_a").map((item) => item.id)).toEqual(["call_a-0"])
    expect(shown).toEqual(["call_a-0", "call_b-0", "call_a-0"])
  })

  test("brings a view back, closing its tab, and forgets one whose tab the user closed", () => {
    const closed: string[] = []
    const disconnect = McpAppPanel.connect({ show: () => {}, close: (item) => closed.push(item.id) })

    McpAppPanel.open(view("call_a-0"))
    McpAppPanel.open(view("call_c-0"))
    McpAppPanel.close("call_a-0")
    McpAppPanel.release("call_c-0")
    McpAppPanel.close("call_a-0")
    disconnect()

    expect(McpAppPanel.list("ses_a")).toEqual([])
    expect(closed).toEqual(["call_a-0"])
  })

  test("leaves the tabs to the newest connection", () => {
    const shown: string[] = []
    const first = McpAppPanel.connect({ show: () => shown.push("first"), close: () => {} })
    const second = McpAppPanel.connect({ show: () => shown.push("second"), close: () => {} })

    first()
    McpAppPanel.open(view("call_a-0"))
    second()
    McpAppPanel.show("call_a-0")

    expect(shown).toEqual(["second"])
  })

  test("lets views move only while a side panel is connected", () => {
    expect(McpAppPanel.available()).toBe(false)
    const disconnect = McpAppPanel.connect({ show: () => {}, close: () => {} })
    expect(McpAppPanel.available()).toBe(true)
    disconnect()
    expect(McpAppPanel.available()).toBe(false)
  })
})
