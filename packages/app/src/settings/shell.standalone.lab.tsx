import type { UsageLimitsInfo } from "@opencode/client/promise"
import { createMemoryHistory, MemoryRouter, Route } from "@solidjs/router"
import { DialogLabRuntime, LAB_LOCKED_SERVER, LAB_SERVER } from "@/lab/dialog-runtime"
import { ServerConnection } from "@/runtime/server/registry"
import { SettingsScreen } from "@/settings/shell"
import { SettingsSurfaceProvider, type SettingsRootTab } from "@/settings/surface"
import { LayoutProvider } from "@/shell/state/layout"

// A Go subscription signed in to OpenCode Go, its windows resetting in 2 hours, 4 days and 18 days.
const goIntegration = {
  id: "opencode-go",
  name: "OpenCode Go",
  methods: [{ type: "oauth" as const, id: "go", label: "Sign in with OpenCode" }],
  connections: [{ type: "credential" as const, id: "cred_go", method: "oauth" as const, label: "Personal" }],
}

const goUsage = (percents: [number, number, number], limited = false): UsageLimitsInfo => {
  const now = Date.now()

  const window = (percent: number, hours: number) => ({
    percent,
    limited: limited && percent >= 100,
    resetsAt: now + hours * 3_600_000,
  })

  return {
    workspace: { id: "wrk_lab", name: "Personal", usageURL: "https://opencode.ai/workspace/wrk_lab/usage" },
    go: { rolling: window(percents[0], 2), weekly: window(percents[1], 96), monthly: window(percents[2], 432) },
    budgets: [],
  }
}

function SettingsLab(props: {
  tab: SettingsRootTab
  subtab?: string
  locked?: boolean
  go?: { usage: UsageLimitsInfo; flag: boolean }
}) {
  const history = createMemoryHistory()

  const query = new URLSearchParams({ tab: props.tab })

  if (props.subtab) query.set("subtab", props.subtab)

  if (props.locked) query.set("server", ServerConnection.key(LAB_LOCKED_SERVER))
  history.set({ value: `/settings?${query}`, replace: true, scroll: false })

  return (
    <DialogLabRuntime
      servers={props.locked ? [LAB_SERVER, LAB_LOCKED_SERVER] : undefined}
      integrations={props.go ? [goIntegration] : undefined}
      usageLimits={props.go?.usage}
      flags={props.go ? { go_usage: props.go.flag } : undefined}
    >
      <div class="h-full min-h-[640px] w-full overflow-hidden bg-v2-background-bg-base">
        <MemoryRouter
          history={history}
          root={(rootProps) => (
            <LayoutProvider open={() => undefined}>
              <SettingsSurfaceProvider>{rootProps.children}</SettingsSurfaceProvider>
            </LayoutProvider>
          )}
        >
          <Route path="*all" component={SettingsScreen} />
        </MemoryRouter>
      </div>
    </DialogLabRuntime>
  )
}

export default {
  title: "App/Dialogs/Settings",
  id: "app-dialog-settings",
  parameters: {
    layout: "fullscreen",
  },
}

export const Preferences = {
  render: () => <SettingsLab tab="general" />,
}

export const Providers = {
  render: () => <SettingsLab tab="providers" />,
}

export const Models = {
  render: () => <SettingsLab tab="models" />,
}

export const Plugins = {
  render: () => <SettingsLab tab="extensions" subtab="plugins" />,
}

export const UnavailableServer = { render: () => <SettingsLab tab="providers" locked /> }

/** The `go_usage` flag shows the Go allowance on the connected OpenCode Go row. */
export const ProvidersGoUsage = {
  render: () => <SettingsLab tab="providers" go={{ usage: goUsage([35, 62, 41]), flag: true }} />,
}

export const ProvidersGoLimited = {
  render: () => <SettingsLab tab="providers" go={{ usage: goUsage([100, 78, 52], true), flag: true }} />,
}

/** Without the flag, as in releases, the row is unchanged. */
export const ProvidersGoFlagOff = {
  render: () => <SettingsLab tab="providers" go={{ usage: goUsage([35, 62, 41]), flag: false }} />,
}
