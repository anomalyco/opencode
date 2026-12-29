import plugin from "@opencode/plugin"
import ui from "@opencode/ui"
import {
  formatBranchTooltip,
  summarizeBranchDiff,
  type BranchDiffStats,
} from "./branch_diff.ts"

const ACTIONS = [
  { command: "commit", label: "Commit" },
  { command: "push", label: "Push" },
  { command: "create-pr", label: "Create PR" },
] as const

type Action = (typeof ACTIONS)[number]
type ModelPreference = Pick<ModelEntry, "providerId" | "modelId">

const MODEL_SETTING = {
  id: "git-actions-model",
  title: "Git actions model",
  description: "Before a Git action, switch the open session to this model. Saved separately for each server.",
}

function modelKey(model: ModelPreference): string {
  return JSON.stringify([model.providerId, model.modelId])
}

const DIFF_DEBOUNCE_SECONDS = 0.4

const SECTION_STYLE = Object.freeze({ w: "full" as const, px: 8, py: 6, gap: 6 })
const HEADER_TEXT = Object.freeze({ size: 12, color: "text-weak" as const })
const BUTTON_ROW = Object.freeze({ w: "full" as const, gap: 6 })
const STATS_ROW = Object.freeze({ w: "full" as const, align: "center" as const, gap: 6 })
const BRANCH_TEXT = Object.freeze({ size: 11, color: "text-weak" as const, truncate: true, shrink: true })
const COUNTS_ROW = Object.freeze({ align: "center" as const, gap: 6 })
const ADDED_TEXT = Object.freeze({ size: 11, color: "status-success" as const, tabular: true, noWrap: true })
const REMOVED_TEXT = Object.freeze({ size: 11, color: "status-danger" as const, tabular: true, noWrap: true })

