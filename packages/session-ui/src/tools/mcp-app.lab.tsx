import { CurrentSessionProviders } from "../lab/current-session-lab"
import { labDocument, labTool } from "../lab/current-session-scenarios"
import type { McpAppSource } from "../context/data"
import { ToolMcpApp } from "./mcp-app-view"
import { ToolDisplay } from "./tool-renderer"

export default {
  title: "OpenCode/Work/MCP App",
  id: "mcp-app",
  component: ToolMcpApp,
}

const URI = "ui://weather/forecast"

// A view written against the extension's JSON-RPC directly, as the spec's own example is: it shows the call's result,
// follows the host's theme, and its button calls the server back through the host.
const VIEW = `<!doctype html>
<html>
  <head>
    <style>
      body { margin: 0; font: 13px/1.4 system-ui, sans-serif; }
      .card { display: flex; align-items: center; gap: 16px; padding: 16px; }
      .temp { font-size: 32px; font-weight: 600; }
      .dark { background: #1c1c1c; color: #f2f2f2; }
      .light { background: #fafafa; color: #161616; }
      button { margin-inline-start: auto; }
    </style>
  </head>
  <body>
    <div class="card" id="card">
      <div class="temp" id="temp">…</div>
      <div><div id="city"></div><div id="sky"></div></div>
      <button id="refresh">Refresh</button>
    </div>
    <script>
      let id = 0
      const pending = new Map()
      const send = (method, params) =>
        new Promise((resolve) => {
          pending.set(++id, resolve)
          parent.postMessage({ jsonrpc: "2.0", id, method, params }, "*")
        })
      const notify = (method, params) => parent.postMessage({ jsonrpc: "2.0", method, params }, "*")
      const show = (result) => {
        const weather = result.structuredContent
        document.getElementById("temp").textContent = weather.temperature + "°"
        document.getElementById("sky").textContent = weather.sky
      }
      addEventListener("message", (event) => {
        const message = event.data
        if (message.id !== undefined && pending.has(message.id)) return pending.get(message.id)(message.result)
        if (message.method === "ui/notifications/tool-input") document.getElementById("city").textContent = message.params.arguments.city
        if (message.method === "ui/notifications/tool-result") show(message.params)
        if (message.method === "ui/notifications/host-context-changed" && message.params.theme)
          document.body.className = message.params.theme
      })
      document.getElementById("refresh").onclick = () => send("tools/call", { name: "refresh_forecast", arguments: {} }).then(show)
      send("ui/initialize", { protocolVersion: "2026-01-26", appInfo: { name: "weather", version: "1" }, appCapabilities: {} }).then((result) => {
        document.body.className = result.hostContext.theme
        notify("ui/notifications/initialized", {})
        notify("ui/notifications/size-changed", { width: document.body.scrollWidth, height: document.body.scrollHeight })
      })
    </script>
  </body>
</html>`

const source = (fail = false): McpAppSource => ({
  read: (input) =>
    fail
      ? Promise.reject(new Error(`MCP server "${input.server}" is not connected`))
      : Promise.resolve({
          server: input.server,
          uri: input.uri,
          contents: [{ type: "text", uri: input.uri, mimeType: "text/html;profile=mcp-app", text: VIEW }],
        }),
  call: () =>
    Promise.resolve({
      isError: false,
      content: [{ type: "text", text: "Oslo: 4°, clearing" }],
      structuredContent: { temperature: 4, sky: "Clearing" },
    }),
  openLink: (url) => window.open(url, "_blank", "noopener"),
  version: "lab",
})

const metadata = {
  mcpApp: {
    server: "weather",
    tool: "forecast",
    resourceUri: URI,
    structuredContent: { temperature: 2, sky: "Light snow" },
  },
}

const call = labTool(
  "mcp_app_weather",
  "weather_forecast",
  "completed",
  { city: "Oslo" },
  {
    output: "Oslo: 2°, light snow",
    metadata,
  },
)

const Story = (props: { fail?: boolean }) => (
  <section style={{ width: "100%", "max-width": "720px", padding: "24px" }}>
    <CurrentSessionProviders document={labDocument([call])} flags={{ mcp_apps: true }} mcpApp={source(props.fail)}>
      <ToolDisplay
        id={call.id}
        tool={call.name}
        status="completed"
        input={{ city: "Oslo" }}
        output="Oslo: 2°, light snow"
        metadata={metadata}
      />
    </CurrentSessionProviders>
  </section>
)

// A Code Mode script that called the tool: the call's row in the script's metadata records the view.
const scriptMetadata = {
  toolCalls: [{ tool: "weather.forecast", status: "completed", input: { city: "Oslo" }, ...metadata }],
}

const script = labTool(
  "mcp_app_script",
  "execute",
  "completed",
  { code: 'return await tools.weather.forecast({ city: "Oslo" })' },
  { output: "Oslo: 2°, light snow", metadata: scriptMetadata },
)

const ScriptStory = () => (
  <section style={{ width: "100%", "max-width": "720px", padding: "24px" }}>
    <CurrentSessionProviders document={labDocument([script])} flags={{ mcp_apps: true }} mcpApp={source()}>
      <ToolDisplay
        id={script.id}
        tool={script.name}
        status="completed"
        input={{ code: 'return await tools.weather.forecast({ city: "Oslo" })' }}
        output="Oslo: 2°, light snow"
        metadata={scriptMetadata}
      />
    </CurrentSessionProviders>
  </section>
)

export const Weather = { render: () => <Story /> }

export const CodeMode = { render: () => <ScriptStory /> }

export const ServerUnavailable = { render: () => <Story fail /> }
