import { createMemo, createSignal } from "solid-js"
import type { ConfigFlag } from "@opencode/schema/config/flag"
import { useConfig, useNewDesigns } from "../config"
import { flagEnabled, flagState } from "../config/flag"
import { useTuiApp } from "../context/runtime"
import { DIALOG_LIST_INSET } from "../ui/dialog"
import { DialogSelect } from "../ui/dialog-select"
import { useTheme } from "../context/theme"
import { useToast } from "../ui/toast"

type Experiment = {
  id: string
  title: string
  description: string
  /** Whether the experiment is on when the config does not set it. */
  default?: boolean
  /**
   * The feature flag the entry switches, whose id is its key in the TUI config. A flag is on by default in local and
   * dev builds, so the entry shows its resolved value rather than only the config's.
   */
  flag?: ConfigFlag.Key
}

// In-flight features anyone can opt into. Each entry is temporary: an
// experiment either graduates (delete the entry, make the behavior
// unconditional) or dies (delete the entry and the branch it gated).
export const experiments: Experiment[] = [
  {
    id: "new-designs",
    title: "New designs",
    description: "Preview the new TUI designs",
    default: true,
  },
  {
    id: "client-mcp",
    title: "TUI tools",
    description: "Let the agent open terminals in this TUI (requires server support)",
  },
  {
    id: "session-find",
    title: "Find in session",
    description: "Search the open session's messages with /find or <leader>f",
  },
  {
    id: "compaction_fold",
    title: "Fold compactions",
    description: "Show a finished compaction as one line that opens its summary",
  },
  {
    id: "terminal-results",
    title: "Terminal result badges",
    description: "Report unread completions and errors to terminals that support OSC 7501",
  },
  {
    id: "rich_media",
    title: "Rich media",
    description: "Inline video, a fullscreen media viewer and picture-in-picture",
    flag: "rich_media",
  },
  {
    id: "revert_keep_files",
    title: "Revert (keep files)",
    description: "Add a message action to undo messages without changing files",
    flag: "revert_keep_files",
  },
]

export function DialogExperiments() {
  const config = useConfig()
  const app = useTuiApp()
  const newDesigns = useNewDesigns()
  const theme = useTheme()
  const toast = useToast()
  const [selected, setSelected] = createSignal<Experiment>()
  const [saving, setSaving] = createSignal(false)

  const enabled = (experiment: Experiment) =>
    experiment.flag
      ? flagEnabled(experiment.flag, config.data.experimental, app.channel)
      : (config.data.experimental?.[experiment.id] ?? experiment.default ?? false) === true

  const options = createMemo(() =>
    experiments.map((experiment) => ({
      title: experiment.title,
      searchText: experiment.description,
      footer: enabled(experiment) ? "on" : "off",
      value: experiment,
    })),
  )

  // All experiments are booleans, so either direction toggles.
  async function change(experiment = selected()) {
    if (saving()) return
    if (!experiment) return
    if (experiment.flag && flagState(experiment.flag, config.data.experimental, app.channel).source === "env")
      return toast.show({
        message: `OPENCODE_FLAGS sets ${experiment.title}, so this setting cannot change it`,
        variant: "warning",
      })
    const next = !enabled(experiment)
    setSaving(true)
    await config
      .update((draft) => {
        if (!draft.experimental || typeof draft.experimental !== "object") draft.experimental = {}
        draft.experimental[experiment.id] = next
      })
      .catch(toast.error)
      .finally(() => setSaving(false))
  }

  return (
    <DialogSelect
      title="Experiments"
      options={options()}
      renderFilter={experiments.length > 0}
      onMove={(option) => setSelected(option.value)}
      onSelect={(option) => void change(option.value)}
      emptyView={
        <box paddingLeft={DIALOG_LIST_INSET} paddingRight={DIALOG_LIST_INSET}>
          <text fg={theme.text.muted}>No experiments available</text>
        </box>
      }
      footerHints={experiments.length > 0 && !newDesigns() ? [{ title: "change", label: "←/→" }] : []}
      bindings={
        experiments.length > 0
          ? [
              {
                bind: "left",
                title: "Previous value",
                group: "Experiments",
                run: () => void change(),
              },
              {
                bind: "right",
                title: "Next value",
                group: "Experiments",
                run: () => void change(),
              },
            ]
          : []
      }
    />
  )
}
