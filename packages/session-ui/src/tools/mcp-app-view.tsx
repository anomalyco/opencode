import { Button } from "@opencode/ui/button"
import { useI18n } from "@opencode/ui/context/i18n"
import { TextShimmer } from "@opencode/ui/text-shimmer"
import { useTheme } from "@opencode/ui/theme/context"
import { makeEventListener } from "@solid-primitives/event-listener"
import { Option } from "effect"
import { createEffect, createMemo, createSignal, For, Match, on, onCleanup, onMount, Show, Switch } from "solid-js"
import type { SessionMessageAssistantTool } from "@opencode/client/promise"
import { useData, type McpAppSource } from "../context"
import { currentToolInput, currentToolMetadata, currentToolOutput } from "../message/current-tool-state"
import {
  createMcpAppBridge,
  decodeMcpAppMessage,
  MCP_APP_MAX_HEIGHT,
  mcpAppCall,
  mcpAppDocument,
  mcpAppErrorMessage,
  mcpAppScriptCalls,
  mcpAppToolResult,
  type McpAppCall,
  type McpAppDocument,
} from "./mcp-app"
import { createMcpAppState, transitionMcpApp, viewMcpApp, type McpAppEffect, type McpAppEvent } from "./mcp-app-machine"
import type { ToolProps } from "./tool-renderer"

/**
 * The MCP App a finished call of an MCP tool shows under its row, when the server attached a view to the tool and the
 * host can show it (`mcp_apps`). A Code Mode script shows the views of the MCP tools it called.
 */
export function ToolMcpApp(props: ToolProps) {
  const data = useData()
  const call = createMemo(() => (props.status === "completed" ? mcpAppCall(props.metadata) : undefined))
  const scripted = createMemo(() => (props.tool === "execute" ? mcpAppScriptCalls(props.metadata) : new Map()))
  // Keyed by row: a running script's metadata is replaced on every update, which must not reload the views it has.
  const rows = createMemo(() => [...scripted().keys()])
  const sessionID = () => props.sessionID ?? data.sessionID
  const source = () => (data.flag("mcp_apps") ? data.mcpApp : undefined)

  return (
    <Show when={source()} keyed>
      {(source) => (
        <Show when={sessionID()} keyed>
          {(sessionID) => (
            <>
              <Show when={call()} keyed>
                {(call) => (
                  <McpApp
                    call={call}
                    source={source}
                    sessionID={sessionID}
                    input={props.input}
                    output={props.output}
                    onContentRendered={props.onContentRendered}
                  />
                )}
              </Show>
              <For each={rows()}>
                {(row) => (
                  <Show when={scripted().get(row)}>
                    {(view) => (
                      <McpApp
                        call={view().call}
                        source={source}
                        sessionID={sessionID}
                        input={view().input}
                        onContentRendered={props.onContentRendered}
                      />
                    )}
                  </Show>
                )}
              </For>
            </>
          )}
        </Show>
      )}
    </Show>
  )
}

/**
 * The MCP Apps of a group's calls, under the group, so a view shows whether the group is open or not, as the calls'
 * images do. Calls drawn inside the group leave their view to it (`grouped`).
 */
export function GroupMcpApps(props: { tools: readonly SessionMessageAssistantTool[]; onContentRendered?: () => void }) {
  const apps = createMemo(() =>
    props.tools.filter(
      (tool) =>
        currentToolMetadata(tool).mcpApp !== undefined ||
        (tool.name === "execute" && mcpAppScriptCalls(currentToolMetadata(tool)).size > 0),
    ),
  )

  return (
    <For each={apps()}>
      {(tool) => (
        <ToolMcpApp
          tool={tool.name}
          status={tool.state.status}
          input={currentToolInput(tool)}
          metadata={currentToolMetadata(tool)}
          output={currentToolOutput(tool)}
          onContentRendered={props.onContentRendered}
        />
      )}
    </For>
  )
}

type McpAppProps = {
  call: McpAppCall
  source: McpAppSource
  sessionID: string
  input: ToolProps["input"]
  output?: string
  onContentRendered?: () => void
}

