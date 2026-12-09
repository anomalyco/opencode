import { Button } from "@opencode/ui/button"
import { IconButton } from "@opencode/ui/icon-button"
import { Icon } from "@opencode/ui/icon"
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
  mcpAppDocument,
  mcpAppErrorMessage,
  mcpAppToolResult,
  mcpAppViews,
  type McpAppCall,
  type McpAppDocument,
} from "./mcp-app"
import { McpAppPanel, type McpAppPanelView } from "./mcp-app-panel"
import { createMcpAppState, transitionMcpApp, viewMcpApp, type McpAppEffect, type McpAppEvent } from "./mcp-app-machine"
import type { ToolProps } from "./tool-renderer"

/**
 * The MCP App a finished call of an MCP tool shows under its row, when the server attached a view to the tool and the
 * host can show it (`mcp_apps`). A Code Mode script shows the views of the MCP tools it called.
 */
export function ToolMcpApp(props: ToolProps) {
  const data = useData()
  const i18n = useI18n()
  const views = createMemo(() => mcpAppViews(props))
  // Keyed: a running script's metadata is replaced on every update, which must not reload the views it shows.
  const keys = createMemo(() => [...views().keys()])
  const sessionID = () => props.sessionID ?? data.sessionID
  const source = () => (data.flag("mcp_apps") ? data.mcpApp : undefined)

  // The view as the side panel shows it, when the app offers a side panel and the call has an id to key its tab by.
  const panelView = (key: number): McpAppPanelView | undefined => {
    const view = views().get(key)
    const app = source()
    const session = sessionID()

    if (!view || !app?.panel || !session || !props.id) return undefined

    return { id: `${props.id}-${key}`, sessionID: session, ...view, source: app }
  }

  // A moved view leaves a placeholder; an opened copy leaves the view where it was.
  const docked = (key: number) => source()?.panel !== "open" && McpAppPanel.has(`${props.id}-${key}`)

  // A view of a call seen running moves to the side panel by itself, replacing the one before.
  createEffect(() => {
    const id = props.id

    if (!id || source()?.panel !== "follow") return

    if (props.status === "streaming" || props.status === "running") McpAppPanel.watch(id)
    keys().forEach((key) => {
      const view = panelView(key)

      if (view) McpAppPanel.follow(id, view, props.completed)
    })
  })

  return (
    <Show when={source()} keyed>
      {(source) => (
        <Show when={sessionID()} keyed>
          {(sessionID) => (
            <For each={keys()}>
              {(key) => (
                <Show when={views().get(key)}>
                  {(view) => (
                    <Show
                      when={!docked(key)}
                      fallback={
                        <div data-slot="mcp-app-docked">
                          <Icon name="layout-right" size="small" />
                          <span data-slot="mcp-app-docked-label">
                            {i18n.t("ui.mcpApp.docked", { server: view().call.server })}
                          </span>
                          <Button size="small" variant="ghost" onClick={() => McpAppPanel.show(`${props.id}-${key}`)}>
                            {i18n.t("ui.mcpApp.show")}
                          </Button>
                          <Button
                            size="small"
                            variant="ghost"
                            icon="outline-undo"
                            onClick={() => McpAppPanel.close(`${props.id}-${key}`)}
                          >
                            {i18n.t("ui.mcpApp.return")}
                          </Button>
                        </div>
                      }
                    >
                      <McpApp
                        call={view().call}
                        source={source}
                        sessionID={sessionID}
                        input={view().input}
                        output={view().output}
                        onContentRendered={props.onContentRendered}
                        onPanel={
                          panelView(key)
                            ? () => {
                                const target = panelView(key)

                                if (target) McpAppPanel.open(target)
                              }
                            : undefined
                        }
                      />
                    </Show>
                  )}
                </Show>
              )}
            </For>
          )}
        </Show>
      )}
    </Show>
  )
}

/** A view in the side panel, filling it, so it stays put while the timeline scrolls. */
export function McpAppPanelContent(props: { view: McpAppPanelView }) {
  return (
    <McpApp
      call={props.view.call}
      source={props.view.source}
      sessionID={props.view.sessionID}
      input={props.view.input}
      output={props.view.output}
      fill
    />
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
        mcpAppViews({
          tool: tool.name,
          status: tool.state.status,
          input: currentToolInput(tool),
          metadata: currentToolMetadata(tool),
        }).size > 0,
    ),
  )

  return (
    <For each={apps()}>
      {(tool) => (
        <ToolMcpApp
          id={tool.id}
          completed={tool.time.completed}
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
  /** Puts the view in the side panel; without it, the view has no such action. */
  onPanel?: () => void
  /** Fills its container, as in the side panel, rather than growing with the view. */
  fill?: boolean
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
    <div data-component="mcp-app" data-fill={props.fill ? "" : undefined}>
      <Show when={props.onPanel && view().document}>
        <IconButton
          data-slot="mcp-app-panel-action"
          icon={<Icon name="layout-right" size="small" />}
          size="small"
          variant="ghost"
          aria-label={i18n.t(props.source.panel === "open" ? "ui.mcpApp.open" : "ui.mcpApp.move")}
          title={i18n.t(props.source.panel === "open" ? "ui.mcpApp.open" : "ui.mcpApp.move")}
          onClick={() => props.onPanel?.()}
        />
      </Show>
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
      style={{ height: props.fill ? "100%" : `${height() ?? MCP_APP_INITIAL_HEIGHT}px` }}
    />
  )
}

/** How tall a view starts, until it reports its own size. */
const MCP_APP_INITIAL_HEIGHT = 160