export default plugin.defineWindow((ctx) => {
  const Server = ctx.GetService("Server")
  const Sessions = ctx.GetService("Sessions")
  const Diff = ctx.GetService("Diff")
  const Toast = ctx.GetService("Toast")
  const Models = ctx.GetService("Models")
  const Servers = ctx.GetService("Servers")
  const Composer = ctx.GetService("Composer")
  const modelPreferences = ctx.GetService("Store").Value<Record<string, ModelPreference>>("commandModels", {})
  const changed = ctx.CreateSignal()

  ctx.AddSettingsPage({
    id: "git-actions-preferences",
    page: "general",
    title: "Git actions",
    entries: [MODEL_SETTING],
    render: () => {
      const server = Servers.Current()
      const saved = server ? modelPreferences.Get()[server] : undefined
      const models = server ? Models.List(true) : []
      const options = models.map((model) => ({
        value: modelKey(model),
        label: `${model.name} (${model.providerName || model.providerId})`,
      })).sort((a, b) => a.label.localeCompare(b.label))

      return ui.settingsList({ title: "Git actions" }, [
        ui.settingsRow(MODEL_SETTING, ui.select({
          key: "git-actions-model-picker",
          label: MODEL_SETTING.title,
          value: saved ? modelKey(saved) : "",
          placeholder: "Selected model unavailable",
          options: [{ value: "", label: "Use composer model" }, ...options],
          disabled: !server || (models.length === 0 && !saved),
          onChange: (event) => {
            if (!server || Servers.Current() !== server || typeof event.value !== "string") return
            const preferences = { ...modelPreferences.Get() }
            if (event.value === "") {
              delete preferences[server]
              modelPreferences.Set(preferences)
              return
            }
            const selected = Models.List(true).find((model) => modelKey(model) === event.value)
            if (selected) {
              modelPreferences.Set({
                ...preferences,
                [server]: { providerId: selected.providerId, modelId: selected.modelId },
              })
            }
          },
        })),
      ])
    },
  })

  let submitting: Action["command"] | null = null
  let disposed = false
  let activeTarget = ""
  let stats: BranchDiffStats | null = null
  let diffAttempt = 0
  let diffDebounce: TaskHandle | null = null

  function targetKey(serverId: string | undefined, directory: string): string {
    return directory ? `${serverId ?? ""}:${directory}` : ""
  }

  function refreshBranchStats(directory: string, serverId: string | undefined, immediate: boolean) {
    if (disposed) return
    if (diffDebounce) {
      task.cancel(diffDebounce)
      diffDebounce = null
    }
    if (!directory || !Server.IsLive()) {
      if (stats !== null) {
        stats = null
        changed.Fire()
      }
      return
    }
    const reqKey = targetKey(serverId, directory)
    const startFetch = () => {
      diffDebounce = null
      if (disposed || !Server.IsLive()) return
      const attempt = ++diffAttempt
      const opts = serverId ? { server: serverId, directory, timeout: 15 } : { directory, timeout: 15 }
      task.spawn(async () => {
        const [vcsRes, diffRes] = await Promise.all([
          Server.RequestAsync("GET", "/api/vcs", undefined, opts),
          Server.RequestAsync("GET", "/api/vcs/diff?mode=branch&context=0", undefined, opts),
        ])
        if (disposed || attempt !== diffAttempt) return
        if (!vcsRes.ok || !diffRes.ok) {
          if (reqKey !== activeTarget || stats !== null) {
            stats = null
            changed.Fire()
          }
          return
        }
        stats = summarizeBranchDiff(vcsRes.json, diffRes.json)
        changed.Fire()
      })
    }
    if (immediate) {
      startFetch()
    } else {
      diffDebounce = task.delay(DIFF_DEBOUNCE_SECONDS, startFetch)
    }
  }

  function syncTarget(serverId: string | undefined, nextDirectory: string, immediate: boolean) {
    const nextKey = targetKey(serverId, nextDirectory)
    if (nextKey !== activeTarget) {
      activeTarget = nextKey
      stats = null
      refreshBranchStats(nextDirectory, serverId, true)
      return
    }
    if (nextDirectory) {
      refreshBranchStats(nextDirectory, serverId, immediate)
    }
  }

  Sessions.RoutedChanged.Connect((session) => {
    syncTarget(session?.serverId, session?.directory ?? "", true)
    changed.Fire()
  })
  Sessions.Changed.Connect((session) => {
    const routed = Sessions.Routed()
    if (routed && session.id === routed.id && session.serverId === routed.serverId && !session.busy) {
      refreshBranchStats(routed.directory, routed.serverId, false)
    }
  })
  Diff.Changed.Connect(() => {
    const routed = Sessions.Routed()
    if (routed?.directory) refreshBranchStats(routed.directory, routed.serverId, false)
  })
  Server.Connected.Connect((connected) => {
    if (connected) {
      const routed = Sessions.Routed()
      if (routed?.directory) refreshBranchStats(routed.directory, routed.serverId, true)
    } else if (stats !== null) {
      stats = null
      changed.Fire()
    }
  })
  ctx.Disposing.Connect(() => {
    disposed = true
    if (diffDebounce) {
      task.cancel(diffDebounce)
      diffDebounce = null
    }
  })

  async function run(action: Action, target: Session | null) {
    if (disposed || submitting !== null || !target || !Server.CanWrite()) return
    const routed = Sessions.Routed()
    if (!routed || routed.busy || !routed.directory ||
        routed.id !== target.id || routed.serverId !== target.serverId || routed.directory !== target.directory) return

    const saved = modelPreferences.Get()[routed.serverId]
    if (saved && !Models.List(true).some((model) => modelKey(model) === modelKey(saved))) {
      Toast.Error("Git actions model unavailable", "Choose an enabled model in Settings → Preferences → Git actions.")
      return
    }
    const model = saved ? { ...saved, variant: undefined } : Composer.Model()
    const options = { server: routed.serverId, directory: routed.directory, timeout: 30 }
    const path = `/api/session/${Server.EncodeUri(routed.id)}`
    submitting = action.command
    changed.Fire()
    try {
      const variant = model?.variant === "default" ? undefined : model?.variant
      if (model && (model.providerId !== routed.providerId || model.modelId !== routed.modelId ||
          (variant || "") !== (routed.variant || ""))) {
        const switched = await Server.RequestAsync<{ message?: string }>(
          "POST", `${path}/model`,
          { model: { id: model.modelId, providerID: model.providerId, ...(variant ? { variant } : {}) } },
          options,
        )
        if (!switched.ok) {
          const message = switched.json?.message
          throw new Error(typeof message === "string" ? message : switched.error ?? `Could not select the model (HTTP ${switched.status})`)
        }
        if (disposed) return
      }
      const result = await Server.RequestAsync<{ message?: string }>(
        "POST",
        `${path}/command`,
        { name: action.command, text: "", delivery: "queue" },
        options,
      )
      if (!result.ok && !disposed) {
        const message = result.json?.message
        Toast.Error(`${action.label} failed to start`,
          typeof message === "string" ? message : result.error ?? `HTTP ${result.status}`)
      }
    } catch (error) {
      if (!disposed) Toast.Error(`${action.label} failed to start`, error instanceof Error ? error.message : String(error))
    } finally {
      submitting = null
      if (!disposed) changed.Fire()
    }
  }

  // Kick off initial read if a session is already routed at setup time.
  const initialSession = Sessions.Routed()
  if (initialSession?.directory) {
    syncTarget(initialSession.serverId, initialSession.directory, true)
  }

  ctx.AddSlot({
    id: "buttons",
    at: "sidebar.section",
    render: (view, props) => {
      const routed = Sessions.Routed()
      const directory = routed?.directory ?? props.directory ?? ""
      const serverId = routed?.serverId ?? props.server
      if (targetKey(serverId, directory) !== activeTarget) {
        const nextServer = serverId
        const nextDir = directory
        task.defer(() => syncTarget(nextServer, nextDir, true))
      }
      const unavailable = !routed?.directory ? "Open a session to run Git actions."
        : !Server.CanWrite() ? "This session cannot send commands."
        : routed.busy ? "Wait for the current turn to finish."
        : ""
      const statsKey = stats ? `${stats.branch}:${stats.added}:${stats.removed}:${stats.files}` : "none"
      const key = `${targetKey(serverId, directory)}:${routed?.id ?? ""}:${unavailable}:${submitting ?? ""}:${statsKey}:${changed.Version()}`
      return view.Memo("git-actions", key, () => {
        const children = [
          ui.text("Git", HEADER_TEXT),
          ui.row(
            BUTTON_ROW,
            ACTIONS.map((action) =>
              ui.button({
                key: `git-action-${action.command}`,
                text: action.label,
                size: "small",
                help: unavailable || `Run /${action.command} in this session`,
                loading: submitting === action.command,
                disabled: unavailable !== "" || submitting !== null,
                onPress: view.Handler(() => {
                  task.spawn(() => run(action, routed))
                }),
              }),
            ),
          ),
        ]
        if (stats) {
          children.push(
            ui.row(STATS_ROW, { help: formatBranchTooltip(stats) }, [
              ui.text(stats.branch, BRANCH_TEXT),
              ui.spacer(),
              ui.row(COUNTS_ROW, [
                ui.text(`+${stats.added}`, ADDED_TEXT),
                ui.text(`-${stats.removed}`, REMOVED_TEXT),
              ]),
            ]),
          )
        }
        return ui.col(SECTION_STYLE, children)
      })
    },
  })
})
