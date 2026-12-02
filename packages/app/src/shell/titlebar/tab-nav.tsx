import { createEffect, createMemo, createSignal, onCleanup, Show, untrack, type JSX, type Ref } from "solid-js"
import { createStore } from "solid-js/store"
import { Predicate } from "effect"
import { makeEventListener } from "@solid-primitives/event-listener"
import { createResizeObserver } from "@solid-primitives/resize-observer"
import { ActivityRing } from "@opencode/ui/activity-ring"
import { IconButton } from "@opencode/ui/icon-button"
import { Icon } from "@opencode/ui/icon"
import { Menu } from "@opencode/ui/menu"
import { useServerCtx } from "@/runtime/server/runtime"
import { useLanguage } from "@/runtime/i18n/language"
import { ServerConnection, useServers } from "@/runtime/server/registry"
import { displayName, ProjectAvatar } from "@opencode/ui/project-avatar"
import { SessionTabAvatarView } from "@/shell/layout/session-tab-avatar"
import type { SessionInfo } from "@opencode/client/promise"
import { showToast } from "@/shell/notifications/toast"
import { createSessionExporter } from "@/session/commands/export-session"
import { SessionCopyMenu } from "@/session/session-copy-menu"
import { SessionReadMenuItem } from "@/session/session-read-menu-item"
import { sessionTabTitle } from "./tab-title"
import { TabPreviewPopover } from "./tab-popover"
import {
  INITIAL_TAB_RENAME_STATE,
  isTabRenaming,
  selectTabMenuOpen,
  selectTabMenuRestoreFocus,
  selectTabPreviewBlocked,
  transitionTabRename,
  type TabRenameEffect,
  type TabRenameEvent,
  type TabRenameSource,
} from "./tab-rename-machine"
import "./tab-nav.css"

// MouseEvent.button uses 1 for the middle/wheel button.
const MIDDLE_MOUSE_BUTTON = 1

export type TabCloseActions = {
  onClose: () => void
  onCloseOthers?: () => void
  onCloseAfter?: () => void
}

function TabCloseMenuItems(props: TabCloseActions & { orientation?: "horizontal" | "vertical" }) {
  const language = useLanguage()

  return (
    <>
      <Menu.Item onSelect={props.onClose}>{language.t("common.closeTab")}</Menu.Item>
      <Menu.Item disabled={!props.onCloseOthers} onSelect={props.onCloseOthers}>
        {language.t("common.closeOtherTabs")}
      </Menu.Item>
      <Menu.Item disabled={!props.onCloseAfter} onSelect={props.onCloseAfter}>
        {language.t(
          props.orientation === "vertical"
            ? "common.closeTabsBelow"
            : language.direction() === "rtl"
              ? "common.closeTabsToLeft"
              : "common.closeTabsToRight",
        )}
      </Menu.Item>
    </>
  )
}

type SessionTabActions = TabCloseActions & {
  onDelete: () => void
}

// Touch and pen holds also emit contextmenu; keyboard and Ctrl-click use button 0.
function selectTabContextMenu(event: MouseEvent) {
  if (event instanceof PointerEvent && event.pointerType !== "mouse" && event.pointerType !== "") return false
  if (event.button !== 0 && event.button !== 2) return false
  if (event.button === 0 && !event.ctrlKey && event.detail > 0) return false
  return true
}

function clearTabMenuTriggerFocus(root: HTMLElement) {
  // The focus manager restores the trigger after close-autofocus; scrolling must leave it unselected.
  setTimeout(() => root.querySelector<HTMLElement>("button[aria-haspopup]")?.blur(), 0)
}

function dismissMenuOnScroll(root: () => HTMLElement | undefined, open: () => boolean, close: () => void) {
  createEffect(() => {
    if (!open()) return
    const scroller = root()?.closest<HTMLElement>("[data-scrollable]")

    if (!scroller) return
    const dismiss = () => close()
    scroller.addEventListener("scroll", dismiss, { passive: true })
    onCleanup(() => scroller.removeEventListener("scroll", dismiss))
  })
}