function McpApp(props: McpAppProps) {
  const i18n = useI18n()
  const controller = new AbortController()
  const initial = createMcpAppState()
  const [state, setState] = createSignal(initial.state)
  const view = createMemo(() => viewMcpApp(state()))

  const run = (effect: McpAppEffect) =>
    void props.source
      .read({ sessionID: props.sessionID, server: props.call.server, uri: props.call.resourceUri }, controller.signal)
      .then((content) => {
        // Decoding can throw too, as on a blob that isn't base64, so it fails the card like a failed read.
        const document = mcpAppDocument(content, props.call.resourceUri)
        dispatch(
          document
            ? { type: "loaded", attempt: effect.attempt, document }
            : { type: "failed", attempt: effect.attempt, message: i18n.t("ui.mcpApp.unsupported") },
        )
      })
      .catch((error) => dispatch({ type: "failed", attempt: effect.attempt, message: mcpAppErrorMessage(error) }))

  const dispatch = (event: McpAppEvent) => {
    const next = transitionMcpApp(state(), event)
    setState(next.state)
    next.effects.forEach(run)
  }

  onMount(() => initial.effects.forEach(run))
  onCleanup(() => controller.abort())

  return (
    <div data-component="mcp-app">
      <Switch>
        <Match when={view().loading}>
          <div data-slot="mcp-app-status">
            <TextShimmer text={i18n.t("ui.mcpApp.loading")} active />
          </div>
        </Match>
        <Match when={view().failure !== undefined}>
          <div data-slot="mcp-app-status" role="status">
            <span>{i18n.t("ui.mcpApp.failed", { server: props.call.server })}</span>
            <Show when={view().failure}>{(message) => <span data-slot="mcp-app-error">{message()}</span>}</Show>
            <Button size="small" variant="ghost" onClick={() => dispatch({ type: "retried" })}>
              {i18n.t("ui.mcpApp.retry")}
            </Button>
          </div>
        </Match>
        <Match when={view().document} keyed>
          {(document) => <McpAppFrame {...props} document={document} />}
        </Match>
      </Switch>
    </div>
  )
}

function McpAppFrame(props: McpAppProps & { document: McpAppDocument }) {
  const i18n = useI18n()
  const theme = useTheme()
  const [height, setHeight] = createSignal<number>()
  let frame: HTMLIFrameElement | undefined

  const bridge = createMcpAppBridge({
    document: props.document,
    host: {
      call: (name, args) =>
        props.source.call({ sessionID: props.sessionID, server: props.call.server, name, arguments: args }),
      read: (uri) => props.source.read({ sessionID: props.sessionID, server: props.call.server, uri }),
      openLink: (link) => props.source.openLink(link),
      resize: (value) => setHeight(Math.min(Math.max(Math.ceil(value), 0), MCP_APP_MAX_HEIGHT)),
      context: () => ({
        theme: theme.mode(),
        locale: i18n.locale(),
        timeZone: Intl.DateTimeFormat().resolvedOptions().timeZone,
      }),
      version: props.source.version,
    },
    // Tool input and metadata are store proxies, which postMessage cannot clone; a JSON copy is plain data.
    post: (message) => frame?.contentWindow?.postMessage(JSON.parse(JSON.stringify(message)), "*"),
    toolInput: props.input,
    toolResult: mcpAppToolResult(props.call, props.output),
  })

  makeEventListener(window, "message", (event) => {
    if (!frame || event.source !== frame.contentWindow) return

    Option.map(decodeMcpAppMessage(event.data), (message) => void bridge.receive(message))
  })
  createEffect(on(theme.mode, (mode) => bridge.contextChanged({ theme: mode }), { defer: true }))
  onMount(() => props.onContentRendered?.())
  onCleanup(() => bridge.teardown())

  return (
    <iframe
      ref={frame}
      data-slot="mcp-app-frame"
      data-border={props.document.border ? "" : undefined}
      title={i18n.t("ui.mcpApp.title", { server: props.call.server })}
      // srcdoc rather than a blob: URL: the MCP Apps SDK builds a URL from `location`, which a blob: document breaks.
      // No allow-same-origin: the view runs in an opaque origin, away from the app and the server's credentials.
      srcdoc={props.document.html}
      sandbox="allow-scripts allow-forms"
      referrerPolicy="no-referrer"
      style={{ height: `${height() ?? MCP_APP_INITIAL_HEIGHT}px` }}
    />
  )
}

/** How tall a view starts, until it reports its own size. */
const MCP_APP_INITIAL_HEIGHT = 160
