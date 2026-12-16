import { createMemo, createSignal, For, Show, createEffect, on, onCleanup } from "solid-js"
import { createStore } from "solid-js/store"
import { TextAttributes, ScrollBoxRenderable } from "@opentui/core"
import { useData } from "../../../context/data"
import { useClient } from "../../../context/client"
import { useTheme } from "../../../context/theme"
import { Keymap } from "../../../context/keymap"
import { useMediaJobs } from "../../../config/flag"
import { Locale } from "../../../util/locale"
import { jobLabel, jobProgress, listedJobs } from "../../../util/session"
import { useComposerTab } from "./context"

export function JobsTab(props: { sessionID: string }) {
  const data = useData()
  const client = useClient()
  const theme = useTheme()
  const composer = useComposerTab()
  const shortcuts = Keymap.useShortcuts()
  const mediaJobs = useMediaJobs()

  // Jobs show for the main session only, like desktop.
  const runningJobs = createMemo(() =>
    data.session.get(props.sessionID)?.parentID
      ? []
      : listedJobs(data.job.list(props.sessionID), props.sessionID, mediaJobs()),
  )
  // A list of scripts alone keeps the Scripts name and rows; one with an image or a video names every row's kind.
  const mixed = createMemo(() => runningJobs().some((job) => job.kind !== "codemode"))
  // Labels scan the transcript, so only while the tab shows.
  const entries = createMemo(() => {
    if (!composer.active("jobs")) return []
    const messages = data.session.message.list(props.sessionID)
    return runningJobs().map((job) => ({
      id: job.id,
      ...jobLabel(messages, job),
      progress: jobProgress(job.progress),
      started: job.time.started,
    }))
  })

  const [store, setStore] = createStore({ selected: 0 })
  const [now, setNow] = createSignal(Date.now())
  let scroll: ScrollBoxRenderable | undefined

  createEffect(() => {
    const count = runningJobs().length
    if (store.selected >= count) setStore("selected", Math.max(0, count - 1))
  })

  createEffect(() => {
    if (!composer.active("jobs")) return
    setNow(Date.now())
    const timer = setInterval(() => setNow(Date.now()), 1_000)
    onCleanup(() => clearInterval(timer))
  })

  createEffect(() => {
    if (!scroll || scroll.isDestroyed) return
    const target = scroll.getChildren()[store.selected]
    if (!target) return
    const y = target.y - scroll.y
    if (y >= scroll.height || y < 0) {
      const center = Math.floor(scroll.height / 2)
      scroll.scrollBy(y - center)
    }
  })

  createEffect(
    on(
      () => runningJobs().length > 0,
      (running) => {
        if (!running) return
        onCleanup(
          composer.register({
            id: "jobs",
            // A getter, so the tab renames in place when a media job joins or leaves the scripts.
            get label() {
              return mixed() ? "Jobs" : "Scripts"
            },
            hints: () =>
              runningJobs()[store.selected]
                ? [{ label: "cancel", shortcut: shortcuts.get("composer.script.cancel") ?? "" }]
                : [],
          }),
        )
      },
    ),
  )

  Keymap.createLayer(() => ({
    mode: "composer",
    enabled: () => composer.active("jobs"),
    priority: 1,
    commands: [
      {
        id: "composer.script.up",
        title: "Previous script",
        group: "Composer",
        run() {
          if (store.selected === 0) {
            composer.close()
            return
          }
          setStore("selected", (prev) => prev - 1)
        },
      },
      {
        id: "composer.script.down",
        title: "Next script",
        group: "Composer",
        run() {
          const count = runningJobs().length
          if (count === 0) return
          setStore("selected", (prev) => (prev + 1) % count)
        },
      },
      {
        id: "composer.script.cancel",
        title: "Cancel script",
        group: "Composer",
        run() {
          const job = runningJobs()[store.selected]
          if (job) void client.api.experimental.job.cancel({ id: job.id })
        },
      },
    ],
  }))

  return (
    <Show when={composer.active("jobs")}>
      <scrollbox scrollbarOptions={{ visible: false }} maxHeight={5} ref={(r: ScrollBoxRenderable) => (scroll = r)}>
        <For each={entries()}>
          {(entry, index) => {
            const active = createMemo(() => index() === store.selected)
            const secondary = createMemo(() => (active() ? theme.text.action.primary.focused : theme.text.muted))
            const elapsed = createMemo(() => {
              const ms = Math.max(0, now() - entry.started)
              return ms < 60_000 ? `${Math.floor(ms / 1000)}s` : Locale.duration(ms)
            })
            return (
              <box
                flexDirection="row"
                gap={1}
                paddingLeft={1}
                paddingRight={1}
                backgroundColor={
                  active() ? theme.background.action.primary.focused : theme.background.action.primary.base
                }
                onMouseMove={() => setStore("selected", index())}
              >
                <Show when={mixed()}>
                  <text fg={secondary()} wrapMode="none" flexShrink={0}>
                    {entry.kind.padEnd(6)}
                  </text>
                </Show>
                <box flexGrow={1} minWidth={0} flexDirection="row">
                  <text
                    fg={active() ? theme.text.action.primary.focused : theme.text.action.primary.base}
                    attributes={active() ? TextAttributes.BOLD : undefined}
                    wrapMode="none"
                    truncate
                  >
                    {entry.title}
                    <Show when={entry.detail}>
                      <span style={{ fg: secondary() }}> {entry.detail}</span>
                    </Show>
                  </text>
                </box>
                <Show when={entry.progress}>
                  <text fg={secondary()} wrapMode="none" flexShrink={0}>
                    {entry.progress}
                  </text>
                </Show>
                <text fg={secondary()} wrapMode="none" flexShrink={0}>
                  {elapsed()}
                </text>
              </box>
            )
          }}
        </For>
      </scrollbox>
    </Show>
  )
}