function TabActions(props: {
  actions?: TabCloseActions
  dragHandle?: {
    ref?: Ref<HTMLButtonElement>
    onKeyDown?: JSX.EventHandler<HTMLButtonElement, KeyboardEvent>
    onBlur?: JSX.EventHandler<HTMLButtonElement, FocusEvent>
  }
  status?: JSX.Element
  dragging?: boolean
  disabled?: boolean
}) {
  const language = useLanguage()
  const disabled = () => props.disabled || props.dragging

  return (
    <div data-slot="tab-actions">
      <Show when={props.status}>
        {(status) => (
          <span data-slot="tab-status" aria-hidden="true">
            {status()}
          </span>
        )}
      </Show>
      <Menu.Trigger
        as={IconButton}
        data-slot="tab-settings"
        class="focus-visible:-outline-offset-2"
        size="small"
        variant="ghost-muted"
        icon={<Icon name="settings-gear" />}
        disabled={disabled()}
        aria-label={language.t("titlebar.tabSettings")}
      />
      <Show when={props.dragHandle}>
        {(handle) => (
          <IconButton
            ref={handle().ref}
            data-slot="tab-drag-handle"
            class="focus-visible:-outline-offset-2"
            size="small"
            variant="ghost-muted"
            icon={<Icon name="menu" />}
            aria-label={language.t("titlebar.dragTab")}
            onKeyDown={handle().onKeyDown}
            onBlur={handle().onBlur}
            onPointerDown={(event) => event.preventDefault()}
          />
        )}
      </Show>
      <Show when={props.actions}>
        {(actions) => (
          <div data-slot="tab-close">
            <IconButton
              size="small"
              variant="ghost-muted"
              class="hover-reveal focus-visible:-outline-offset-2"
              onClick={(event) => {
                event.preventDefault()
                event.stopPropagation()
                actions().onClose()
              }}
              icon={<Icon name="close" />}
              aria-label={language.t("common.closeTab")}
            />
          </div>
        )}
      </Show>
    </div>
  )
}

