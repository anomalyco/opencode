import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { Loader } from "@opencode/ui/loader"
import { Menu } from "@opencode/ui/menu"
import { MenuScroll } from "@opencode/ui/menu-scroll"
import { hasProviderIcon, ProviderIcon } from "@opencode/ui/provider-icon"
import { Tooltip } from "@opencode/ui/tooltip"
import { SessionProgressIndicatorV2 } from "@opencode/session-ui/v2/session-progress-indicator-v2"
import type { ShellOutputInput, ShellOutputOutput } from "@opencode/client/promise"
import { stripAnsi } from "@opencode/session-ui/tools/ansi"
import { makeEventListener } from "@solid-primitives/event-listener"
import { Key } from "@solid-primitives/keyed"
import { Match } from "effect"
import { createEffect, createMemo, createSignal, on, onCleanup, Show, untrack } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { useSettings } from "@/settings/model"
import { composerLanePlacement, useComposerLaneAlignment } from "./composer-lane"
import { createShellPanel, createShellTail } from "./shell-panel"
import type { ShellEnd } from "./shell-panel-machine"
import "./activity-chips.css"

export type SessionActivityModel = {
  providerIcon?: string
  name: string
  variant?: string
}

export type SessionActivityItem = {
  key: string
  label?: string
  agent?: string
  target: string
  // When the work started running, from the server's record of it.
  started: number
} & (
  | {
      type: "subagent"
      sessionID: string
      model?: SessionActivityModel
      // Running jobs in its tree, which its Stop cancels.
      jobs?: readonly string[]
    }
  | { type: "shell" }
  | { type: "script" }
  | { type: "image" | "video" }
)

/** Reuses unchanged item references (and the previous array when every entry matches) so keyed rows stay quiet. */
export function reuseActivityItems(previous: SessionActivityItem[], next: SessionActivityItem[]) {
  if (previous.length === 0 && next.length === 0) return previous

  const byKey = new Map(previous.map((item) => [item.key, item]))
  let unchanged = previous.length === next.length

  const merged = next.map((item, index) => {
    const existing = byKey.get(item.key)

    if (existing && sameActivityItem(existing, item)) {
      if (previous[index] !== existing) unchanged = false

      return existing
    }

    unchanged = false

    return item
  })

  return unchanged ? previous : merged
}

function sameActivityItem(a: SessionActivityItem, b: SessionActivityItem) {
  if (
    a.type !== b.type ||
    a.key !== b.key ||
    a.label !== b.label ||
    a.agent !== b.agent ||
    a.target !== b.target ||
    a.started !== b.started
  )
    return false

  if (a.type !== "subagent" || b.type !== "subagent") return true

  if (a.sessionID !== b.sessionID || !sameActivityModel(a.model, b.model)) return false

  const aJobs = a.jobs
  const bJobs = b.jobs

  if (aJobs === bJobs) return true

  if (!aJobs || !bJobs || aJobs.length !== bJobs.length) return false

  return aJobs.every((job, index) => job === bJobs[index])
}

function sameActivityModel(a: SessionActivityModel | undefined, b: SessionActivityModel | undefined) {
  if (a === b) return true

  if (!a || !b) return false

  return a.providerIcon === b.providerIcon && a.name === b.name && a.variant === b.variant
}

type DurationKey =
  | "ui.message.duration.seconds"
  | "ui.message.duration.minutesSeconds"
  | "ui.message.duration.hoursMinutes"

// 12s, 1m 05s, 1h 02m: the trailing unit is padded so ticking keeps the same digit count.
export function formatElapsed(ms: number, t: (key: DurationKey, params: Record<string, string>) => string) {
  const total = Math.max(0, Math.floor(ms / 1000))
  const pad = (value: number) => String(value).padStart(2, "0")

  if (total < 60) return t("ui.message.duration.seconds", { count: String(total) })

  if (total < 3600)
    return t("ui.message.duration.minutesSeconds", {
      minutes: String(Math.floor(total / 60)),
      seconds: pad(total % 60),
    })

  return t("ui.message.duration.hoursMinutes", {
    hours: String(Math.floor(total / 3600)),
    minutes: pad(Math.floor(total / 60) % 60),
  })
}

