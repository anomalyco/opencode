import { Toaster, toast, type ToasterProps } from "solid-sonner"
import { boundToastDescription } from "./description"
import { isRTL } from "@kobalte/core/i18n"
import type { ComponentProps, JSX } from "solid-js"
import { createContext, createSignal, onCleanup, splitProps, untrack, useContext } from "solid-js"
import { Portal } from "solid-js/web"
import { useI18n } from "../../context/i18n"
import { Icon } from "../../icons/icon/icon"
import { Tooltip } from "../../overlays/tooltip/tooltip"
import {
  INITIAL_COPY_STATE,
  selectCopied,
  transitionCopy,
  writeClipboard,
  type CopyEffect,
  type CopyEvent,
} from "../../hooks/copy-machine"
import "../../actions/button/button.css"
import "./toast.css"
import { prefersReducedMotion } from "../../motion"
import {
  createToastRegistryState,
  formatToastCopyText,
  selectToastOptions,
  transitionToastRegistry,
  type ToastRegistryEvent,
  type ToastRegistryTransition,
} from "./machine"

export interface ToastRegionProps extends ToasterProps {}

function ToastRegion(props: ToastRegionProps) {
  const i18n = useI18n()
  const [local, rest] = splitProps(props, ["class", "className", "style", "toastOptions", "swipeDirections"])

  // The Portal's container holds the toast region whenever it exists. Watching the container, not the whole body,
  // keeps every DOM change elsewhere in the page (each streamed delta, each mounted row) from scanning the document.
  const observe = (container: HTMLDivElement) => {
    // A modal dialog hides what's outside it from assistive tech. The region is in the Portal's own div, so that div,
    // rather than the toaster, is what the dialog would hide.
    container.setAttribute("data-kb-top-layer", "")
    // Dismissing a toast moves focus to the next one, or back to where it was before the last.
    container.setAttribute("data-focus-scope", "")

    const sync = () => {
      container.querySelectorAll<HTMLElement>(".toast-v2-region .toast-v2").forEach((element) => {
        const hidden = element.dataset.visible === "false"
        element.toggleAttribute("data-floating-overlay", !hidden || element.dataset.removed === "true")
        element.inert = hidden
        element.tabIndex = hidden ? -1 : 0
      })
    }

    let selecting = false
    let leftList: HTMLOListElement | undefined

    const flushLeave = () => {
      if (!leftList || selecting || hasSelectionIn(container)) return
      const list = leftList
      leftList = undefined

      if (!list.isConnected || list.matches(":hover")) return
      list.dispatchEvent(new MouseEvent("mouseleave"))
    }

    const onPointerDown = (event: PointerEvent) => {
      if (event.pointerType === "touch" || event.button !== 0) return
      const element = targetElement(event.target)

      if (!element?.closest(SELECTABLE_TOAST_REGION) || element.closest("button, a")) return
      // Stop before `document` so solid-sonner's delegated swipe handler cannot capture the pointer while selecting
      // toast text (this also intentionally keeps document-level popover dismiss listeners from firing during copy).
      event.stopPropagation()
      selecting = true
    }

    const onPointerEnd = () => {
      if (!selecting) return
      selecting = false
      flushLeave()
    }

    const onPointerMove = (event: PointerEvent) => {
      // Recover if the button was released over an iframe or webview that swallowed `pointerup`.
      if (selecting && event.buttons === 0) onPointerEnd()
    }

    const onMouseLeave = (event: MouseEvent) => {
      if (!(event.target instanceof HTMLOListElement)) return

      if (!selecting && !hasSelectionIn(container)) return
      // Keep the stack expanded and auto-close paused while dragging a selection or holding one to copy.
      event.stopImmediatePropagation()
      leftList = event.target
    }

    const onMouseEnter = (event: MouseEvent) => {
      if (event.target === leftList) leftList = undefined
    }

    const observer = new MutationObserver(sync)
    observer.observe(container, {
      subtree: true,
      childList: true,
      attributes: true,
      attributeFilter: ["data-visible", "data-removed"],
    })
    container.addEventListener("pointerdown", onPointerDown)
    container.addEventListener("mouseleave", onMouseLeave, true)
    container.addEventListener("mouseenter", onMouseEnter, true)
    window.addEventListener("pointermove", onPointerMove)
    window.addEventListener("pointerup", onPointerEnd)
    window.addEventListener("pointercancel", onPointerEnd)
    window.addEventListener("blur", onPointerEnd)
    document.addEventListener("selectionchange", flushLeave)
    sync()
    onCleanup(() => {
      observer.disconnect()
      container.removeEventListener("pointerdown", onPointerDown)
      container.removeEventListener("mouseleave", onMouseLeave, true)
      container.removeEventListener("mouseenter", onMouseEnter, true)
      window.removeEventListener("pointermove", onPointerMove)
      window.removeEventListener("pointerup", onPointerEnd)
      window.removeEventListener("pointercancel", onPointerEnd)
      window.removeEventListener("blur", onPointerEnd)
      document.removeEventListener("selectionchange", flushLeave)
    })
  }

  return (
    <Portal ref={observe}>
      <Toaster
        position={isRTL(i18n.locale()) ? "bottom-left" : "bottom-right"}
        offset={isRTL(i18n.locale()) ? { left: 32, bottom: 48 } : { right: 32, bottom: 48 }}
        mobileOffset={16}
        gap={12}
        duration={5000}
        swipeDirections={["bottom"]}
        className={["toast-v2-region", local.className, local.class].filter(Boolean).join(" ")}
        style={{ "--width": "320px", ...local.style }}
        toastOptions={{
          ...local.toastOptions,
          unstyled: true,
          closeButton: true,
          closeButtonAriaLabel: local.toastOptions?.closeButtonAriaLabel ?? i18n.t("ui.common.dismiss"),
        }}
        {...rest}
      />
    </Portal>
  )
}

