import { useRenderer } from "@opentui/solid"
import { useTerminalDimensions } from "../util/terminal-dimensions"
import {
  batch,
  children,
  createContext,
  createEffect,
  createSignal,
  For,
  onCleanup,
  Show,
  useContext,
  type JSX,
  type ParentProps,
} from "solid-js"
import { Keymap } from "../context/keymap"
import { ThemeContextProvider, useTheme } from "../context/theme"
import { BoxRenderable, InputRenderable, MouseButton, Renderable, RGBA, TextAttributes } from "@opentui/core"
import { createStore } from "solid-js/store"
import { useToast } from "./toast"
import { useClipboard } from "../context/clipboard"
import { copyMode, useConfig, useNewDesigns } from "../config"
import { copy, copyOnSelectRelease } from "../util/selection"

export type DialogSize = "medium" | "large" | "xlarge"

export const DIALOG_INSET = 3
// List rows reserve a 1-cell gutter for the ▌ bar / ● marker.
export const DIALOG_LIST_INSET = DIALOG_INSET + 1

export function dialogWidth(size: DialogSize) {
  if (size === "xlarge") return 116
  if (size === "large") return 88
  return 60
}

export function dialogTopGap(height: number, centered = false) {
  return centered ? 0 : height / 4
}

export function Dialog(
  props: ParentProps<{
    size?: DialogSize
    centered?: boolean
    /** Raise the dialog when its content does not fit below the usual top gap, so none of it is cut. */
    fit?: boolean
    onClose: () => void
  }>,
) {
  const dialog = useDialog()
  const dimensions = useTerminalDimensions()
  const theme = useTheme().surface("dialog")
  const renderer = useRenderer()
  const [contentHeight, setContentHeight] = createSignal(0)
  let content: BoxRenderable | undefined
  // The content's height does not depend on the gap, so measuring it settles in one frame. The box's last row is
  // its own bottom padding, which the usual gap already cuts on short terminals; only the rows above it have to fit.
  // A tightly spaced dialog has no padding rows, so nothing is left over.
  const trailing = () => (dialog.tight ? 0 : 1)
  const topGap = () => {
    const base = dialogTopGap(dimensions().height, props.centered)
    if (!props.fit) return base
    return Math.max(0, Math.min(base, dimensions().height - (contentHeight() - trailing())))
  }
  const measure = () => {
    if (!content || content.isDestroyed) return setContentHeight(0)
    setContentHeight(content.height)
    // Once there is no gap left to give, drop the dialog's own vertical spacing before any row is cut. It stays
    // tight until the terminal resizes, so the layout cannot flip back and forth.
    if (props.fit && content.height > dimensions().height) dialog.setTight(true)
  }
  createEffect(() => {
    dimensions()
    props.fit
    dialog.setTight(false)
    queueMicrotask(measure)
  })

  let dismiss = false
  return (
    <ThemeContextProvider context="dialog">
      <box
        onMouseDown={() => {
          dismiss = !!renderer.getSelection()
        }}
        onMouseUp={() => {
          if (dismiss) {
            dismiss = false
            return
          }
          props.onClose?.()
        }}
        width={dimensions().width}
        height={dimensions().height}
        alignItems="center"
        justifyContent={props.centered ? "center" : undefined}
        position="absolute"
        zIndex={3000}
        paddingTop={topGap()}
        left={0}
        top={0}
        backgroundColor={RGBA.fromInts(0, 0, 0, 150)}
      >
        <box
          ref={(value: BoxRenderable) => {
            content = value
          }}
          onSizeChange={measure}
          onMouseUp={(e: { stopPropagation(): void }) => {
            // A selection release must bubble up to the copy-on-select handler in
            // DialogProvider; the backdrop's dismiss flag keeps it from closing the dialog.
            if (renderer.getSelection()?.getSelectedText()) return
            dismiss = false
            e.stopPropagation()
          }}
          width={dialogWidth(props.size ?? "medium")}
          maxWidth={dimensions().width - 2}
          backgroundColor={theme.background.base}
          paddingTop={dialog.tight ? 0 : 1}
        >
          {props.children}
        </box>
      </box>
    </ThemeContextProvider>
  )
}

