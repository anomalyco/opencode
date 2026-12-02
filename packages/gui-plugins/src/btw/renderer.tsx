import { createMemo, lazy, onCleanup, Show, Suspense } from "solid-js"
import { Icon } from "@opencode/ui/icon"
import { Command, createKeyed, usePanel, type PanelTab, type Plugin, type SessionRef } from "@opencode/plugin/gui"
import { BuiltinPanel, onIdle } from "@opencode/plugin/gui/builtin"
import type Btw from "./index"
import type { BtwTabView } from "./machine"
import { createBtw } from "./model"

const setup: Plugin.Setup<typeof Btw> = (ctx) => {
  const SessionBtwPanel = lazy(() => import("./panel"))
  onCleanup(onIdle(() => void SessionBtwPanel.preload()))
  const layout = ctx.layout
  const sessions = ctx.sessions
  const btw = createBtw(ctx)
  // Changes when a session mounts or unmounts, not on every switch between sessions.
  const mounted = createMemo(() => !!sessions.current())

  // Tab objects per session, reused so strip updates and session switches do not rebuild a trigger.
  const tabs = new Map<string, Map<string, PanelTab>>()
  const owners = new WeakMap<PanelTab, SessionRef>()
  const title = (view: BtwTabView) => (view.status === "ready" ? view.question : ctx.t("tab.title"))

  // Drops the tab objects and chats of sessions whose shell tab closed.
  createKeyed(
    () => [...sessions.list().map((session) => session.key), sessions.current()?.key].join("\u0000"),
    () => {
      const keep = new Set(
        [...sessions.list().map((session) => session.key), sessions.current()?.key].filter(
          (key): key is string => key !== undefined,
        ),
      )

      tabs.forEach((_cache, key) => {
        if (!keep.has(key)) tabs.delete(key)
      })
      btw.prune(keep)
    },
  )

  ctx.add(
    Command,
    (): Command => ({
      id: "ask",
      title: ctx.t("command.title"),
      description: ctx.t("command.description"),
      group: ctx.t("command.category.session"),
      section: "session",
      slash: { name: "btw", arguments: true },
      hidden: true,
      // Offered only while a session is open in a desktop-width window.
      enabled: !layout.narrow() && mounted(),
      run: (input) => btw.ask(input),
    }),
  )

  ctx.add(BuiltinPanel, {
    id: "main",
    region: "side",
    transient: true,
    // Layouts saved before plugins store the tab as "btw"; as a panel key it leaves like any unlisted transient tab.
    legacy: { btw: "main" },
    // One tab per question. A restored tab stays listed but hidden until the session's store loads so restore keeps
    // it; afterwards a tab without a stored question leaves the strip. A question asked here shows at once.
    list: (input) => {
      if (input.open.length === 0) return []

      // The strip is shared by the shell tab, but each question belongs to the session that asked it.
      const routed = input.session

      const candidates = [
        routed,
        ...sessions.list().filter((session) => session.tab === routed.tab && session.key !== routed.key),
      ]

      return input.open.flatMap((id) => {
        const session =
          candidates.find((candidate) => btw.tab(candidate, id).status === "ready") ??
          candidates.find((candidate) => btw.tab(candidate, id).status === "loading")

        if (!session) return []

        const cache = tabs.get(session.key) ?? new Map<string, PanelTab>()
        tabs.set(session.key, cache)

        const existing = cache.get(id)

        if (existing) return [existing]

        const tab: PanelTab = {
          id,
          get title() {
            return title(btw.tab(session, id))
          },
          get hidden() {
            return btw.tab(session, id).status === "loading"
          },
          label: () => (
            <div class="flex min-w-0 items-center gap-1.5">
              <Icon name="comment" class="shrink-0" />
              <span class="truncate">{title(btw.tab(session, id))}</span>
              <Show when={btw.unread(session, id)}>
                <span
                  role="img"
                  aria-label={ctx.t("tab.unread")}
                  class="size-1.5 shrink-0 rounded-full bg-v2-state-fg-info"
                />
              </Show>
            </div>
          ),
        }

        cache.set(id, tab)
        owners.set(tab, session)

        return [tab]
      })
    },
    render: (props) => {
      const panel = usePanel()
      const owner = () => owners.get(props.tab)
      createKeyed(
        () => panel.visible() && props.tab,
        (tab) => {
          const session = owners.get(tab)

          if (session) btw.seen(session, tab.id)
        },
      )

      return (
        <Show when={owner()}>
          {(session) => (
            <Suspense>
              <SessionBtwPanel btw={btw} session={session()} id={props.tab.id} />
            </Suspense>
          )}
        </Show>
      )
    },
    close: (input) => {
      const session = owners.get(input.tab)

      if (!session) return

      btw.remove(session, input.tab.id)
      tabs.get(session.key)?.delete(input.tab.id)
    },
  })
}

export default setup
