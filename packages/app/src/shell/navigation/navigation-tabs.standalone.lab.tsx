import type { SessionInfo } from "@opencode/client/promise"
import { createMemoryHistory, MemoryRouter, Route } from "@solidjs/router"
import { createEffect, on, Show } from "solid-js"
import {
  createLabFetch,
  createMemoryStorage,
  DialogLabRuntime,
  LAB_DIRECTORY,
  LAB_PROJECTS,
  LAB_SERVER,
} from "@/lab/dialog-runtime"
import type { Platform } from "@/runtime/platform/platform"
import { ServerConnection } from "@/runtime/server/registry"
import { useGlobal } from "@/runtime/server/runtime"
import { tabHref, type Tab } from "@/shell/tabs/tabs"
import { PinsProvider } from "@/shell/titlebar/pinned-area"
import { createRouteTabSync } from "@/shell/titlebar/route-sync"
import "@/shell/titlebar/titlebar.css"
import { navigationKey, type NavigationGroups } from "./contract"
import { NavigationTabs } from "./tabs"

const server = ServerConnection.key(LAB_SERVER)

const idle = Date.UTC(2026, 10, 3, 12)

function session(id: string, title: string, project: (typeof LAB_PROJECTS)[number], unread = false): SessionInfo {
  return {
    id: `ses_${id}`,
    title,
    projectID: project.id,
    location: { directory: project.canonical },
    time: { created: idle - 60_000, updated: idle, idle, viewed: unread ? undefined : idle },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  }
}

const sessions = [
  session("pinned", "Release checklist", LAB_PROJECTS[0]),
  session("restore", "Restore workspace tabs", LAB_PROJECTS[0]),
  session("guide", "Review the keyboard navigation guide", LAB_PROJECTS[1], true),
  session("sidebar", "Sidebar focus order", LAB_PROJECTS[0]),
  session("landing", "Landing page spacing", LAB_PROJECTS[2]),
  session("contrast", "Check badge contrast", LAB_PROJECTS[0]),
  session("search", "Search index refresh", LAB_PROJECTS[1]),
]

const groups: NavigationGroups = {
  groups: [
    { id: "release", name: "Release", color: "blue" },
    { id: "docs", name: "Docs", color: "green" },
  ],
  membership: {
    [navigationKey(server, "ses_restore")]: "release",
    [navigationKey(server, "ses_sidebar")]: "release",
    [navigationKey(server, "ses_guide")]: "docs",
    [navigationKey(server, "ses_search")]: "docs",
  },
  order: [],
}

function labFetch(): typeof fetch {
  const fallback = createLabFetch()

  const records = new Map(sessions.map((item) => [item.id, structuredClone(item)]))

  const handler = async (input: RequestInfo | URL, init?: RequestInit) => {
    const request = new Request(input, init)

    const url = new URL(request.url)

    if (url.pathname === "/api/project") return Response.json(LAB_PROJECTS)

    if (url.pathname === "/api/session") {
      const parent = url.searchParams.get("parentID")

      return Response.json({ data: parent && parent !== "null" ? [] : [...records.values()], cursor: {} })
    }

    const match = /^\/api\/session\/(ses_[^/]+)(?:\/(\w+))?$/.exec(url.pathname)

    if (!match) return fallback(input, init)

    const record = records.get(match[1])

    if (!record) return new Response(null, { status: 404 })

    if (match[2] === "message") return Response.json({ data: [], cursor: {} })

    if (match[2] === "view") record.time.viewed = record.time.idle

    if (request.method !== "GET") return new Response(null, { status: 204 })

    return Response.json({ data: match[2] ? [] : record })
  }

  return Object.assign(handler, { preconnect: fallback.preconnect })
}

function TabsLab(props: { position: "top" | "side"; width: number; collapsed?: boolean }) {
  const draft: Tab = { type: "draft", server, directory: LAB_DIRECTORY, draftID: "navigation-tabs-draft" }

  const tabs: Tab[] = [...sessions.map((item): Tab => ({ type: "session", server, sessionId: item.id })), draft]

  const storage = createMemoryStorage()

  storage("opencode.window.navigation-tabs.dat").setItem("tabs", JSON.stringify(tabs))
  storage("opencode.window.navigation-tabs.dat").setItem(
    "navigation.tabs",
    JSON.stringify({ collapsed: props.collapsed ? { docs: true } : {} }),
  )
  storage("opencode.global.dat").setItem("navigation.groups", JSON.stringify(groups))
  storage("opencode.global.dat").setItem(
    "navigation.pins",
    JSON.stringify({ items: [{ type: "session", server, sessionId: "ses_pinned" }], collapsed: {} }),
  )

  const platform: Platform = {
    platform: "desktop",
    windowID: "navigation-tabs",
    openDirectoryPickerDialog: async () => null,
    openExternal() {},
    notify: async () => {},
    restart: async () => {},
    storage,
    fetch: labFetch(),
  }

  const history = createMemoryHistory()

  history.set({ value: tabHref(tabs[1]!), replace: true, scroll: false })

  return (
    <MemoryRouter history={history}>
      <Route
        path="*all"
        component={() => (
          <DialogLabRuntime platform={platform}>
            <Surface position={props.position} width={props.width} />
          </DialogLabRuntime>
        )}
      />
    </MemoryRouter>
  )
}

function Surface(props: { position: "top" | "side"; width: number }) {
  const route = createRouteTabSync()

  const global = useGlobal()

  createEffect(
    on(route.currentTab, (current) => {
      if (current?.type === "session") global.serverCtx(server)?.notification.session.markRead(current.sessionId)
    }),
  )

  return (
    <PinsProvider currentTab={route.currentTab}>
      <Show
        when={props.position === "side"}
        fallback={
          <div
            class="flex h-12 max-w-full min-w-0 flex-row items-center gap-1.5 overflow-hidden rounded-md bg-v2-background-bg-deep px-2"
            style={{ width: `${props.width}px` }}
          >
            <NavigationTabs position="top" currentTab={route.currentTab()} />
          </div>
        }
      >
        <div
          data-slot="vertical-tabs-sidebar"
          class="flex h-[440px] max-w-full flex-col rounded-md bg-v2-background-bg-deep p-2"
          style={{ width: `${props.width}px` }}
        >
          <NavigationTabs position="side" currentTab={route.currentTab()} />
        </div>
      </Show>
    </PinsProvider>
  )
}

type Args = { width: number }

export default {
  title: "App/Navigation/Tabs",
  id: "app-navigation-tabs",
  args: { width: 280 },
  argTypes: { width: { control: { type: "range", min: 200, max: 1440, step: 8 } } },
}

export const SideTabs = { render: (args: Args) => <TabsLab position="side" width={args.width} /> }

export const SideTabsCollapsed = { render: (args: Args) => <TabsLab position="side" width={args.width} collapsed /> }

export const TopTabs = { args: { width: 1100 }, render: (args: Args) => <TabsLab position="top" width={args.width} /> }

export const TopTabsCollapsed = {
  args: { width: 1100 },
  render: (args: Args) => <TabsLab position="top" width={args.width} collapsed />,
}