export function DialogHeader(
  props: ParentProps<{
    title?: JSX.Element
    titleView?: JSX.Element
    closeLabel?: string
    onClose?: () => void
    gap?: number
    /** Muted line below the title. Shown only under the "new-designs" experiment. */
    description?: string
  }>,
) {
  const dialog = useDialog()
  const theme = useTheme().surface("dialog")
  const newDesigns = useNewDesigns()
  const row = () => (
    <box flexDirection="row" justifyContent="space-between" gap={props.gap}>
      {props.titleView ?? (
        <text attributes={newDesigns() ? undefined : TextAttributes.BOLD} fg={theme.text.base}>
          {props.title}
        </text>
      )}
      {props.children}
      <text fg={theme.text.muted} flexShrink={0} onMouseUp={() => (props.onClose ?? dialog.clear)()}>
        {props.closeLabel ?? "esc"}
      </text>
    </box>
  )
  return (
    <Show when={newDesigns() && props.description} fallback={row()}>
      <box>
        {row()}
        <text fg={theme.text.muted} wrapMode="word">
          {props.description}
        </text>
      </box>
    </Show>
  )
}

/**
 * Standard dialog layout: header, body and an optional footer, one blank row between
 * each and one blank row at the bottom, with the shared side padding.
 */
export function DialogLayout(
  props: ParentProps<{
    id?: string
    /** Usually a `DialogHeader`. */
    header: JSX.Element
    /** Rendered as a `DialogFooter`. */
    footer?: DialogFooterProps
    /** Footer shown while the "new-designs" experiment is off. Remove when the experiment graduates. */
    legacyFooter?: JSX.Element
    /** A `DialogButtons` row, shown in place of the footer in both designs. */
    buttons?: JSX.Element
    /** Side padding in cells. Defaults to DIALOG_INSET. */
    inset?: number
    /**
     * Blank rows between the body and the footer under the "new-designs" experiment. Defaults to 1.
     * 0 lets a raised `DialogBleed` body meet the footer band.
     */
    footerGap?: number
    /** Fill the parent's height, keeping the footer at the bottom. */
    grow?: boolean
  }>,
) {
  const dialog = useDialog()
  const inset = () => props.inset ?? DIALOG_INSET
  const newDesigns = useNewDesigns()
  // A tightly spaced dialog drops its own padding and inter-block gaps; every other dialog keeps them.
  const tight = () => dialog.tight
  const footerGap = () => (newDesigns() && props.footer && props.buttons === undefined ? (props.footerGap ?? 1) : 1)
  return (
    <box
      id={props.id}
      paddingLeft={inset()}
      paddingRight={inset()}
      paddingBottom={tight() ? 0 : 1}
      gap={tight() ? 0 : 1}
      flexGrow={props.grow ? 1 : undefined}
    >
      {props.header}
      <box
        paddingBottom={tight() ? 0 : Math.max(0, footerGap() - 1)}
        marginBottom={tight() ? 0 : Math.min(0, footerGap() - 1)}
        flexGrow={props.grow ? 1 : undefined}
      >
        {props.children}
      </box>
      <Show when={props.buttons === undefined} fallback={props.buttons}>
        <Show when={newDesigns() || props.legacyFooter === undefined} fallback={props.legacyFooter}>
          <Show when={props.footer}>
            {(footer) => (
              <DialogFooter actions={footer().actions} inset={footer().inset}>
                {footer().children}
              </DialogFooter>
            )}
          </Show>
        </Show>
      </Show>
    </box>
  )
}

export type DialogButton = { label: string; run: () => void }

/**
 * A right-aligned row of buttons; the active one is highlighted. Arrow keys and Enter are bound by the dialog.
 * `hints` are extra key actions, shown on the left.
 */
