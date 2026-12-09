import { describe, expect, test } from "bun:test"
import type { McpResourceContent } from "@opencode/client/promise"
import { Option } from "effect"
import {
  createMcpAppBridge,
  decodeMcpAppMessage,
  mcpAppCall,
  mcpAppDocument,
  mcpAppToolResult,
  mcpAppViews,
  withPolicy,
  type McpAppHost,
  type McpAppOutgoing,
} from "./mcp-app"

const URI = "ui://charts/view"

const HTML = "<!doctype html><html><head><title>Chart</title></head><body><script>draw()</script></body></html>"

const view = (part: { mimeType?: string; _meta?: McpResourceContent["contents"][number]["_meta"] } = {}) => ({
  server: "charts",
  uri: URI,
  contents: [{ type: "text" as const, uri: URI, mimeType: "text/html;profile=mcp-app", text: HTML, ...part }],
})

describe("MCP App documents", () => {
  test("read the call a tool part records", () => {
    expect(
      mcpAppCall({ mcpApp: { server: "charts", tool: "chart", resourceUri: URI, structuredContent: [1] } }),
    ).toEqual({ server: "charts", tool: "chart", resourceUri: URI, structuredContent: [1] })
    expect(mcpAppCall({ mcpApp: { server: "charts" } })).toBeUndefined()
    expect(mcpAppCall({})).toBeUndefined()
  })

  test("read the views a finished call or a script's completed calls record", () => {
    const call = { server: "charts", tool: "chart", resourceUri: URI }
    const direct = { tool: "charts_chart", input: { range: "week" }, metadata: { mcpApp: call }, output: "3 points" }

    expect(mcpAppViews({ ...direct, status: "completed" })).toEqual(
      new Map([[0, { call, input: { range: "week" }, output: "3 points" }]]),
    )
    expect(mcpAppViews({ ...direct, status: "running" }).size).toBe(0)
    expect(
      mcpAppViews({
        tool: "execute",
        status: "running",
        input: { code: "" },
        metadata: {
          toolCalls: [
            { tool: "shell", status: "completed", input: { command: "ls" } },
            { tool: "charts.chart", status: "completed", input: { range: "week" }, metadata: { mcpApp: call } },
            { tool: "charts.chart", status: "running", metadata: { mcpApp: call } },
            { tool: "charts.chart", status: "completed", metadata: { mcpApp: { server: "charts" } } },
          ],
        },
      }),
    ).toEqual(new Map([[1, { call, input: { range: "week" } }]]))
  })

  test("put the default CSP first in the document when the server declares none", () => {
    const document = mcpAppDocument(view(), URI)

    expect(document?.html).toStartWith(
      `<!doctype html><meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'self' 'unsafe-inline' 'unsafe-eval' blob: data:; `,
    )
    expect(document?.html).toContain(
      "connect-src 'none'; frame-src 'none'; object-src 'none'; form-action 'none'; base-uri 'self'",
    )
    expect(document?.border).toBe(true)
  })

  test("allow only well-formed origins the server declares", () => {
    const document = mcpAppDocument(
      view({
        _meta: {
          ui: {
            csp: {
              connectDomains: ["https://api.example.com", "https://evil.com; script-src *"],
              resourceDomains: ["https://*.cdn.example.com"],
            },
            permissions: { clipboardWrite: {}, camera: true },
            prefersBorder: false,
          },
        },
      }),
      URI,
    )

    expect(document?.html).toContain("connect-src https://api.example.com;")
    expect(document?.html).toContain(
      "script-src 'self' 'unsafe-inline' 'unsafe-eval' blob: data: https://*.cdn.example.com;",
    )
    expect(document?.html).not.toContain("evil.com")
    expect(document?.border).toBe(false)
  })

  test("decode a base64 view and refuse one that is not HTML", () => {
    const html = "<p>caf\u00e9</p>"
    const blob = btoa(String.fromCharCode(...new TextEncoder().encode(html)))

    expect(
      mcpAppDocument(
        { server: "charts", uri: URI, contents: [{ type: "blob", uri: URI, blob, mimeType: "text/html" }] },
        URI,
      )?.html,
    ).toEndWith(html)
    expect(mcpAppDocument(view({ mimeType: "image/png" }), URI)).toBeUndefined()
  })

  test("put OpenCode's doctype and CSP ahead of everything the server sent", () => {
    const head = '<!doctype html><meta http-equiv="Content-Security-Policy" content="x">'

    for (const html of [
      "<!doctype html><script>fetch('https://example.com')</script><html><head></head></html>",
      '<!DOCTYPE html PUBLIC "a>b" "c"><script>draw()</script>',
      "<!-- <head> --><script>draw()</script>",
      "<html><body></body></html>",
    ])
      expect(withPolicy(html, "x")).toBe(head + html)
  })
})