/** A session row: an open tab with its close actions, or a list row with its own menu that can start the inline rename. */
export function TabNavItem(
  props: (SessionTabActions | { menu: (rename: () => void) => JSX.Element }) & {
    ref?: Ref<HTMLDivElement>
    href: string
    server: ServerConnection.Key
    session: SessionInfo | undefined
    preparing: boolean
    unread: boolean
    attention: boolean
    loading: boolean
    shortcut?: number
    /** A faint trailing label, such as the tab's server. */
    label?: string
    /** Hides the project avatar under a header that already names the project; shortcut hints still show. */
    hideAvatar?: boolean
    /** Marks a session whose notifications are muted. */
    muted?: boolean
    /** Menu items shown above an open tab's own. */
    menuItems?: () => JSX.Element
    /** Runs on a middle click for a row without close actions, such as a pinned session. */
    onMiddleClick?: () => void
    fallbackTitle?: string
    fallbackDirectory?: string
    onNavigate: () => void
    active?: boolean
    suppressNavigation?: boolean
    dragging?: boolean
    pressed?: boolean
    hidden?: boolean
    orientation?: "horizontal" | "vertical"
    contextMenuExtra?: () => JSX.Element
    dragHandle?: {
      ref?: Ref<HTMLButtonElement>
      onKeyDown?: JSX.EventHandler<HTMLButtonElement, KeyboardEvent>
      onBlur?: JSX.EventHandler<HTMLButtonElement, FocusEvent>
    }
  },
) {
  const language = useLanguage()
  const actions = "onClose" in props ? props : undefined
  const [renameState, setRenameState] = createSignal(INITIAL_TAB_RENAME_STATE)
  const editing = () => isTabRenaming(renameState())
  const [titleOverflowing, setTitleOverflowing] = createSignal(false)
  let tabRoot!: HTMLDivElement
  let titleEl!: HTMLSpanElement
  let measureFrame: number | undefined
  let armFrame: number | undefined
  const saves = new Map<number, { controller: AbortController; timer: ReturnType<typeof setTimeout> }>()

  const closeTab = (event: MouseEvent) => {
    event.preventDefault()
    event.stopPropagation()
    actions?.onClose()
  }

  const servers = useServers()
  const serverCtx = useServerCtx(() => servers.list.find((item) => ServerConnection.key(item) === props.server))

  const exporter = createSessionExporter()

  // Shows the optimistic title, or the one to restore when its save fails.
  const rememberTitle = (sessionID: string, title: string | undefined) => {
    const ctx = serverCtx()
    const current = ctx?.data.session.get(sessionID) ?? (props.session?.id === sessionID ? props.session : undefined)

    if (current) ctx?.data.session.remember({ ...current, title })
  }

  // A pointer resting on a row usually clicks it next, so its transcript loads during the dwell. Passing over loads nothing.
  let intent: number | undefined

  const hover = (hovered: boolean) => {
    window.clearTimeout(intent)
    const ctx = serverCtx()
    const session = props.session

    if (!hovered || !ctx || !session || props.active || ctx.sdk.connection.status() !== "connected") return
    intent = window.setTimeout(() => void ctx.data.session.message.sync(session.id).catch(() => undefined), 100)
  }

  onCleanup(() => window.clearTimeout(intent))

  // The project icon stays put; status shows where the close button appears on hover.
  const status = () => {
    if (props.preparing || props.loading) return "busy"

    if (!props.session) return

    const shown = !props.active || !!serverCtx()?.notification.session.manuallyUnread(props.session.id)

    if (shown && props.attention) return "attention"

    // A muted session shows its bell in place of the unread dot, the selected one included.
    if (props.muted) return "muted"

    if (!shown || !props.unread) return

    // As in the inbox, an unread run that ended in failure gets the danger dot instead of the accent one.
    return props.session.outcome === "failed" ? "failed" : "unread"
  }

  const dotted = () => status() === "attention" || status() === "unread" || status() === "failed"

  const project = createMemo(() => {
    const session = props.session

    if (session) return serverCtx()?.projects.forSession(session)

    if (!props.fallbackDirectory) return

    return serverCtx()?.projects.forDirectory(props.fallbackDirectory) ?? { worktree: props.fallbackDirectory }
  })

  const title = createMemo(() => {
    const session = props.session

    return sessionTabTitle(session ? session.title : props.fallbackTitle, language.t("session.tab.session"))
  })

  const projectName = createMemo(() => {
    const session = props.session

    if (!session) return

    return displayName(project() ?? { worktree: session.location.directory })
  })

  const previewPath = createMemo(() => {
    const session = props.session

    if (!session) return
    const home = serverCtx()?.sync.data.path.home
    const directory = session.location.directory

    if (!home || !directory.startsWith(home) || !/^([/\\]|$)/.test(directory.slice(home.length))) return directory

    return "~" + directory.slice(home.length)
  })

  // Only label the server when multiple servers are connected, and never the current one.
  const serverLabel = createMemo(() => {
    if (servers.list.length <= 1) return
    const conn = servers.list.find((item) => ServerConnection.key(item) === props.server)

    return conn ? servers.tag(conn) : undefined
  })

  // Like the TUI, a prompt sent to a background tab's session pulses the tab once.
  const [promptPulse, setPromptPulse] = createSignal(0)
  createEffect(() => {
    const data = serverCtx()?.data
    const sessionID = props.session?.id

    if (!data || !sessionID) return
    onCleanup(
      data.on("session.inbox.enqueued", (event) => {
        if (props.active || event.data.item.type !== "user" || data.session.root(event.data.sessionID) !== sessionID)
          return
        setPromptPulse((count) => count + 1)
      }),
    )
  })

  const [popoverOpen, setPopoverOpen] = createSignal(false)

  const previewBlocked = () =>
    !!props.dragging || selectTabPreviewBlocked(renameState()) || !!props.pressed || !props.session

  const measureTitleOverflow = () => {
    if (!titleEl || editing()) {
      setTitleOverflowing(false)

      return
    }

    setTitleOverflowing(titleEl.scrollWidth > titleEl.clientWidth)
  }

  const scheduleTitleOverflow = () => {
    if (measureFrame !== undefined) return
    measureFrame = requestAnimationFrame(() => {
      measureFrame = undefined
      measureTitleOverflow()
    })
  }

  createEffect(() => {
    title()
    props.active
    props.orientation
    editing()
    scheduleTitleOverflow()
  })

  // The overflow fade changes title padding; observe the stable tab box, not that feedback.
  createResizeObserver(() => tabRoot, scheduleTitleOverflow)
  onCleanup(() => {
    if (measureFrame !== undefined) cancelAnimationFrame(measureFrame)
  })

  const selectTitle = () => {
    const range = document.createRange()
    range.selectNodeContents(titleEl)
    const selection = window.getSelection()
    selection?.removeAllRanges()
    selection?.addRange(range)
  }

  const focusTitle = (select: boolean) => {
    titleEl.focus()

    if (select) selectTitle()
  }

  const dispatchRename = (event: TabRenameEvent) => {
    const previous = untrack(renameState)
    const next = transitionTabRename(previous, event)

    if (next.state !== previous) setRenameState(next.state)
    next.effects.forEach(runRenameEffect)
  }

  const changeMenu = (open: boolean) => {
    dispatchRename({ type: "menu.changed", open })

    if (open) setPopoverOpen(false)
  }

  dismissMenuOnScroll(
    () => tabRoot,
    () => selectTabMenuOpen(renameState()),
    () => dispatchRename({ type: "menu.dismissed" }),
  )

  function runRenameEffect(effect: TabRenameEffect) {
    if (effect.type === "editor.arm") {
      titleEl.textContent = effect.text

      if (effect.source === "pointer") {
        focusTitle(true)

        return armAfter(effect.attempt, 1)
      }

      // A menu pick arms from `onCloseAutoFocus`; two frames on, it arms anyway in case the menu closed without it.
      return armAfter(effect.attempt, 2)
    }

    if (effect.type === "editor.disarm") return disarm()

    if (effect.type === "editor.reset") {
      titleEl.scrollLeft = 0

      return
    }

    if (effect.type === "session.remember") return rememberTitle(effect.sessionID, effect.title)

    if (effect.type === "save.start") {
      const attempt = effect.attempt
      const controller = new AbortController()

      const timer = setTimeout(
        () => dispatchRename({ type: "save.timed-out", attempt, currentTitle: props.session?.title }),
        effect.timeoutMs,
      )

      saves.set(attempt, { controller, timer })
      const ctx = serverCtx()
      void (
        ctx
          ? ctx.sdk.api.session.update(
              { sessionID: effect.sessionID, title: effect.title },
              { signal: controller.signal },
            )
          : Promise.reject(new Error(language.t("common.requestFailed")))
      ).then(
        () => {
          clearSave(attempt)
          dispatchRename({ type: "save.succeeded", attempt, title: effect.title })
        },
        (error) => {
          clearSave(attempt)

          // Only a timeout aborts a save, and the machine already left it.
          if (controller.signal.aborted) return
          dispatchRename({ type: "save.failed", attempt, currentTitle: props.session?.title, error })
        },
      )

      return
    }

    if (effect.type === "save.abort") {
      saves.get(effect.attempt)?.controller.abort()

      return clearSave(effect.attempt)
    }

    // A committed save keeps going when the tab unmounts, as when the tab layout changes.
    if (effect.type === "save.clear-timers") return [...saves.keys()].forEach(clearSave)

    showToast({
      title: language.t("common.requestFailed"),
      description: effect.error instanceof Error ? effect.error.message : undefined,
    })
  }

  function clearSave(attempt: number) {
    clearTimeout(saves.get(attempt)?.timer)
    saves.delete(attempt)
  }

  // After the attempt's frames the title holds focus, so a blur ends the edit from then on.
  function armAfter(attempt: number, frames: number) {
    disarm()
    armFrame = requestAnimationFrame(() => {
      armFrame = undefined

      if (frames > 1) return armAfter(attempt, frames - 1)
      const current = untrack(renameState)

      if (current.status !== "arming" || current.attempt !== attempt) return

      if (document.activeElement !== titleEl) focusTitle(!current.edited)
      dispatchRename({ type: "edit.armed", attempt })
    })
  }

  function disarm() {
    if (armFrame !== undefined) cancelAnimationFrame(armFrame)
    armFrame = undefined
  }

  const startRename = (source: TabRenameSource) =>
    dispatchRename({
      type: "edit.start",
      source,
      sessionID: props.session?.id,
      title: props.session?.title ?? "",
      enabled: !props.dragging,
    })

  // Reads the title's text first, so the machine saves what the field shows.
  const endRename = (type: "edit.submit" | "edit.blur") => {
    dispatchRename({ type: "edit.input", value: titleEl.textContent ?? "" })
    dispatchRename({ type, currentTitle: props.session?.title })
  }

  createEffect(() => {
    const sessionID = props.session?.id
    untrack(() => dispatchRename({ type: "session.changed", sessionID }))
  })

  onCleanup(() => dispatchRename({ type: "disposed" }))

  createEffect(() => {
    if (editing()) return

    if (!titleEl) return
    const value = title()

    if (value === undefined) return
    titleEl.textContent = value
  })

  createEffect(() => {
    if (!editing()) return

    const cleanup = makeEventListener(
      document,
      "pointerdown",
      (event) => {
        const target = event.target

        if (!(target instanceof Node)) return

        if (tabRoot.contains(target)) return
        endRename("edit.submit")
      },
      { capture: true },
    )

    onCleanup(cleanup)
  })

  const tab = () => (
    <div
      ref={(el) => {
        tabRoot = el

        if (Predicate.isFunction(props.ref)) props.ref(el)
      }}
      data-titlebar-tab
      data-slot="titlebar-tab-item"
      data-orientation={props.orientation ?? "horizontal"}
      data-title-overflow={titleOverflowing()}
      data-editing={editing()}
      data-avatar={props.hideAvatar ? "hidden" : undefined}
      class="group relative flex h-7 w-full min-w-0 select-none flex-row items-center gap-1.5 overflow-hidden whitespace-nowrap rounded-[6px] px-1.5 [container-type:inline-size]"
      classList={{ "tab-draggable": !!props.dragHandle, invisible: props.hidden }}
      data-active={props.active}
      data-status={status()}
      data-dragging={props.dragging}
      data-state={props.active || props.pressed ? "pressed" : undefined}
      onPointerEnter={() => hover(true)}
      onPointerLeave={() => hover(false)}
      onContextMenu={(event) => {
        if (editing()) return
        event.preventDefault()
        if (props.dragging || !selectTabContextMenu(event)) return
        changeMenu(true)
      }}
      onMouseDown={(event) => {
        if (event.button !== MIDDLE_MOUSE_BUTTON) return
        event.preventDefault()
        event.stopPropagation()
      }}
      onAuxClick={(event) => {
        if (event.button !== MIDDLE_MOUSE_BUTTON) return

        if (actions) return closeTab(event)

        if (!props.onMiddleClick) return
        event.preventDefault()
        event.stopPropagation()
        props.onMiddleClick()
      }}
    >
      <Show when={promptPulse()} keyed>
        <span data-slot="tab-prompt-pulse" aria-hidden="true" onAnimationEnd={() => setPromptPulse(0)} />
      </Show>
      <a
        data-slot="tab-link"
        data-titlebar-tab-link
        aria-current={props.active ? "page" : undefined}
        href={props.href}
        draggable={false}
        onDragStart={(event) => {
          event.preventDefault()
          event.stopPropagation()
        }}
        onMouseDown={(event) => {
          // Navigate on mousedown to shave the press-release delay off tab switches.
          if (event.button !== 0) return

          if (editing() || props.dragging) return

          if (props.suppressNavigation) return
          props.onNavigate()
        }}
        onClick={(event) => {
          event.preventDefault()

          // Mouse navigation already happened on mousedown; detail 0 means keyboard activation.
          if (event.detail > 0) return

          if (editing() || props.dragging) return

          if (props.suppressNavigation) return
          props.onNavigate()
        }}
        class="flex h-full min-w-0 flex-1 flex-row items-center gap-1.5 text-[13px] font-medium text-v2-text-text-faint group-data-[active='true']:text-v2-text-text-base group-data-[editing='true']:text-v2-text-text-base [-webkit-user-drag:none]"
      >
        <span data-slot="project-avatar-slot" class="flex size-4 shrink-0 items-center justify-center">
          <Show
            when={props.session?.location.directory ?? props.fallbackDirectory}
            fallback={
              <span class="block size-4 rounded-[3px] border border-v2-border-border-muted" aria-hidden="true" />
            }
          >
            {(directory) => (
              <SessionTabAvatarView
                project={project()}
                directory={directory()}
                unread={false}
                label={props.shortcut?.toString()}
              />
            )}
          </Show>
          <Show when={dotted()}>
            <span data-slot="tab-avatar-unread-dot" aria-hidden="true" />
          </Show>
        </span>
        <span
          ref={(el) => {
            titleEl = el
            titleEl.textContent = title() ?? ""
          }}
          data-slot="tab-title"
          data-titlebar-tab-title
          dir="auto"
          class="min-w-0 flex-1 outline-none leading-4"
          classList={{
            "overflow-hidden text-clip whitespace-nowrap": !editing(),
            "select-text": editing(),
          }}
          contenteditable={editing() ? "plaintext-only" : undefined}
          onDblClick={(event) => {
            event.preventDefault()
            event.stopPropagation()
            startRename("pointer")
          }}
          onKeyDown={(event) => {
            event.stopPropagation()

            if (event.key === "Enter") {
              event.preventDefault()
              endRename("edit.submit")

              return
            }

            if (event.key !== "Escape") return
            event.preventDefault()
            dispatchRename({ type: "edit.cancel" })
          }}
          onInput={() => dispatchRename({ type: "edit.input", value: titleEl.textContent ?? "" })}
          onBlur={() => endRename("edit.blur")}
          onPointerDown={(event) => {
            if (!editing()) return
            event.stopPropagation()
          }}
          onClick={(event) => {
            if (!editing()) return
            event.preventDefault()
          }}
        />
      </a>
      <Show when={props.label}>
        {(label) => (
          <span
            data-slot="tab-label"
            class="me-7 max-w-[40%] shrink-0 truncate text-[11px] leading-[var(--line-height-compact)] text-v2-text-text-faint"
          >
            {label()}
          </span>
        )}
      </Show>

      <TabActions
        actions={actions}
        dragHandle={props.dragHandle}
        dragging={props.dragging}
        disabled={editing()}
        status={
          <>
            <ActivityRing data-mark="busy" />
            <span data-mark="attention" data-slot="tab-status-dot" />
            <span data-mark="unread" data-slot="tab-status-dot" />
            <span data-mark="failed" data-slot="tab-status-dot" />
            <MutedIcon data-mark="muted" />
          </>
        }
      />
    </div>
  )

  return (
    <Menu
      modal={false}
      placement="bottom-end"
      gutter={4}
      open={selectTabMenuOpen(renameState())}
      onOpenChange={changeMenu}
    >
      <TabPreviewPopover
        trigger={tab()}
        orientation={props.orientation}
        open={popoverOpen() && !previewBlocked()}
        onOpenChange={(value) => {
          if (value && previewBlocked()) return
          setPopoverOpen(value)
        }}
        data={{
          projectName: projectName(),
          title: props.session?.title,
          path: previewPath(),
          serverName: serverLabel(),
        }}
      />
      <Menu.Portal>
        <Menu.Content
          onCloseAutoFocus={(event) => {
            // The title, not the trigger, takes focus while renaming.
            const current = untrack(renameState)

            if (!selectTabMenuRestoreFocus(current)) {
              event.preventDefault()
              clearTabMenuTriggerFocus(tabRoot)

              return
            }

            if (!isTabRenaming(current)) return
            event.preventDefault()

            if (current.status !== "arming") return
            focusTitle(!current.edited)
            armAfter(current.attempt, 1)
          }}
        >
          {"menu" in props ? (
            props.menu(() => startRename("menu"))
          ) : (
            <>
              <Show when={props.menuItems}>
                {(items) => (
                  <>
                    {items()()}
                    <Menu.Separator />
                  </>
                )}
              </Show>
              <Menu.Item disabled={!props.session} onSelect={() => startRename("menu")}>
                {language.t("common.rename")}
              </Menu.Item>
              <Show when={props.contextMenuExtra}>{(extra) => extra()()}</Show>
              <SessionReadMenuItem server={props.server} session={props.session} />
              <Menu.Separator />
              <SessionCopyMenu server={props.server} session={props.session} />
              <Menu.Item
                disabled={!props.session || exporter.exporting({ server: props.server, sessionID: props.session.id })}
                onSelect={() => {
                  const session = props.session

                  if (session) exporter.export({ server: props.server, sessionID: session.id })
                }}
              >
                {language.t("common.export")}…
              </Menu.Item>
              <Menu.Separator />
              <TabCloseMenuItems
                orientation={props.orientation}
                onClose={props.onClose}
                onCloseOthers={props.onCloseOthers}
                onCloseAfter={props.onCloseAfter}
              />
              <Menu.Separator />
              <Menu.Item disabled={!props.session} onSelect={props.onDelete}>
                {language.t("common.delete")}…
              </Menu.Item>
            </>
          )}
        </Menu.Content>
      </Menu.Portal>
    </Menu>
  )
}

