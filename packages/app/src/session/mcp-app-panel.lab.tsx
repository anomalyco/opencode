import type { SessionMessageAssistantTool, SessionMessageInfo } from "@opencode/client/promise"
import type { McpAppSource } from "@opencode/session-ui/context"
import type { SessionDocument } from "@opencode/session-ui/document"
import { CURRENT_SESSION_ID, LAB_MODEL, LAB_TIME, editThenTestDocument } from "@opencode/session-ui/lab"
import { McpAppPanel, type McpAppPanelMode } from "@opencode/session-ui/tools/mcp-app-panel"
import { McpAppPanelContent } from "@opencode/session-ui/tools/mcp-app-view"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { createMemo, createSignal, For, onCleanup, onMount, Show } from "solid-js"
import { SessionPreview } from "./lab-model"

export default {
  title: "OpenCode/Session/MCP App side panel",
  id: "app-mcp-app-side-panel",
  component: SessionPreview,
  parameters: { layout: "fullscreen" },
}

const URI = "ui://weather/forecast"

// A forecast view written against the extension's JSON-RPC, as a server would ship it: it shows the call's result,
// follows the host's theme and fills the height it is given.
const VIEW = `<!doctype html>
<html>
  <head>
    <style>
      html, body { margin: 0; height: 100%; font: 13px/1.4 system-ui, sans-serif; }
      body { box-sizing: border-box; padding: 16px; }
      .dark { background: #1c1c1c; color: #f2f2f2; }
      .light { background: #fafafa; color: #161616; }
      .now { display: flex; align-items: center; gap: 16px; }
      .temp { font-size: 40px; font-weight: 600; }
      .city { font-weight: 600; }
      .muted { opacity: 0.65; }
      .days { display: grid; grid-template-columns: repeat(5, 1fr); gap: 8px; margin-top: 16px; }
      .day { padding: 8px; border-radius: 8px; background: rgba(127, 127, 127, 0.12); text-align: center; }
      button { margin-inline-start: auto; }
    </style>
  </head>
  <body>
    <div class="now">
      <div class="temp" id="temp">…</div>
      <div><div class="city" id="city"></div><div class="muted" id="sky"></div></div>
      <button id="refresh">Refresh</button>
    </div>
    <div class="days" id="days"></div>
    <script>
      let id = 0
      const pending = new Map()
      const send = (method, params) =>
        new Promise((resolve) => {
          pending.set(++id, resolve)
          parent.postMessage({ jsonrpc: "2.0", id, method, params }, "*")
        })
      const notify = (method, params) => parent.postMessage({ jsonrpc: "2.0", method, params }, "*")
      const size = () => notify("ui/notifications/size-changed", { width: document.body.scrollWidth, height: document.body.scrollHeight })
      const show = (result) => {
        const weather = result.structuredContent
        document.getElementById("temp").textContent = weather.temperature + "°"
        document.getElementById("sky").textContent = weather.sky
        document.getElementById("days").innerHTML = weather.days
          .map((day) => '<div class="day"><div class="muted">' + day.day + "</div><div>" + day.high + "° / " + day.low + "°</div></div>")
          .join("")
        size()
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
        size()
      })
    </script>
  </body>
</html>`

const forecast = (city: string, temperature: number, sky: string) => ({
  city,
  temperature,
  sky,
  days: ["Thu", "Fri", "Sat", "Sun", "Mon"].map((day, index) => ({
    day,
    high: temperature + (index % 3),
    low: temperature - 4 + (index % 2),
  })),
})

const source = (panel: McpAppPanelMode): McpAppSource => ({
  read: (input) =>
    Promise.resolve({
      server: input.server,
      uri: input.uri,
      contents: [{ type: "text", uri: input.uri, mimeType: "text/html;profile=mcp-app", text: VIEW }],
    }),
  call: () =>
    Promise.resolve({
      isError: false,
      content: [{ type: "text", text: "Oslo: 4°, clearing" }],
      structuredContent: forecast("Oslo", 4, "Clearing"),
    }),
  openLink: (url) => window.open(url, "_blank", "noopener"),
  version: "lab",
  panel,
})

function forecastCall(
  id: string,
  city: string,
  weather: ReturnType<typeof forecast> | undefined,
): SessionMessageAssistantTool {
  const input = { city }
  const time = { created: LAB_TIME + 40_000, ran: LAB_TIME + 40_100 }

  if (!weather)
    return { type: "tool", id, name: "weather_forecast", state: { status: "running", input, metadata: {} }, time }

  return {
    type: "tool",
    id,
    name: "weather_forecast",
    state: {
      status: "completed",
      input,
      content: [{ type: "text", text: `${city}: ${weather.temperature}°, ${weather.sky.toLowerCase()}` }],
      metadata: { mcpApp: { server: "weather", tool: "forecast", resourceUri: URI, structuredContent: weather } },
    },
    time: { ...time, completed: LAB_TIME + 40_400 },
  }
}