export function DialogButtons(props: {
  buttons: DialogButton[]
  active: number
  onActive?: (index: number) => void
  hints?: DialogFooterAction[]
}) {
  const theme = useTheme().surface("dialog")
  const shortcuts = Keymap.useShortcuts()
  const hints = () =>
    (props.hints ?? []).flatMap((action) => {
      if (action.key !== undefined || action.command === undefined) return [action]
      const key = shortcuts.get(action.command)
      return key ? [{ ...action, key }] : []
    })
  return (
    <box flexDirection="row" justifyContent={hints().length > 0 ? "space-between" : "flex-end"}>
      <Show when={hints().length > 0}>
        {/* Hint items pad one cell for hover, so pull them back to line up with the body. */}
        <box flexDirection="row" marginLeft={-1}>
          <For each={hints()}>{(action) => <DialogFooterItem action={action} variant="secondary" />}</For>
        </box>
      </Show>
      <box flexDirection="row">
        <For each={props.buttons}>
          {(button, index) => (
            <box
              paddingLeft={1}
              paddingRight={1}
              backgroundColor={props.active === index() ? theme.background.action.primary.focused : undefined}
              onMouseOver={() => props.onActive?.(index())}
              onMouseUp={() => button.run()}
            >
              <text fg={props.active === index() ? theme.text.action.primary.focused : theme.text.muted}>
                {button.label}
              </text>
            </box>
          )}
        </For>
      </box>
    </box>
  )
}

/** Stretches a raised band inside a `DialogLayout` across the side padding; its content re-applies `DIALOG_INSET`. */
export function DialogBleed(props: ParentProps) {
  return (
    <box marginLeft={-DIALOG_INSET} marginRight={-DIALOG_INSET}>
      {props.children}
    </box>
  )
}

export type DialogFooterAction = {
  title: string
  /** Literal key label, e.g. "enter". */
  key?: string
  /** Keymap command id whose first shortcut is shown when `key` is not set. The action hides when it has no shortcut. */
  command?: string
  onTrigger?: () => void
  disabled?: boolean
  /** Overrides the title and key color, e.g. for a "copied ✓" confirmation. */
  color?: RGBA
}

/**
 * Alignment separates scope: `secondary` holds dialog-level actions on the left, `primary` holds actions
 * on the selected item (or the dialog's main action) on the right.
 */
export type DialogFooterActions = {
  secondary?: DialogFooterAction[]
  primary?: DialogFooterAction[]
}

export type DialogFooterProps = ParentProps<{
  actions?: DialogFooterActions
  /** Side padding in cells, e.g. DIALOG_INSET or DIALOG_LIST_INSET. Omit when the parent already pads. */
  inset?: number
}>

