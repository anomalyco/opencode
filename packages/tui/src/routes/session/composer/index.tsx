import { createEffect, createMemo, For, onCleanup, Show } from "solid-js"
import { TextAttributes } from "@opentui/core"
import { useTheme } from "../../../context/theme"
import { useData } from "../../../context/data"
import { SplitBorder } from "../../../ui/border"
import { Keymap } from "../../../context/keymap"
import { SubagentsTab } from "./subagents-tab"
import { ShellTab } from "./shell-tab"
import { JobsTab } from "./jobs-tab"
import { TerminalsTab } from "./terminals-tab"
import { ComposerContext } from "./context"
import { createComposerTabs } from "./tabs"
import { PromptMetadataRow } from "../../../component/prompt/metadata"
import { Locale } from "../../../util/locale"
import { normalizeModelVariant } from "../../../model-preference"

export type ComposerProps = {
  sessionID: string
  open: boolean
  defaultTab?: string
  onClose?: () => void
  terminals?: boolean
  visibleTerminalID?: string
}

export function Composer(props: ComposerProps) {
  const theme = useTheme()
  const data = useData()

  const tabs = createComposerTabs({ open: () => props.open, defaultTab: () => props.defaultTab })
  const tabList = tabs.list
  const activeTab = createMemo(() => tabList().find((t) => t.id === tabs.active()))
  const footerHints = createMemo(() => activeTab()?.hints?.() ?? [])
  const childModel = createMemo(() => {
    if (!props.open) return
    const session = data.session.get(props.sessionID)
    if (!session?.parentID || !session.model) return
    const selected = session.model
    const model = data.location.model
      .list(session.location)
      ?.find((item) => item.providerID === selected.providerID && item.id === selected.id)
    const provider = data.location.provider.list(session.location)?.find((item) => item.id === selected.providerID)
    return {
      agent: session.agent ? Locale.titlecase(session.agent) : "Subagent",
      model: model?.name ?? `${selected.id} (unavailable)`,
      provider: provider?.name ?? selected.providerID,
      variant: normalizeModelVariant(selected.variant),
    }
  })

  function close() {
    props.onClose?.()
  }

  const ctx = {
    register: tabs.register,
    active(id: string) {
      return props.open && tabs.active() === id
    },
    close,
  }

  const keymap = Keymap.use()
  createEffect(() => {
    if (!props.open) return
    const popMode = keymap.mode.push("composer")
    onCleanup(popMode)
  })

  const switchTab = (dir: number) => {
    const list = tabList()
    if (list.length <= 1) return
    const idx = list.findIndex((t) => t.id === tabs.active())
    tabs.setActive(list[(idx + dir + list.length) % list.length].id)
  }

  Keymap.createLayer(() => ({
    mode: "composer",
    enabled: () => props.open,
    priority: 1,
    commands: [
      { bind: "left", title: "Previous tab", group: "Composer", run: () => switchTab(-1) },
      { bind: "right", title: "Next tab", group: "Composer", run: () => switchTab(1) },
      { bind: "escape", title: "Close composer", group: "Composer", run: close },
      { bind: "ctrl+c", title: "Close composer", group: "Composer", run: close },
    ],
  }))

  return (
    <ComposerContext.Provider value={ctx}>
      <box flexShrink={0} visible={props.open}>
        <box
          {...SplitBorder}
          border={["left"]}
          borderColor={theme.border.base}
          backgroundColor={theme.background.raised.base}
          paddingLeft={1}
          paddingRight={2}
          paddingTop={1}
          paddingBottom={1}
        >
          <box gap={1}>
            <box flexDirection="row" justifyContent="space-between" paddingLeft={1}>
              <Show
                when={tabList().length > 1}
                fallback={
                  <text fg={theme.text.base} attributes={TextAttributes.BOLD}>
                    {tabList()[0]?.label ?? ""}
                  </text>
                }
              >
                <box flexDirection="row" gap={2}>
                  <For each={tabList()}>
                    {(t) => {
                      const isActive = createMemo(() => tabs.active() === t.id)
                      return (
                        <text
                          fg={isActive() ? theme.text.base : theme.text.muted}
                          attributes={isActive() ? TextAttributes.BOLD : undefined}
                          onMouseUp={() => tabs.setActive(t.id)}
                        >
                          {t.label}
                        </text>
                      )
                    }}
                  </For>
                </box>
              </Show>
              <text fg={theme.text.muted} onMouseUp={close}>
                esc
              </text>
            </box>
            <SubagentsTab sessionID={props.sessionID} />
            <ShellTab sessionID={props.sessionID} />
            <JobsTab sessionID={props.sessionID} />
            <Show when={props.terminals}>
              <TerminalsTab sessionID={props.sessionID} visibleTerminalID={props.visibleTerminalID} />
            </Show>
            <box flexDirection="row" gap={2} paddingLeft={1} flexShrink={0}>
              <For each={footerHints()}>
                {(hint) => (
                  <text>
                    <span style={{ fg: theme.text.base }}>
                      <b>{hint.label}</b>{" "}
                    </span>
                    <span style={{ fg: theme.text.muted }}>{hint.shortcut}</span>
                  </text>
                )}
              </For>
              <Show when={tabList().length > 1}>
                <text>
                  <span style={{ fg: theme.text.base }}>
                    <b>tabs</b>{" "}
                  </span>
                  <span style={{ fg: theme.text.muted }}>←/→</span>
                </text>
              </Show>
            </box>
            <Show when={childModel()}>
              {(model) => (
                <box paddingLeft={1} flexShrink={0} minWidth={0}>
                  <PromptMetadataRow
                    mode="normal"
                    agent={model().agent}
                    auto={false}
                    model={model().model}
                    provider={model().provider}
                    variant={model().variant}
                    muted={false}
                    highlight={theme.text.base}
                    agentAlpha={1}
                    modelAlpha={1}
                    variantAlpha={1}
                  />
                </box>
              )}
            </Show>
          </box>
        </box>
      </box>
    </ComposerContext.Provider>
  )
}