/** The bell-slash a muted session shows where its status and close button sit. */
export function MutedIcon(props: { "data-mark"?: string; class?: string }) {
  return (
    <svg
      data-mark={props["data-mark"]}
      class={props.class}
      width="14"
      height="14"
      viewBox="0 0 16 16"
      fill="none"
      xmlns="http://www.w3.org/2000/svg"
      aria-hidden="true"
    >
      <path
        d="M11.8903 4.13451C11.8879 4.1287 11.8854 4.12291 11.8829 4.11711M11.8829 4.11711C11.2378 2.611 9.74194 1.55566 7.99993 1.55566C5.66838 1.55566 3.77771 3.44633 3.77771 5.77789V9.55566C3.77771 10.5379 2.98215 11.3334 1.99993 11.3334H4.6666M11.8829 4.11711L4.6666 11.3334M11.8829 4.11711L14.2222 1.77789M4.6666 11.3334L1.77771 14.2223M8.43744 11.3334H13.9999C13.0177 11.3334 12.2222 10.5379 12.2222 9.55566V7.54873M9.33327 13.675C9.06704 14.135 8.56962 14.4446 7.99993 14.4446C7.43024 14.4446 6.93282 14.135 6.6666 13.675"
        stroke="currentColor"
      />
    </svg>
  )
}

