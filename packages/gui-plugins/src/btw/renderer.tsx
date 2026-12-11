import { createMemo, lazy, Match, onCleanup, Show, Suspense, Switch } from "solid-js"
import { showToast } from "@opencode/ui/toast"
import { Icon } from "@opencode/ui/icon"
import { Command, createKeyed, usePanel, type MountedSession, type PanelTab, type Plugin } from "@opencode/plugin/gui"
import { BuiltinPanel, onIdle } from "@opencode/plugin/gui/builtin"
import type Btw from "./index"
import type { BtwTabView } from "./machine"
import { createBtw } from "./model"
import { isThreadTab, THREADS_TAB } from "./side"

const setup: Plugin.Setup<typeof Btw> = (ctx) => {
  const SessionBtwPanel = lazy(() => import("./panel"))
  const SideThreadPanel = lazy(() => import("./thread").then((module) => ({ default: module.SideThreadPanel })))
  const SideThreadsPanel = lazy(() => import("./thread").then((module) => ({ default: module.SideThreadsPanel })))
  onCleanup(onIdle(() => void SessionBtwPanel.preload()))
  const layout = ctx.layout
  const sessions = ctx.sessions
  const btw = createBtw(ctx)
  // Changes when a session mounts or unmounts, not on every switch between sessions.
  const mounted = createMemo(() => !!sessions.current())

  // With side threads, a question forks the session into a thread that runs on the server, one tab each.
  const sideThreads = (session: MountedSession) =>
    session.server.data.location.flag("side_threads", { directory: session.directory })

  createKeyed(
    () => {
      const session = sessions.current()

      return session && `${session.server.id}\n${session.directory}`
    },
    () => {
      const session = sessions.current()

      if (session) void session.server.data.location.flags.sync({ directory: session.directory }).catch(() => undefined)
    },
  )

  const openThread = (session: MountedSession, id: string) => layout.open(`${ctx.id}:${id}`, session, { tab: "select" })

  const ask = (input?: string) => {
    const session = sessions.current()

    if (!session?.id || !sideThreads(session)) return btw.ask(input)
    const question = input?.trim()

    if (!question) return openThread(session, THREADS_TAB)
    // Asked from a thread opened as a session, the question still forks its main session.
    const fork = session.server.data.session.get(session.id)?.fork
    const sessionID = fork?.side ? fork.sessionID : session.id

    void session.server.client.experimental.session.side.create({ sessionID, question }).then(
      (thread) => {
        if (ctx.signal.aborted) return
        session.server.data.session.remember(thread)
        openThread(session, thread.id)
      },
      () => {
        if (!ctx.signal.aborted) showToast({ title: ctx.t("common.requestFailed") })
      },
    )
  }

  // Tab objects per session, reused so strip updates and session switches do not rebuild a trigger.
  const tabs = new Map<string, Map<string, PanelTab>>()
  const title = (view: BtwTabView) => (view.status === "ready" ? view.question : ctx.t("tab.title"))

  const tabTitle = (session: MountedSession, id: string) => {
    if (id === THREADS_TAB) return ctx.t("threads.title")

    if (isThreadTab(id)) return session.server.data.session.get(id)?.title ?? ctx.t("tab.title")

    return title(btw.tab(session, id))
  }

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
      run: (input) => ask(input),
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

      const session = input.session
      const cache = tabs.get(session.key) ?? new Map<string, PanelTab>()
      tabs.set(session.key, cache)

      return input.open.flatMap((id) => {
        if (!isThreadTab(id) && id !== THREADS_TAB && btw.tab(session, id).status === "missing") return []

        const existing = cache.get(id)

        if (existing) return [existing]

        const tab: PanelTab = {
          id,
          get title() {
            return tabTitle(session, id)
          },
          get hidden() {
            return !isThreadTab(id) && id !== THREADS_TAB && btw.tab(session, id).status === "loading"
          },
          label: (state) => (
            <div class="flex min-w-0 items-center gap-1.5">
              <Icon name="comment" class="shrink-0" />
              <span class="truncate">{tabTitle(state.session, id)}</span>
              <Show when={btw.unread(state.session, id)}>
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

        return [tab]
      })
    },
    render: (props) => {
      const panel = usePanel()
      createKeyed(
        () => panel.visible() && props.tab.id,
        (id) => btw.seen(props.session, id),
      )

      return (
        <Suspense>
          <Switch fallback={<SessionBtwPanel btw={btw} session={props.session} id={props.tab.id} />}>
            <Match when={props.tab.id === THREADS_TAB}>
              <SideThreadsPanel session={props.session} onOpen={(id) => openThread(props.session, id)} />
            </Match>
            <Match when={isThreadTab(props.tab.id)}>
              <SideThreadPanel session={props.session} threadID={props.tab.id} />
            </Match>
          </Switch>
        </Suspense>
      )
    },
    close: (input) => {
      // A side thread stays on the server, listed under its session, when its tab closes.
      if (!isThreadTab(input.tab.id) && input.tab.id !== THREADS_TAB) btw.remove(input.session, input.tab.id)
      tabs.get(input.session.key)?.delete(input.tab.id)
    },
  })
}

export default setup