const ToastContext = createContext<number>()

export interface ToastRootComponentProps {
  toastId: number
  children?: JSX.Element
}

function ToastRoot(props: ToastRootComponentProps) {
  return <ToastContext.Provider value={props.toastId}>{props.children}</ToastContext.Provider>
}

function ToastIcon(props: ComponentProps<"div">) {
  return <div data-slot="toast-v2-icon" {...props} />
}

function ToastContent(props: ComponentProps<"div">) {
  return <div data-slot="toast-v2-content" {...props} />
}

function ToastTitle(props: ComponentProps<"div">) {
  return <div data-slot="toast-v2-title" {...props} />
}

function ToastDescription(props: ComponentProps<"div">) {
  return <div data-slot="toast-v2-description" {...props} />
}

function ToastActions(props: ComponentProps<"div">) {
  return <div data-slot="toast-v2-actions" {...props} />
}

function ToastCloseButton(props: ComponentProps<"button">) {
  const i18n = useI18n()
  const toastId = useContext(ToastContext)
  const [local, rest] = splitProps(props, ["children", "onClick"])

  return (
    <button
      type="button"
      data-slot="toast-v2-close-button"
      aria-label={i18n.t("ui.common.dismiss")}
      {...rest}
      onClick={(event) => {
        if (local.onClick instanceof Function) local.onClick(event)

        if (!event.defaultPrevented && toastId !== undefined) toaster.dismiss(toastId)
      }}
    >
      {local.children ?? <CloseIcon />}
    </button>
  )
}

function CloseIcon() {
  return (
    <svg width="16" height="16" viewBox="0 0 16 16" fill="none" xmlns="http://www.w3.org/2000/svg" aria-hidden="true">
      <path d="M4.25 11.75L11.75 4.25" stroke="currentColor" />
      <path d="M11.75 11.75L4.25 4.25" stroke="currentColor" />
    </svg>
  )
}

export const Toast = Object.assign(ToastRoot, {
  Region: ToastRegion,
  Icon: ToastIcon,
  Content: ToastContent,
  Title: ToastTitle,
  Description: ToastDescription,
  Actions: ToastActions,
  CloseButton: ToastCloseButton,
})

export const toaster = {
  show(
    render: (props: { toastId: number }) => JSX.Element,
    options?: {
      duration?: number
      persistent?: boolean
      /** Reactive value the toast's height depends on; sonner re-measures when it changes. */
      resize?: () => void
    },
  ) {
    dispatchRegistry({ type: "custom.shown" })
    const toastId = registry.nextId
    toast.custom((id) => render({ toastId: Number(id) }), {
      id: toastId,
      className: "toast-v2",
      duration: options?.persistent ? Number.POSITIVE_INFINITY : options?.duration,
      unstyled: true,
      // Sonner only re-measures on title/description changes, so a function-valued description is
      // the hook for a custom toast whose height depends on reactive state. It renders nothing;
      // toast.css collapses the empty description element.
      description: options?.resize
        ? (): JSX.Element => {
            options.resize?.()

            return undefined
          }
        : undefined,
    })

    return toastId
  },
  dismiss(toastId?: number) {
    dispatchRegistry({ type: "toast.dismissed", id: toastId })

    return toastId
  },
}

