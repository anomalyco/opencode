/** @jsxImportSource @opentui/solid */
import type { HiveStatus } from "@opencode/client"
import { testRender } from "@opentui/solid"
import { onMount, type JSX } from "solid-js"
import { ConfigProvider } from "../../src/config"
import { ClientProvider } from "../../src/context/client"
import { DataProvider, useData } from "../../src/context/data"
import { HiveProvider, useHive } from "../../src/context/hive"
import { Keymap } from "../../src/context/keymap"
import { LocationProvider } from "../../src/context/location"
import { RouteProvider } from "../../src/context/route"
import { ThemeProvider } from "../../src/context/theme"
import { DialogProvider, useDialog } from "../../src/ui/dialog"
import { Toast, ToastProvider } from "../../src/ui/toast"
import { emptyThemeSource } from "./fixture"
import { createApi, createEventStream, createFetch, json } from "./tui-client"
import { TestTuiContexts } from "./tui-environment"
import { createTuiResolvedConfig } from "./tui-runtime"

export const status: HiveStatus = {
  state: { swarm: "hivemind", stack: "Anthropic", routeKind: { Anthropic: "acp" }, pins: {} },
  swarms: [
    { name: "hivemind", description: "Built-in swarm", builtin: true },
    { name: "docs-crew", description: "Documentation swarm", builtin: false },
  ],
  stacks: [
    {
      name: "Anthropic",
      source: "auto",
      problems: [],
      tiers: {
        $: { name: "Claude Haiku", api: ["anthropic/claude-haiku"], acp: ["acp-claude/haiku"] },
        $$$: { name: "Claude Opus", api: ["anthropic/claude-opus"], acp: ["acp-claude/opus"] },
      },
    },
  ],
  harnesses: [],
  maxParallel: 3,
  agents: [
    {
      id: "hive/hivemind/lead",
      name: "lead",
      tier: "$$$",
      role: "Lead",
      description: "Plans the work and dispatches subagents",
      orchestrator: true,
      default: true,
      route: "acp-claude/opus",
      pinned: true,
    },
    {
      id: "hive/hivemind/scout",
      name: "scout",
      tier: "$",
      role: "Scout the codebase",
      orchestrator: false,
      default: false,
      route: "anthropic/claude-haiku",
      pinned: false,
      problem: "provider anthropic is not connected",
    },
  ],
}

export type HiveRequest = { method: string; path: string; search: string; body: unknown }

/**
 * Renders the Hive providers with an in-process server. `handle` answers the hive endpoints it recognizes;
 * every other request gets the shared fixture's defaults.
 */
export async function renderHive(input: {
  status?: HiveStatus
  handle?: (request: HiveRequest) => unknown
  children: () => JSX.Element
  onReady?: (context: { dialog: ReturnType<typeof useDialog>; hive: ReturnType<typeof useHive> }) => void | Promise<void>
}) {
  const events = createEventStream()
  const requests: HiveRequest[] = []
  const calls = createFetch(async (url, request) => {
    const location = { directory: process.cwd(), project: { id: "proj_test", directory: process.cwd(), canonical: process.cwd() } }
    if (url.pathname === "/api/experimental/flag") return json({ location, data: { hive: true } })
    if (!url.pathname.startsWith("/api/experimental/hive")) return undefined
    const body: unknown = request.method === "POST" ? await request.json() : undefined
    const entry = { method: request.method, path: url.pathname, search: url.search, body }
    requests.push(entry)
    const custom = input.handle?.(entry)
    if (custom instanceof Response) return custom
    if (custom !== undefined) return json({ location, data: custom })
    if (url.pathname === "/api/experimental/hive") return json({ location, data: input.status ?? status })
    if (url.pathname === "/api/experimental/hive/pending") return json({ location, data: { requests: [] } })
    return json({ location, data: {} })
  }, events)

  function Probe() {
    const data = useData()
    const dialog = useDialog()
    const hive = useHive()
    onMount(() => {
      void data.location.flags.sync().then(() => input.onReady?.({ dialog, hive }))
    })
    return input.children()
  }

  const app = await testRender(
    () => (
      <TestTuiContexts>
        <ConfigProvider config={createTuiResolvedConfig()}>
          <Keymap.Provider>
            <ToastProvider>
              <RouteProvider>
                <ClientProvider api={createApi(calls.fetch)}>
                  <DataProvider directory={process.cwd()}>
                    <LocationProvider>
                      <ThemeProvider mode="dark" source={emptyThemeSource}>
                        <HiveProvider>
                          <DialogProvider>
                            <Probe />
                          </DialogProvider>
                          <Toast />
                        </HiveProvider>
                      </ThemeProvider>
                    </LocationProvider>
                  </DataProvider>
                </ClientProvider>
              </RouteProvider>
            </ToastProvider>
          </Keymap.Provider>
        </ConfigProvider>
      </TestTuiContexts>
    ),
    { width: 110, height: 40, kittyKeyboard: true },
  )
  app.renderer.start()
  return { app, events, requests }
}

/** Waits on wall-clock time for a frame produced by a server response, which frame-pass budgets can outrun. */
export async function waitForText(
  app: { captureCharFrame: () => string },
  matches: (frame: string) => boolean,
  timeout = 3000,
) {
  const deadline = Date.now() + timeout
  while (Date.now() < deadline) {
    if (matches(app.captureCharFrame())) return
    await Bun.sleep(10)
  }
  throw new Error(`Timed out waiting for frame:\n${app.captureCharFrame()}`)
}