// Live work above the composer, one capsule like the iOS app's background-work summary, in the composer lane.
export function SessionActivityChips(props: {
  subagents: readonly SessionActivityItem[]
  shells: readonly SessionActivityItem[]
  scripts?: readonly SessionActivityItem[]
  media?: readonly SessionActivityItem[]
  shell: {
    directory: string
    output: (input: ShellOutputInput) => Promise<ShellOutputOutput>
    ended: Parameters<typeof createShellPanel>[0]["ended"]
  }
  onOpen: (item: Extract<SessionActivityItem, { type: "subagent" }>) => void
  onStop: (item: SessionActivityItem) => Promise<boolean>
  // The menu closed with nothing left running, so the capsule and its trigger are gone; focus goes to the composer.
  onEmpty: () => void
}) {
  const language = useLanguage()
  const settings = useSettings()

  const rows = new Map<string, HTMLElement>()
  let content: HTMLElement | undefined
  let back: HTMLElement | undefined

  const panel = createShellPanel({
    enabled: () => settings.general.backgroundActivity() !== "off",
    subagents: () => props.subagents,
    shells: () => props.shells,
    scripts: () => props.scripts ?? [],
    media: () => props.media ?? [],
    stop: props.onStop,
    ended: props.shell.ended,
    focus: {
      // Opening a shell moves focus to its back arrow.
      back: () => back?.focus(),
      // Back on the list, focus returns to that shell's row, or to the first row once the shell has left the list.
      row: (key) => {
        const row = rows.get(key)

        if (row?.isConnected) return row.focus()
        content?.querySelector<HTMLElement>('[role="menuitem"]')?.focus()
      },
      empty: () => {
        const active = document.activeElement

        if (!active || active === document.body || !active.isConnected) props.onEmpty()
      },
      // Stop gives way to how the shell ended; keep focus in the panel when it held Stop.
      ended: () => {
        const active = document.activeElement

        if (!active || active === document.body || !active.isConnected || active.matches('[role="menu"]')) back?.focus()
      },
    },
  })

  const view = panel.view

  const counts = createMemo(() => view().counts, undefined, {
    equals: (previous, next) =>
      previous.subagents === next.subagents &&
      previous.scripts === next.scripts &&
      previous.media === next.media &&
      previous.shells === next.shells,
  })

  const active = () => view().active

  const alignment = useComposerLaneAlignment()

  const row = (item: () => SessionActivityItem, closeOnSelect: boolean) => ({
    // A shell opens its own panel in place; a subagent opens where it runs.
    closeOnSelect,
    onSelect: () => {
      const current = item()

      if (current.type === "shell") return panel.open(current)

      if (current.type === "subagent") props.onOpen(current)
    },
    onKeyDown: (event: KeyboardEvent) => {
      if (event.key !== "Delete" && event.key !== "Backspace") return

      event.preventDefault()
      panel.stop(item())
    },
  })

  const rowStopping = (key: string) => view().stoppingKeys[key] !== undefined

  const registerRow = (key: string) => (element: HTMLElement) => {
    rows.set(key, element)
    onCleanup(() => {
      if (rows.get(key) === element) rows.delete(key)
    })
  }

  // One clock for every row, ticking only while the panel is open and something still runs.
  const [now, setNow] = createSignal(Date.now())
  const clockRunning = createMemo(() => view().clockRunning)
  createEffect(() => {
    if (!clockRunning()) return

    setNow(Date.now())
    const timer = setInterval(() => setNow(Date.now()), 1000)
    onCleanup(() => clearInterval(timer))
  })

  // A row's model tooltip sits beside the row on its leading side, so it covers no other row. Without room
  // there or on the far side, it goes above the row as a last resort.
  const rtl = () => language.direction() === "rtl"

  // Whether the keyboard moved the highlight last, so a row it highlights shows its model tooltip.
  const [keyboard, setKeyboard] = createSignal(false)
  makeEventListener(window, "keydown", () => setKeyboard(true), { capture: true })
  makeEventListener(window, "pointermove", () => setKeyboard(false), { capture: true, passive: true })

  // The run time and the stop button share the row's end; hovering a row swaps one for the other.
  const end = (item: () => SessionActivityItem) => {
    const key = untrack(() => item().key)

    const stopLabel = language.t(
      Match.value(untrack(() => item().type)).pipe(
        Match.when("shell", () => "session.running.stop.shell" as const),
        Match.when("script", () => "session.running.stop.script" as const),
        Match.when("image", () => "session.running.stop.image" as const),
        Match.when("video", () => "session.running.stop.video" as const),
        Match.orElse(() => "session.running.stop.subagent" as const),
      ),
    )

    return (
      <span data-slot="session-activity-end">
        <span
          data-slot="session-activity-elapsed"
          dir="auto"
          class="text-[11px] tabular-nums whitespace-nowrap text-v2-text-text-muted"
        >
          {formatElapsed(now() - item().started, language.t)}
        </span>
        {/* The row selects on press, so the stop button keeps its pointer events to itself. */}
        <IconButton
          type="button"
          size="small"
          variant="ghost-muted"
          tabIndex={-1}
          data-slot="session-activity-stop"
          icon={rowStopping(key) ? <Loader /> : <Icon name="close" />}
          aria-label={stopLabel}
          aria-disabled={rowStopping(key) || undefined}
          aria-busy={rowStopping(key) || undefined}
          onPointerDown={(event) => {
            event.preventDefault()
            event.stopPropagation()
          }}
          onPointerUp={(event) => event.stopPropagation()}
          onClick={(event) => {
            event.stopPropagation()
            panel.stop(item())
          }}
        />
      </span>
    )
  }

  const label = () => language.activitySummary(counts())

  // Each session mounts its own composer, so a capsule that is already there on a switch stays at rest; only work
  // that starts while the session is open fades in.
  return (
    <Show when={active()}>
      <div data-component="session-activity-chips" class="flex min-w-0 shrink items-center">
        <Menu gutter={8} placement={composerLanePlacement(alignment())} open={view().open} onOpenChange={panel.toggle}>
          <Menu.Trigger
            as="button"
            type="button"
            data-slot="session-activity-chip"
            aria-label={label()}
            data-composer-pill
            class="tabular-nums duration-150 ease-out motion-reduce:animate-none"
            classList={{ "animate-in fade-in": view().enter }}
          >
            <span data-composer-pill-icon class="flex size-4 shrink-0 items-center justify-center">
              <SessionProgressIndicatorV2 />
            </span>
            <span data-slot="session-activity-summary" class="flex min-w-0 items-center gap-2 overflow-hidden">
              {language.activitySummaryRich(counts(), (text) => (
                <span class="truncate">
                  <bdi>{text}</bdi>
                </span>
              ))}
            </span>
          </Menu.Trigger>
          <Menu.Portal>
            <Menu.Content
              data-slot="session-activity-panel"
              data-focus-scope
              data-view={view().shell ? "shell" : "list"}
              aria-label={label()}
              ref={content}
            >
              <Show
                when={view().shell}
                fallback={
                  <MenuScroll>
                    <Key each={props.subagents} by="key">
                      {(item) => {
                        const handlers = row(item, true)

                        const model = () => {
                          const current = item()

                          return current.type === "subagent" ? current.model : undefined
                        }

                        const variant = () => {
                          const value = model()?.variant

                          return value && value !== "default" ? value : undefined
                        }

                        const providerIcon = () => {
                          const id = model()?.providerIcon

                          return id && id !== "synthetic" && hasProviderIcon(id) ? id : undefined
                        }

                        // The whole row is the tooltip's trigger. It opens on hover after the usual delay, and at once when the
                        // keyboard highlights the row: focus lands on the menu item inside, which the trigger does not open for.
                        const [focused, setFocused] = createSignal(false)

                        return (
                          <Tooltip
                            inactive={!model()}
                            forceOpen={focused() && keyboard() ? true : undefined}
                            placement={rtl() ? "right" : "left"}
                            flip={`${rtl() ? "left" : "right"} top-start bottom-start`}
                            gutter={9}
                            value={
                              <span data-slot="session-activity-model-tooltip">
                                <bdi dir="auto">{model()?.name}</bdi>
                                <Show when={variant()}>
                                  {(effort) => <span class="capitalize opacity-[0.66]"> {effort()}</span>}
                                </Show>
                              </span>
                            }
                            class="session-activity-row-tooltip"
                          >
                            <Menu.Item {...handlers} onFocus={() => setFocused(true)} onBlur={() => setFocused(false)}>
                              <Show
                                when={model()}
                                fallback={<SessionProgressIndicatorV2 class="shrink-0 text-v2-icon-icon-muted" />}
                              >
                                {(info) => (
                                  <span
                                    data-slot="session-activity-model-icon"
                                    aria-label={[info().name, variant()].filter(Boolean).join(" ")}
                                    role="img"
                                  >
                                    <Show
                                      when={providerIcon()}
                                      fallback={<SessionProgressIndicatorV2 class="text-v2-icon-icon-muted" />}
                                    >
                                      {(id) => <ProviderIcon id={id()} width={16} height={16} aria-hidden="true" />}
                                    </Show>
                                  </span>
                                )}
                              </Show>
                              <div
                                data-slot="session-activity-headline"
                                class="flex min-w-0 flex-1 items-center gap-1.5"
                              >
                                <span class="shrink-0 font-[530]">
                                  <bdi>
                                    {(() => {
                                      const agent = item().agent

                                      return agent
                                        ? `${agent[0].toUpperCase()}${agent.slice(1)}`
                                        : language.t("ui.tool.agent.default")
                                    })()}
                                  </bdi>
                                </span>
                                <span dir="auto" class="min-w-0 flex-1 truncate text-v2-text-text-muted">
                                  {item().label}
                                </span>
                              </div>
                              {end(item)}
                            </Menu.Item>
                          </Tooltip>
                        )
                      }}
                    </Key>
                    <Show when={props.subagents.length > 0 && counts().scripts + counts().media + counts().shells > 0}>
                      <Menu.Separator />
                    </Show>
                    <Key each={[...(props.scripts ?? []), ...(props.media ?? [])]} by="key">
                      {(item) => {
                        const handlers = row(item, false)
                        const key = untrack(() => item().key)

                        return (
                          <Menu.Item {...handlers} ref={registerRow(key)}>
                            <Icon
                              name={Match.value(item().type).pipe(
                                Match.when("image", () => "outline-photo" as const),
                                Match.when("video", () => "outline-video" as const),
                                Match.orElse(() => "code" as const),
                              )}
                              class="shrink-0 text-v2-icon-icon-muted"
                            />
                            <span
                              dir={item().type === "script" ? "ltr" : "auto"}
                              class="min-w-0 flex-1 truncate text-[13px] text-v2-text-text-base"
                              classList={{ "font-mono tracking-[-0.04px]": item().type === "script" }}
                            >
                              {item().label}
                            </span>
                            {end(item)}
                          </Menu.Item>
                        )
                      }}
                    </Key>
                    <Key each={props.shells} by="key">
                      {(item) => {
                        const handlers = row(item, false)
                        const key = untrack(() => item().key)

                        return (
                          <Menu.Item {...handlers} ref={registerRow(key)}>
                            <Icon name="terminal" class="shrink-0 text-v2-icon-icon-muted" />
                            <span
                              dir="ltr"
                              class="min-w-0 flex-1 truncate font-mono text-[13px] tracking-[-0.04px] text-v2-text-text-base"
                            >
                              {item().label}
                            </span>
                            {end(item)}
                          </Menu.Item>
                        )
                      }}
                    </Key>
                  </MenuScroll>
                }
              >
                {(shell) => (
                  <>
                    <div data-slot="session-activity-shell-header">
                      <Menu.Item
                        data-slot="session-activity-back"
                        aria-label={language.t("session.activity.shell.back")}
                        closeOnSelect={false}
                        onSelect={panel.back}
                        ref={(el: HTMLElement) => (back = el)}
                      >
                        <Icon name="arrow-left" />
                      </Menu.Item>
                      <span dir="ltr" data-slot="session-activity-shell-command" class="min-w-0 flex-1 truncate">
                        {shell().label}
                      </span>
                      <span
                        data-slot="session-activity-elapsed"
                        dir="auto"
                        class="text-[11px] tabular-nums whitespace-nowrap text-v2-text-text-muted"
                      >
                        {formatElapsed((view().end?.completed ?? now()) - shell().started, language.t)}
                      </span>
                      <Show
                        when={view().end}
                        fallback={
                          <Menu.Item
                            data-slot="session-activity-shell-stop"
                            closeOnSelect={false}
                            aria-disabled={view().stopDisabled || undefined}
                            onSelect={() => panel.stop()}
                          >
                            {language.t(
                              view().stopping ? "session.activity.shell.stopping" : "session.activity.shell.stop",
                            )}
                          </Menu.Item>
                        }
                      >
                        {(end) => (
                          <span
                            data-slot="session-activity-shell-status"
                            data-failed={
                              end().status === "timeout" || (end().status === "exited" && !!end().exit) || undefined
                            }
                            role="status"
                          >
                            {endLabel(end(), language.t)}
                          </span>
                        )}
                      </Show>
                    </div>
                    <ShellTail
                      id={shell().target}
                      directory={props.shell.directory}
                      running={view().tailRunning}
                      load={props.shell.output}
                    />
                  </>
                )}
              </Show>
            </Menu.Content>
          </Menu.Portal>
        </Menu>
      </div>
    </Show>
  )
}