export interface ToastAction {
  label: string
  variant?: "primary" | "secondary"
  onClick: "dismiss" | (() => void)
}

export interface ToastOptions {
  /** Called when the user closes or swipes away the toast. */
  onDismiss?: () => void
  title?: string
  description?: string
  /** An element, or a render function the toast calls under its own owner, for icons created from imperative code. */
  icon?: JSX.Element | (() => JSX.Element)
  variant?: "default" | "success" | "error" | "loading"
  duration?: number
  persistent?: boolean
  actions?: ToastAction[]
}

let registry = createToastRegistryState<ToastOptions>()

function dispatchRegistry(event: ToastRegistryEvent<ToastOptions>) {
  applyRegistry(transitionToastRegistry(registry, event))
}

function applyRegistry<T extends ToastRegistryTransition<ToastOptions>>(transition: T) {
  registry = transition.state
  transition.effects.forEach((effect) => {
    if (effect.type === "sonner.publish") return publishToast(effect.id, effect.options)

    if (effect.type === "sonner.dismiss") return toast.dismiss(effect.id)
    pulseToast(effect.id)
  })

  return transition
}

export function showToast(options: ToastOptions | string) {
  // SAFETY: `options` is declared `ToastOptions | string`; `typeof` separates the string shorthand from the object.
  // oxlint-disable-next-line anti-slop/no-runtime-typeof -- see SAFETY above
  const opts = boundToastDescription(typeof options === "string" ? { description: options } : options)

  const key = JSON.stringify({
    title: opts.title,
    description: opts.description,
    variant: opts.variant,
    duration: opts.duration,
    persistent: opts.persistent,
    actions: opts.actions?.map((action) => [action.label, action.variant]),
  })

  const toasts = toast.getToasts()

  return applyRegistry(
    transitionToastRegistry(registry, {
      type: "toast.shown",
      key,
      options: opts,
      liveIds: new Set(toasts.map((item) => item.id)),
      topmostLiveId: toasts.at(-1)?.id,
    }),
  ).id
}

function publishToast(id: number, options: ToastOptions) {
  // solid-sonner calls these as the toast starts to leave, 200ms before it drops the toast from `getToasts()`.
  const release = () => void dispatchRegistry({ type: "toast.released", id })
  const copyText = options.variant === "error" ? formatToastCopyText(options) : ""
  // `toast.message` updates a toast with the same id in place; `toast()` would append a duplicate record.
  toast.message(options.title ?? "", {
    id,
    description: options.description,
    // SAFETY: solid-sonner inserts `icon` as a JSX child, and Solid calls a function child under the toast's render
    // owner; solid-sonner's type omits function children.
    icon: options.icon as JSX.Element,
    // Render copy and dismiss together in `cancel` so visual order matches DOM tab order (copy → dismiss).
    cancel: copyText ? createToastControls(id, copyText) : undefined,
    action: createToastActions(id, options.actions),
    closeButton: !copyText,
    duration: options.persistent ? Number.POSITIVE_INFINITY : options.duration,
    className: `toast-v2 toast-v2--${options.variant ?? "default"}`,
    testId: `toast-v2-${id}`,
    unstyled: true,
    onDismiss: () => {
      const current = selectToastOptions(registry, id)
      release()
      current?.onDismiss?.()
    },
    onAutoClose: release,
  })
}

function createToastActions(id: number, actions: ToastAction[] | undefined) {
  if (!actions?.length) return undefined

  return (
    <Toast.Actions>
      {/* Static map, not <For>: this JSX is created imperatively outside any Solid
          root, where a <For> computation would never be disposed. */}
      {actions.map((action, index) => (
        <button
          type="button"
          data-component="button-v2"
          data-variant={action.variant === "secondary" ? "ghost" : "neutral"}
          data-size="small"
          data-action-variant={action.variant ?? "primary"}
          onClick={() => {
            // A toast that already closed, such as on a second click during its exit animation, runs nothing.
            const options = selectToastOptions(registry, id)

            if (!options) return
            const onClick = options.actions?.[index]?.onClick

            if (onClick && onClick !== "dismiss") onClick()
            toaster.dismiss(id)
          }}
        >
          {action.label}
        </button>
      ))}
    </Toast.Actions>
  )
}