// The session so far, a forecast for each city, then more conversation, so the timeline scrolls past the views.
function sessionDocument(oslo: boolean, bergen: boolean): SessionDocument {
  const messages: SessionMessageInfo[] = [
    ...editThenTestDocument.messages,
    {
      id: "msg_user_weather",
      type: "user",
      text: "Check the weather for the team offsite in Oslo, and Bergen as a backup.",
      time: { created: LAB_TIME + 39_000 },
      metadata: { agent: "build", model: LAB_MODEL },
    },
    {
      id: "msg_assistant_weather",
      type: "assistant",
      agent: "build",
      model: LAB_MODEL,
      content: [
        { type: "text", text: "I'll pull the forecast for both cities." },
        forecastCall("tool_weather_oslo", "Oslo", oslo ? forecast("Oslo", 2, "Light snow") : undefined),
        forecastCall("tool_weather_bergen", "Bergen", bergen ? forecast("Bergen", 6, "Rain showers") : undefined),
        {
          type: "text",
          text: [
            "Oslo looks colder but drier; Bergen stays mild with showers most days.",
            "",
            "For an outdoor afternoon, Saturday in Oslo is the best window: the snow clears by noon and the wind drops.",
            "If you'd rather avoid the cold, Bergen on Friday has a dry spell between 13:00 and 17:00.",
            "",
            "I can book the venue once you pick a city.",
          ].join("\n"),
        },
      ],
      time:
        oslo && bergen ? { created: LAB_TIME + 39_500, completed: LAB_TIME + 41_000 } : { created: LAB_TIME + 39_500 },
    },
    {
      id: "msg_user_followup",
      type: "user",
      text: "Draft a short message to the team comparing both options.",
      time: { created: LAB_TIME + 60_000 },
      metadata: { agent: "build", model: LAB_MODEL },
    },
    {
      id: "msg_assistant_followup",
      type: "assistant",
      agent: "build",
      model: LAB_MODEL,
      content: [
        {
          type: "text",
          text: [
            "Here's a draft:",
            "",
            "> **Offsite weather check**",
            ">",
            "> - **Oslo**: 2° with light snow on Thursday, clearing to a dry Saturday afternoon. Pack warm layers.",
            "> - **Bergen**: 6° and showery most days, with a dry window on Friday afternoon.",
            ">",
            "> Oslo gives us the better outdoor slot on Saturday; Bergen is the milder backup if we keep things indoors.",
            "> Vote in the thread by Wednesday and I'll lock in the venue.",
            "",
            "Want me to post it to the team channel?",
          ].join("\n"),
        },
      ],
      time: { created: LAB_TIME + 61_000, completed: LAB_TIME + 64_000 },
    },
  ]

  return { sessionID: CURRENT_SESSION_ID, messages, status: { type: oslo && bergen ? "idle" : "busy" }, diffs: [] }
}

// The side region as the app draws it for this panel: a tab per view in the strip, the selected one filling the rest.
function SidePanel() {
  const views = () => McpAppPanel.list(CURRENT_SESSION_ID)
  const [selected, setSelected] = createSignal<string>()
  const active = () => views().find((view) => view.id === selected()) ?? views().at(-1)

  onCleanup(McpAppPanel.connect({ show: (view) => setSelected(view.id), close: () => {} }))

  return (
    <div class="flex min-h-0 flex-1 flex-col">
      <div class="flex h-10 flex-none items-center gap-1 border-b border-v2-border-border-base px-2">
        <For each={views()}>
          {(view) => (
            <div
              class="flex h-7 min-w-0 items-center gap-1.5 rounded-md pl-2 pr-0.5 text-13-regular"
              classList={{
                "bg-v2-background-bg-layer-01 text-v2-text-text-base": active()?.id === view.id,
                "text-v2-text-text-muted": active()?.id !== view.id,
              }}
            >
              <button type="button" class="flex min-w-0 items-center gap-1.5" onClick={() => setSelected(view.id)}>
                <Icon name="layout-right" size="small" class="shrink-0" />
                <span class="truncate">
                  {view.call.server} app · {String(view.input.city ?? "")}
                </span>
              </button>
              <IconButton
                icon={<Icon name="close-small" size="small" />}
                size="small"
                variant="ghost"
                aria-label="Close tab"
                onClick={() => McpAppPanel.release(view.id)}
              />
            </div>
          )}
        </For>
      </div>
      <Show when={active()} keyed>
        {(view) => (
          <div class="flex min-h-0 flex-1 flex-col p-2">
            <McpAppPanelContent view={view} />
          </div>
        )}
      </Show>
    </div>
  )
}

function Story(props: { panel: McpAppPanelMode; live?: boolean }) {
  const [calls, setCalls] = createSignal({ oslo: !props.live, bergen: !props.live })
  // One document per change: the timeline keys its rows by the messages' identity.
  const document = createMemo(() => sessionDocument(calls().oslo, calls().bergen))

  // A live story lets the calls finish after it mounts, as they would while the user watches.
  onMount(() => {
    if (!props.live) return

    const timers = [
      setTimeout(() => setCalls((value) => ({ ...value, oslo: true })), 1500),
      setTimeout(() => setCalls((value) => ({ ...value, bergen: true })), 5000),
    ]

    onCleanup(() => timers.forEach(clearTimeout))
  })

  return (
    <SessionPreview
      title="Plan the team offsite"
      description="opencode · mcp-app-side-panel"
      document={document()}
      flags={{ mcp_apps: true }}
      mcpApp={source(props.panel)}
      side={McpAppPanel.list(CURRENT_SESSION_ID).length > 0 ? <SidePanel /> : undefined}
    />
  )
}

export const OpenInSidePanel = { render: () => <Story panel="open" /> }

export const MoveToSidePanel = { render: () => <Story panel="move" /> }

export const FollowInSidePanel = { render: () => <Story panel="follow" live /> }