export function DialogFooter(props: DialogFooterProps) {
  const dimensions = useTerminalDimensions()
  const shortcuts = Keymap.useShortcuts()
  const theme = useTheme().surface("dialog")
  const newDesigns = useNewDesigns()
  const narrow = () => dimensions().width < 60
  const resolve = (actions: DialogFooterAction[] = []) =>
    actions.flatMap((action) => {
      if (action.key !== undefined || action.command === undefined) return [action]
      const key = shortcuts.get(action.command)
      return key ? [{ ...action, key }] : []
    })
  const secondary = () => resolve(props.actions?.secondary)
  const primary = () => resolve(props.actions?.primary)
  const content = children(() => props.children)
  // The raised band bleeds across the parent's DIALOG_INSET padding and the layout's bottom row,
  // so it spans the dialog edge to edge and sits flush with its bottom.
  const band = () => newDesigns() && (secondary().length > 0 || primary().length > 0 || content.toArray().length > 0)
  // Hoverable actions carry one cell of padding on each side; the band gives that cell back so labels keep their column.
  const bandInset = () => DIALOG_INSET + (props.inset ?? 0) - 1
  return (
    <box
      marginLeft={band() ? -DIALOG_INSET : undefined}
      marginRight={band() ? -DIALOG_INSET : undefined}
      marginBottom={band() ? -1 : undefined}
      paddingLeft={band() ? bandInset() : props.inset}
      paddingRight={band() ? bandInset() : props.inset}
      paddingTop={band() ? 1 : undefined}
      paddingBottom={band() ? 1 : undefined}
      backgroundColor={band() ? theme.background.raised.high : undefined}
      flexDirection="row"
      justifyContent="space-between"
      gap={newDesigns() ? 2 : undefined}
      flexShrink={0}
    >
      <box
        flexDirection={narrow() ? "column" : "row"}
        gap={narrow() || newDesigns() ? 0 : 2}
        columnGap={newDesigns() && !narrow() ? 1 : undefined}
        // Under new designs the primary group keeps its width and the secondary group wraps instead of overlapping.
        flexWrap={newDesigns() ? "wrap" : undefined}
        flexShrink={newDesigns() ? 1 : undefined}
        minWidth={newDesigns() ? 0 : undefined}
      >
        {content()}
        <For each={secondary()}>{(action) => <DialogFooterItem action={action} variant="secondary" />}</For>
      </box>
      <box flexDirection="row" gap={newDesigns() ? 1 : 2} flexShrink={newDesigns() ? 0 : undefined}>
        <For each={primary()}>{(action) => <DialogFooterItem action={action} variant="primary" />}</For>
      </box>
    </box>
  )
}

function DialogFooterItem(props: { action: DialogFooterAction; variant: "primary" | "secondary" }) {
  const theme = useTheme().surface("dialog")
  const newDesigns = useNewDesigns()
  const [hovered, setHovered] = createSignal(false)
  const trigger = () => {
    if (props.action.disabled) return
    props.action.onTrigger?.()
  }
  const label = (key: RGBA) => (
    <>
      <span
        style={{
          fg: props.action.disabled ? theme.text.action.primary.disabled : (props.action.color ?? theme.text.base),
        }}
      >
        {props.action.title}
      </span>
      <Show when={props.action.key}>
        <span style={{ fg: props.action.disabled ? theme.text.action.primary.disabled : (props.action.color ?? key) }}>
          {" " + props.action.key}
        </span>
      </Show>
    </>
  )
  return (
    <Show when={newDesigns()} fallback={<text onMouseUp={trigger}>{label(theme.text.muted)}</text>}>
      <box
        paddingLeft={1}
        paddingRight={1}
        flexShrink={0}
        backgroundColor={
          hovered() && !props.action.disabled ? theme.background.action[props.variant].hovered : undefined
        }
        onMouseOver={() => setHovered(true)}
        onMouseOut={() => setHovered(false)}
        onMouseUp={trigger}
      >
        <text>{label(theme.text.muted)}</text>
      </box>
    </Show>
  )
}