export function DraftTabItem(
  props: TabCloseActions & {
    ref?: Ref<HTMLDivElement>
    href: string
    title: string
    shortcut?: number
    /** A faint trailing label, such as the tab's server. */
    label?: string
    active?: boolean
    onNavigate: () => void
    suppressNavigation?: boolean
    dragging?: boolean
    pressed?: boolean
    hidden?: boolean
    orientation?: "horizontal" | "vertical"
    contextMenuExtra?: () => JSX.Element
    dragHandle?: {
      ref?: Ref<HTMLButtonElement>
      onKeyDown?: JSX.EventHandler<HTMLButtonElement, KeyboardEvent>
      onBlur?: JSX.EventHandler<HTMLButtonElement, FocusEvent>
    }
  },
) {
  const [menu, setMenu] = createStore({ open: false, restoreFocus: true })
  let tabRoot!: HTMLDivElement
  const closeTab = (event: MouseEvent) => {
    event.preventDefault()
    event.stopPropagation()
    props.onClose()
  }

  dismissMenuOnScroll(
    () => tabRoot,
    () => menu.open,
    () => setMenu({ open: false, restoreFocus: false }),
  )

  return (
    <Menu
      modal={false}
      placement="bottom-end"
      gutter={4}
      open={menu.open}
      onOpenChange={(open) => {
        setMenu("open", open)
        if (open) setMenu("restoreFocus", true)
      }}
    >
      <div
        ref={(el) => {
          tabRoot = el

          if (Predicate.isFunction(props.ref)) props.ref(el)
        }}
        data-titlebar-tab
        data-slot="titlebar-tab-item"
        data-orientation={props.orientation ?? "horizontal"}
        data-active={props.active}
        data-dragging={props.dragging}
        data-state={props.active || props.pressed ? "pressed" : undefined}
        class="group relative flex h-7 w-full min-w-0 flex-row items-center gap-1.5 overflow-hidden rounded-[6px] px-1.5 [container-type:inline-size] whitespace-nowrap"
        classList={{ "tab-draggable": !!props.dragHandle, invisible: props.hidden }}
        onContextMenu={(event) => {
          event.preventDefault()
          if (props.dragging || !selectTabContextMenu(event)) return
          setMenu({ open: true, restoreFocus: true })
        }}
        onMouseDown={(event) => {
          if (event.button !== MIDDLE_MOUSE_BUTTON) return
          event.preventDefault()
          event.stopPropagation()
        }}
        onAuxClick={(event) => {
          if (event.button !== MIDDLE_MOUSE_BUTTON) return
          closeTab(event)
        }}
      >
        <a
          data-slot="tab-link"
          data-titlebar-tab-link
          href={props.href}
          draggable={false}
          onDragStart={(event) => {
            event.preventDefault()
            event.stopPropagation()
          }}
          onMouseDown={(event) => {
            // Navigate on mousedown to shave the press-release delay off tab switches.
            if (event.button !== 0) return

            if (props.dragging || props.suppressNavigation) return
            props.onNavigate()
          }}
          onClick={(event) => {
            event.preventDefault()

            // Mouse navigation already happened on mousedown; detail 0 means keyboard activation.
            if (event.detail > 0) return

            if (props.dragging || props.suppressNavigation) return
            props.onNavigate()
          }}
          class="flex h-full min-w-0 flex-1 flex-row items-center gap-1.5 text-[13px] font-medium text-v2-text-text-faint group-data-[active='true']:text-v2-text-text-base [-webkit-user-drag:none]"
        >
          <span class="relative flex size-4 shrink-0 items-center justify-center">
            <svg
              data-slot="tab-icon-face"
              class="text-v2-icon-icon-muted group-data-[active='true']:text-v2-icon-icon-base"
              width="16"
              height="16"
              viewBox="0 0 16 16"
              fill="none"
              xmlns="http://www.w3.org/2000/svg"
              aria-hidden="true"
            >
              <path
                d="M9.00002 13.5H14M2.60419 10.9167V13.3958H5.08335L13.3959 5.08333L10.9167 2.60416L2.60419 10.9167Z"
                stroke="currentColor"
              />
            </svg>
            <Show when={props.shortcut}>
              {(shortcut) => (
                <span data-slot="tab-shortcut-face" aria-hidden="true">
                  <ProjectAvatar fallback="" label={shortcut().toString()} variant="outline" />
                </span>
              )}
            </Show>
          </span>
          <span
            data-titlebar-tab-title
            class="min-w-0 flex-1 overflow-hidden text-clip whitespace-nowrap outline-none leading-4"
          >
            {props.title}
          </span>
        </a>
        <Show when={props.label}>
          {(label) => (
            <span
              data-slot="tab-label"
              class="me-7 max-w-[40%] shrink-0 truncate text-[11px] leading-[var(--line-height-compact)] text-v2-text-text-faint"
            >
              {label()}
            </span>
          )}
        </Show>
        <TabActions actions={props} dragHandle={props.dragHandle} dragging={props.dragging} />
      </div>
      <Menu.Portal>
        <Menu.Content
          onCloseAutoFocus={(event) => {
            if (menu.restoreFocus) return
            event.preventDefault()
            clearTabMenuTriggerFocus(tabRoot)
          }}
        >
          <Show when={props.contextMenuExtra}>
            {(extra) => (
              <>
                {extra()()}
                <Menu.Separator />
              </>
            )}
          </Show>
          <TabCloseMenuItems
            orientation={props.orientation}
            onClose={props.onClose}
            onCloseOthers={props.onCloseOthers}
            onCloseAfter={props.onCloseAfter}
          />
        </Menu.Content>
      </Menu.Portal>
    </Menu>
  )
}