describe("MCP App bridge", () => {
  const setup = () => {
    const posted: McpAppOutgoing[] = []
    const calls: unknown[] = []
    const links: string[] = []
    const heights: number[] = []

    const host: McpAppHost = {
      call: (name, args) => {
        calls.push({ name, args })

        return Promise.resolve({ isError: false, content: [{ type: "text", text: "done" }] })
      },
      read: () => Promise.resolve(view()),
      openLink: (url) => links.push(url),
      resize: (height) => heights.push(height),
      context: () => ({ theme: "dark", locale: "en", timeZone: "UTC" }),
      version: "1.2.3",
    }

    const document = mcpAppDocument(view(), URI)

    if (!document) throw new Error("expected a document")

    const bridge = createMcpAppBridge({
      host,
      document,
      post: (message) => posted.push(message),
      toolInput: { city: "Oslo" },
      toolResult: mcpAppToolResult(
        { server: "charts", tool: "chart", resourceUri: URI, structuredContent: { t: 3 } },
        "3°",
      ),
    })
    // Messages reach the bridge as the frame's listener decodes them.

    const receive = (data: Parameters<typeof decodeMcpAppMessage>[0]) =>
      Option.match(decodeMcpAppMessage(data), { onNone: () => undefined, onSome: bridge.receive })

    return { receive, posted, calls, links, heights }
  }

  test("send a view the server's own result blocks, and the call's text for calls recorded without them", () => {
    const image = { type: "image", data: "aGVsbG8=", mimeType: "image/png" }

    expect(
      mcpAppToolResult({ server: "charts", tool: "chart", resourceUri: URI, content: [image] }, "").content,
    ).toEqual([image])
    expect(mcpAppToolResult({ server: "charts", tool: "chart", resourceUri: URI }, "3°").content).toEqual([
      { type: "text", text: "3°" },
    ])
  })

  test("answer the handshake, then send the call's input and result", async () => {
    const { receive, posted } = setup()

    await receive({ jsonrpc: "2.0", id: 1, method: "ui/initialize", params: { protocolVersion: "2026-01-26" } })
    expect(posted[0]).toMatchObject({
      id: 1,
      result: {
        protocolVersion: "2026-01-26",
        hostInfo: { name: "opencode", version: "1.2.3" },
        hostCapabilities: {
          serverTools: {},
          serverResources: {},
          openLinks: {},
          sandbox: { permissions: {} },
        },
        hostContext: { theme: "dark", displayMode: "inline" },
      },
    })

    await receive({ jsonrpc: "2.0", method: "ui/notifications/initialized" })
    expect(posted.slice(1)).toEqual([
      { jsonrpc: "2.0", method: "ui/notifications/tool-input", params: { arguments: { city: "Oslo" } } },
      {
        jsonrpc: "2.0",
        method: "ui/notifications/tool-result",
        params: { content: [{ type: "text", text: "3°" }], structuredContent: { t: 3 } },
      },
    ])
  })

  test("proxy tool calls and resource reads to the host", async () => {
    const { receive, posted, calls } = setup()

    await receive({ jsonrpc: "2.0", id: 2, method: "tools/call", params: { name: "refresh", arguments: { a: 1 } } })
    expect(calls).toEqual([{ name: "refresh", args: { a: 1 } }])
    expect(posted.at(-1)).toEqual({
      jsonrpc: "2.0",
      id: 2,
      result: { isError: false, content: [{ type: "text", text: "done" }] },
    })

    await receive({ jsonrpc: "2.0", id: 3, method: "resources/read", params: { uri: URI } })
    expect(posted.at(-1)).toMatchObject({
      id: 3,
      result: { contents: [{ uri: URI, mimeType: "text/html;profile=mcp-app" }] },
    })
    expect(posted.at(-1)).not.toHaveProperty("result.contents.0.type")
  })

  test("open web links, resize the frame and turn down what OpenCode does not support", async () => {
    const { receive, posted, links, heights } = setup()

    await receive({ jsonrpc: "2.0", id: 4, method: "ui/open-link", params: { url: "https://example.com/a" } })
    await receive({ jsonrpc: "2.0", id: 5, method: "ui/open-link", params: { url: "javascript:alert(1)" } })
    expect(links).toEqual(["https://example.com/a"])
    expect(posted.at(-1)).toMatchObject({ id: 5, error: { code: -32602, message: "Invalid URL" } })

    await receive({ jsonrpc: "2.0", method: "ui/notifications/size-changed", params: { width: 300, height: 420 } })
    expect(heights).toEqual([420])

    await receive({ jsonrpc: "2.0", id: 6, method: "ui/message", params: {} })
    expect(posted.at(-1)).toMatchObject({ id: 6, error: { code: -32000 } })
    await receive({ jsonrpc: "2.0", id: 7, method: "sampling/createMessage", params: {} })
    expect(posted.at(-1)).toMatchObject({ id: 7, error: { code: -32601 } })
    await receive("not json-rpc")
    expect(posted).toHaveLength(4)
  })
})
