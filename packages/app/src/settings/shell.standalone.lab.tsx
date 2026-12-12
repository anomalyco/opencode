import type { UsageLimitsInfo } from "@opencode/client/promise"
import { createMemoryHistory, MemoryRouter, Route } from "@solidjs/router"
import { DialogLabRuntime, LAB_LOCKED_SERVER, LAB_SERVER } from "@/lab/dialog-runtime"
import { ServerConnection } from "@/runtime/server/registry"
import { onMount } from "solid-js"
import { useSettings } from "@/settings/model"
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
  usage?: UsageLimitsInfo
  flags?: string[]
  flagsPending?: boolean
  arm?: "on" | "off"
  desktop?: boolean
  firstRun?: boolean
}) {
  const history = createMemoryHistory()

  const query = new URLSearchParams({ tab: props.tab })

  if (props.subtab) query.set("subtab", props.subtab)

  if (props.locked) query.set("server", ServerConnection.key(LAB_LOCKED_SERVER))
  history.set({ value: `/settings?${query}`, replace: true, scroll: false })

  return (
    <DialogLabRuntime
      servers={props.locked ? [LAB_SERVER, LAB_LOCKED_SERVER] : undefined}
      integrations={props.usage ? [goIntegration] : undefined}
      usageLimits={props.usage}
      flags={props.flags}
      flagsPending={props.flagsPending}
      arm={props.arm}
      desktop={props.desktop}
      firstRun={props.firstRun}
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
          <Route
            path="*all"
            component={() => {
              const settings = useSettings()
              onMount(() => {
                if (props.tab === "roles") settings.general.setModelRoles(true)
              })

              return <SettingsScreen />
            }}
          />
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

export const Roles = {
  render: () => <SettingsLab tab="roles" />,
}

export const Plugins = {
  render: () => <SettingsLab tab="extensions" subtab="plugins" />,
}

/** Nothing connected yet: on Desktop, OpenCode Go is listed first under Popular. */
export const ProvidersGoListed = {
  args: { killed: false, flagsPending: false, arm: "on", desktop: true },
  render: (args: { killed: boolean; flagsPending: boolean; arm: "on" | "off"; desktop: boolean }) => (
    <SettingsLab
      tab="providers"
      firstRun
      flags={args.killed ? ["desktop_go_onboarding_kill"] : []}
      flagsPending={args.flagsPending}
      arm={args.arm}
      desktop={args.desktop}
    />
  ),
}

export const UnavailableServer = { render: () => <SettingsLab tab="providers" locked /> }

/** The Go allowance on the connected OpenCode Go row. */
export const ProvidersGoUsage = {
  render: () => <SettingsLab tab="providers" usage={goUsage([35, 62, 41])} />,
}

export const ProvidersGoLimited = {
  render: () => <SettingsLab tab="providers" usage={goUsage([100, 78, 52], true)} />,
}

/** A Go connection whose workspace reports no allowance leaves the row unchanged. */
export const ProvidersGoNoAllowance = {
  render: () => <SettingsLab tab="providers" usage={{ ...goUsage([35, 62, 41]), go: undefined }} />,
}