function endLabel(end: ShellEnd, t: ReturnType<typeof useLanguage>["t"]) {
  if (end.status === "timeout") return t("session.activity.shell.timeout")

  if (end.status === "killed") return t("session.activity.shell.killed")

  if (end.exit === undefined) return t("session.activity.shell.exited")

  return t("session.activity.shell.exitCode", { code: String(end.exit) })
}

const TAIL_LINES = 14

// The last lines of a shell's output, read the way the timeline reads it: escape codes stripped, carriage returns as
// line breaks.
function ShellTail(props: {
  id: string
  directory: string
  running: boolean
  load: (input: ShellOutputInput) => Promise<ShellOutputOutput>
}) {
  const language = useLanguage()

  const output = createShellTail({
    id: () => props.id,
    directory: () => props.directory,
    running: () => props.running,
    load: props.load,
  })

  const tail = createMemo(() =>
    stripAnsi(output()).replace(/\r\n?/g, "\n").trimEnd().split("\n").slice(-TAIL_LINES).join("\n"),
  )

  let scroller: HTMLDivElement | undefined
  // Wrapped lines can outgrow the box; keep the newest output in view.
  createEffect(
    on(tail, () => {
      if (scroller) scroller.scrollTop = scroller.scrollHeight
    }),
  )

  return (
    <div data-slot="session-activity-shell-output" data-scrollable ref={scroller}>
      <Show
        when={tail()}
        fallback={<span data-slot="session-activity-shell-empty">{language.t("session.activity.shell.empty")}</span>}
      >
        <pre dir="ltr">
          <code>{tail()}</code>
        </pre>
      </Show>
    </div>
  )
}
