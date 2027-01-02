import { createEffect, createMemo, createSignal, For, on, Show } from "solid-js"
import { Keymap } from "../context/keymap"
import { useTheme } from "../context/theme"
import { DIALOG_LIST_INSET } from "../ui/dialog"

export type ModelProviderOption = {
  id: string
  name: string
}

export const MODEL_PROVIDER_FILTER_MAX_VISIBLE = 6

/** Rows the provider filter takes above the list, including the blank row below it. */
export function modelProviderFilterHeight(open: boolean, providerCount: number) {
  const panel = open ? Math.min(providerCount + 1, MODEL_PROVIDER_FILTER_MAX_VISIBLE) : 0
  return 2 + panel
}

type ProviderFilterRow = {
  id?: string
  name: string
}

/**
 * Multi-select provider dropdown for the model picker. An empty selection means every provider, so checking one
 * provider narrows the list to it and checking several narrows it to their models.
 */
export function ModelProviderFilter(props: {
  providers: readonly ModelProviderOption[]
  selected: ReadonlySet<string>
  open: boolean
  onOpenChange: (open: boolean) => void
  onChange: (selected: ReadonlySet<string>) => void
}) {
  const theme = useTheme().surface("dialog")
  const shortcuts = Keymap.useShortcuts()
  const [active, setActive] = createSignal(0)

  const rows = createMemo<ProviderFilterRow[]>(() => [
    { name: "All providers" },
    ...props.providers.map((provider) => ({ id: provider.id, name: provider.name })),
  ])

  const windowStart = createMemo(() => {
    const count = rows().length
    if (count <= MODEL_PROVIDER_FILTER_MAX_VISIBLE) return 0
    const half = Math.floor(MODEL_PROVIDER_FILTER_MAX_VISIBLE / 2)
    return Math.min(Math.max(0, active() - half), count - MODEL_PROVIDER_FILTER_MAX_VISIBLE)
  })

  const visibleRows = createMemo(() =>
    rows().slice(windowStart(), windowStart() + MODEL_PROVIDER_FILTER_MAX_VISIBLE),
  )

  createEffect(
    on(
      () => props.open,
      (open) => {
        if (!open) return
        const firstSelected = rows().findIndex((row) => row.id !== undefined && props.selected.has(row.id))
        setActive(firstSelected >= 0 ? firstSelected : 0)
      },
      { defer: true },
    ),
  )

  const summary = () => {
    if (props.selected.size === 0) return "All providers"
    const names = props.providers.filter((provider) => props.selected.has(provider.id)).map((provider) => provider.name)
    const count = names.length || props.selected.size
    return count === 1 ? (names[0] ?? [...props.selected][0] ?? "1 provider") : `${count} providers`
  }

  const hint = () => {
    if (!props.open) return shortcuts.get("model.dialog.filter") ?? ""
    if (rows().length <= MODEL_PROVIDER_FILTER_MAX_VISIBLE) return "esc close"
    const end = Math.min(windowStart() + MODEL_PROVIDER_FILTER_MAX_VISIBLE, rows().length)
    return `${windowStart() + 1}-${end}/${rows().length} · esc close`
  }

  const toggle = (row: ProviderFilterRow) => {
    if (row.id === undefined) {
      props.onChange(new Set())
      return
    }
    const next = new Set(props.selected)
    if (next.has(row.id)) next.delete(row.id)
    else next.add(row.id)
    props.onChange(next)
  }

  const toggleActive = () => {
    const row = rows()[active()]
    if (row) toggle(row)
  }

  const move = (delta: number) => {
    const count = rows().length
    if (count === 0) return
    setActive((current) => (current + delta + count) % count)
  }

  Keymap.createLayer(() => ({
    mode: "modal",
    priority: props.open ? 1 : 0,
    commands: [
      {
        id: "model.dialog.filter",
        title: props.open ? "Close provider filter" : "Filter models by provider",
        group: "Dialog",
        run: () => {
          props.onOpenChange(!props.open)
        },
      },
      ...(props.open
        ? [
            { bind: "up", title: "Previous provider", group: "Dialog", run: () => move(-1) },
            { bind: "down", title: "Next provider", group: "Dialog", run: () => move(1) },
            { bind: "space", title: "Toggle provider", group: "Dialog", run: toggleActive },
            { bind: "return", title: "Toggle provider", group: "Dialog", run: toggleActive },
            {
              bind: "escape",
              title: "Close provider filter",
              group: "Dialog",
              run: () => {
                props.onOpenChange(false)
              },
            },
          ]
        : []),
    ],
  }))

  return (
    <box flexDirection="column">
      <box
        flexDirection="row"
        justifyContent="space-between"
        gap={2}
        paddingLeft={DIALOG_LIST_INSET}
        paddingRight={DIALOG_LIST_INSET}
        backgroundColor={props.open ? theme.background.raised.base : undefined}
        onMouseUp={() => props.onOpenChange(!props.open)}
      >
        <box flexDirection="row" gap={1} flexShrink={1}>
          <text fg={theme.text.muted} flexShrink={0}>
            Providers
          </text>
          <text fg={theme.text.base} wrapMode="none">
            {summary()}
          </text>
          <text fg={theme.text.muted} flexShrink={0}>
            {props.open ? "▴" : "▾"}
          </text>
        </box>
        <text fg={theme.text.muted} flexShrink={0} wrapMode="none">
          {hint()}
        </text>
      </box>
      <Show when={props.open}>
        <box flexDirection="column" backgroundColor={theme.background.raised.base}>
          <For each={visibleRows()}>
            {(row, index) => {
              const rowIndex = () => windowStart() + index()
              const isActive = () => rowIndex() === active()
              const checked = () => (row.id === undefined ? props.selected.size === 0 : props.selected.has(row.id))
              const foreground = () => (isActive() ? theme.text.action.primary.focused : theme.text.base)
              const markColor = () =>
                isActive()
                  ? theme.text.action.primary.focused
                  : checked()
                    ? theme.text.formfield.selected
                    : theme.text.muted
              return (
                <box
                  flexDirection="row"
                  gap={1}
                  width="100%"
                  paddingLeft={DIALOG_LIST_INSET}
                  paddingRight={DIALOG_LIST_INSET}
                  backgroundColor={isActive() ? theme.background.action.primary.focused : undefined}
                  onMouseOver={() => setActive(rowIndex())}
                  onMouseUp={() => {
                    setActive(rowIndex())
                    toggle(row)
                  }}
                >
                  <text fg={markColor()} flexShrink={0}>
                    {checked() ? "[x]" : "[ ]"}
                  </text>
                  <text fg={foreground()} wrapMode="none">
                    {row.name}
                  </text>
                </box>
              )
            }}
          </For>
        </box>
      </Show>
    </box>
  )
}
