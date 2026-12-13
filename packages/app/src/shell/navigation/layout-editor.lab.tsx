import { Button } from "@opencode/ui/button"
import { DialogProvider, useDialog } from "@opencode/ui/context/dialog"
import { DialogLabRuntime } from "@/lab/dialog-runtime"
import { createSignal, onMount, Show } from "solid-js"
import { DEFAULT_CUSTOM_LAYOUT, DEFAULT_ROW_LAYOUT, type RowLayout } from "./model"
import { NavigationLayoutDialog } from "./layout-editor"
import { moveItem, setForm } from "./row-layout"

/**
 * The dialog Settings opens from Row details → Custom, open on `layout`, inside an app runtime as Settings has it (the
 * preview rows read it). Done keeps the edit for the next open.
 */
function LayoutEditorLab(props: { layout: RowLayout }) {
  const [host, setHost] = createSignal<HTMLElement>()

  // The dialog opens over this page's canvas, as the Lab's own dialog pages do, not over the whole Lab.
  return (
    <div ref={setHost} class="relative h-[820px] overflow-hidden">
      <Show when={host()}>
        {(container) => (
          <DialogLabRuntime>
            <DialogProvider container={container()}>
              <LayoutEditor layout={props.layout} />
            </DialogProvider>
          </DialogLabRuntime>
        )}
      </Show>
    </div>
  )
}

function LayoutEditor(props: { layout: RowLayout }) {
  const dialog = useDialog()

  const [layout, setLayout] = createSignal(props.layout)

  const open = () => void dialog.show(() => <NavigationLayoutDialog layout={layout()} onSave={setLayout} />)

  onMount(open)

  return (
    <div class="flex h-full items-end justify-center pb-6">
      <Button variant="ghost-muted" onClick={open}>
        Customize row details
      </Button>
    </div>
  )
}

export default {
  title: "App/Navigation/Custom row details",
  id: "app-navigation-custom-row-details",
  parameters: {
    docs: {
      description: {
        component:
          "The row layout dialog from Settings → Navigation → Row details → Custom: a live preview of rows in each status above Line 1, Line 2, Line 3 and Hidden. Drag items between lines or use their menus; Done keeps the layout for the next open.",
      },
    },
  },
}

/** What a new Custom layout starts from. */
export const Default = { render: () => <LayoutEditorLab layout={DEFAULT_CUSTOM_LAYOUT} /> }

/** Detailed's own layout, with the branch and server names. */
export const AsDetailed = { render: () => <LayoutEditorLab layout={DEFAULT_ROW_LAYOUT} /> }

/** The server on a third line, and running subagents shown. */
export const ThreeLines = {
  render: () => (
    <LayoutEditorLab layout={moveItem(moveItem(DEFAULT_CUSTOM_LAYOUT, "server", "line3"), "subagents", "line2")} />
  ),
}

/** One line: the title and time, with everything else hidden. */
export const OneLine = {
  render: () => (
    <LayoutEditorLab
      layout={(["projectName", "worktree", "branch", "server"] as const).reduce(
        (layout, item) => moveItem(layout, item, "hidden"),
        DEFAULT_CUSTOM_LAYOUT,
      )}
    />
  ),
}

/** Branch and server as icons only, names in their tooltips. */
export const IconsOnly = {
  render: () => <LayoutEditorLab layout={setForm(DEFAULT_CUSTOM_LAYOUT, "server", "icon")} />,
}