function init() {
  const [store, setStore] = createStore({
    stack: [] as {
      element: () => JSX.Element
      onClose?: () => void
      key?: unknown
    }[],
    size: "medium" as DialogSize,
    centered: false,
    fit: false,
    tight: false,
  })

  const renderer = useRenderer()
  const keymap = Keymap.use()

  createEffect(() => {
    if (store.stack.length === 0) return
    const popMode = keymap.mode.push("modal")
    onCleanup(popMode)
  })

  let focus: Renderable | null
  function refocus() {
    setTimeout(() => {
      if (store.stack.length > 0) return
      if (!focus) return
      if (focus.isDestroyed) return
      function find(item: Renderable) {
        for (const child of item.getChildren()) {
          if (child === focus) return true
          if (find(child)) return true
        }
        return false
      }
      const found = find(renderer.root)
      if (!found) return
      focus.focus()
    }, 1)
  }

  Keymap.createLayer(() => ({
    mode: "modal",
    enabled: store.stack.length > 0,
    commands: [
      {
        bind: "escape",
        title: "Close dialog",
        group: "Dialog",
        run: () => {
          if (renderer.getSelection()) {
            renderer.clearSelection()
            return
          }
          const current = store.stack.at(-1)
          current?.onClose?.()
          setStore("stack", store.stack.slice(0, -1))
          refocus()
        },
      },
      {
        bind: "ctrl+c",
        title: "Close dialog",
        group: "Dialog",
        run: () => {
          if (renderer.getSelection()) {
            renderer.clearSelection()
            return
          }
          const editor = renderer.currentFocusedEditor
          if (editor?.plainText) {
            if (editor instanceof InputRenderable) editor.value = ""
            else editor.setText("")
            return
          }
          const current = store.stack.at(-1)
          current?.onClose?.()
          setStore("stack", store.stack.slice(0, -1))
          refocus()
        },
      },
    ],
  }))

  return {
    clear() {
      for (const item of store.stack) {
        if (item.onClose) item.onClose()
      }
      batch(() => {
        setStore("size", "medium")
        setStore("centered", false)
        setStore("fit", false)
        setStore("tight", false)
        setStore("stack", [])
      })
      refocus()
    },
    replace(input: () => JSX.Element, onClose?: () => void, options?: { key?: unknown; size?: DialogSize }) {
      if (store.stack.length === 0) {
        focus = renderer.currentFocusedRenderable
        focus?.blur()
      }
      for (const item of store.stack) {
        if (item.onClose) item.onClose()
      }
      batch(() => {
        setStore("size", options?.size ?? "medium")
        setStore("centered", false)
        setStore("fit", false)
        setStore("tight", false)
        setStore("stack", [
          {
            element: input,
            onClose,
            key: options?.key,
          },
        ])
      })
    },
    get stack() {
      return store.stack
    },
    get size() {
      return store.size
    },
    get centered() {
      return store.centered
    },
    get key() {
      return store.stack.at(-1)?.key
    },
    setSize(size: "medium" | "large" | "xlarge") {
      setStore("size", size)
    },
    setCentered(centered: boolean) {
      setStore("centered", centered)
    },
    get fit() {
      return store.fit
    },
    setFit(fit: boolean) {
      setStore("fit", fit)
    },
    get tight() {
      return store.tight
    },
    setTight(tight: boolean) {
      setStore("tight", tight)
    },
  }
}

export type DialogContext = ReturnType<typeof init>

const ctx = createContext<DialogContext>()

export function DialogProvider(props: ParentProps) {
  const value = init()
  const renderer = useRenderer()
  const toast = useToast()
  const clipboard = useClipboard()
  const config = useConfig()
  const copyOnSelectEnabled = () => ["select", "both"].includes(copyMode(config.data))

  return (
    <ctx.Provider value={value}>
      {props.children}
      <box
        position="absolute"
        zIndex={3000}
        onMouseDown={(evt: { button: number; preventDefault(): void; stopPropagation(): void }) => {
          if (copyOnSelectEnabled()) return
          if (evt.button !== MouseButton.RIGHT) return

          if (!copy(renderer, toast, clipboard)) return
          evt.preventDefault()
          evt.stopPropagation()
        }}
        onMouseUp={
          copyMode(config.data) === "manual"
            ? undefined
            : (event) => copyOnSelectRelease(event, renderer, toast, clipboard, copyMode(config.data))
        }
      >
        <Show when={value.stack.length}>
          <Dialog
            onClose={() => value.clear()}
            size={value.size}
            centered={value.centered}
            fit={value.fit}
          >
            {/* Render each entry once: inserting the element function directly would re-run it, remounting
                the dialog with fresh state, whenever a signal it reads at its root (e.g. a top-level <Show>) changes. */}
            <Show when={value.stack.at(-1)} keyed>
              {(item) => item.element()}
            </Show>
          </Dialog>
        </Show>
      </box>
    </ctx.Provider>
  )
}

export function useDialog() {
  const value = useContext(ctx)
  if (!value) {
    throw new Error("useDialog must be used within a DialogProvider")
  }
  return value
}