function pulseToast(toastId: number) {
  if (typeof document === "undefined" || typeof requestAnimationFrame === "undefined") return
  requestAnimationFrame(() => {
    const element = document.querySelector<HTMLElement>(`[data-testid="toast-v2-${toastId}"]`)

    if (!element || prefersReducedMotion()) return
    element.animate([{ scale: 1 }, { scale: 1.025 }, { scale: 1 }], { duration: 160, easing: "ease-out" })
  })
}

export interface ToastPromiseOptions<T, U = unknown> {
  loading?: JSX.Element
  success?: (data: T) => JSX.Element
  error?: (error: U) => JSX.Element
}

// Match standard showToast content (leaving custom toast chrome swipeable) plus explicit Toast title/description slots.
const SELECTABLE_TOAST_REGION =
  '.toast-v2:has(> [data-close-button], > [data-slot="toast-v2-controls"]) > [data-content], .toast-v2 [data-slot="toast-v2-title"], .toast-v2 [data-slot="toast-v2-description"]'

function targetElement(target: EventTarget | null) {
  if (target instanceof Element) return target

  return target instanceof Node ? target.parentElement : null
}

function hasSelectionIn(root: HTMLElement) {
  const selection = document.getSelection()

  if (!selection || selection.isCollapsed || !selection.toString()) return false

  return (
    (selection.anchorNode !== null && root.contains(selection.anchorNode)) ||
    (selection.focusNode !== null && root.contains(selection.focusNode))
  )
}

function createToastControls(id: number, text: string) {
  // SAFETY: solid-sonner renders a non-action `cancel` value inside <Show>, and Solid evaluates a function child
  // under the toast's own render owner instead of creating an ownerless computation at `showToast` call time.
  // oxlint-disable-next-line anti-slop/no-chained-type-assertions -- see SAFETY above
  return (() => <ToastErrorControls toastId={id} text={text} />) as unknown as JSX.Element
}

function ToastErrorControls(props: { toastId: number; text: string }) {
  const i18n = useI18n()
  const [state, setState] = createSignal(INITIAL_COPY_STATE)
  let timer: ReturnType<typeof setTimeout> | undefined

  const dispatch = (event: CopyEvent) => {
    const next = transitionCopy(untrack(state), event)

    if (next.state !== untrack(state)) setState(next.state)
    next.effects.forEach(run)
  }

  const run = (effect: CopyEffect) => {
    if (effect.type === "timer.clear") {
      clearTimeout(timer)
      timer = undefined

      return
    }

    if (effect.type === "reset.schedule") {
      timer = setTimeout(() => dispatch({ type: "reset.elapsed", attempt: effect.attempt }), effect.delayMs)

      return
    }

    timer = setTimeout(() => dispatch({ type: "copy.timed-out", attempt: effect.attempt }), effect.timeoutMs)
    void writeClipboard(effect.value).then(
      (written) => dispatch({ type: written ? "copy.succeeded" : "copy.failed", attempt: effect.attempt }),
      () => dispatch({ type: "copy.failed", attempt: effect.attempt }),
    )
  }

  onCleanup(() => dispatch({ type: "disposed" }))

  const copied = () => selectCopied(state())
  const label = () => i18n.t(copied() ? "ui.toast.copied" : "ui.toast.copyError")

  return (
    <div data-slot="toast-v2-controls">
      <Tooltip
        appearance="compact"
        value={label()}
        placement="top"
        gutter={4}
        forceOpen={copied() || undefined}
        skipDelayDuration={0}
      >
        <button
          type="button"
          data-slot="toast-v2-copy-button"
          aria-label={label()}
          onMouseDown={(event) => event.preventDefault()}
          onPointerDown={(event) => event.stopPropagation()}
          onPointerUp={(event) => event.stopPropagation()}
          onClick={() => dispatch({ type: "copy.requested", value: props.text, enabled: props.text.length > 0 })}
        >
          <Icon name={copied() ? "check" : "copy"} />
        </button>
      </Tooltip>
      <span class="sr-only" role="status" aria-live="polite">
        {copied() ? i18n.t("ui.toast.copied") : ""}
      </span>
      <button
        type="button"
        data-close-button=""
        aria-label={i18n.t("ui.common.dismiss")}
        onPointerDown={(event) => event.stopPropagation()}
        onPointerUp={(event) => event.stopPropagation()}
        onClick={() => toast.dismiss(props.toastId)}
      >
        <CloseIcon />
      </button>
    </div>
  )
}
