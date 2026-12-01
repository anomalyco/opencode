import { Show, createEffect, createMemo, onCleanup, untrack } from "solid-js"
import { Button } from "@opencode/ui/button"
import { useDialog } from "@opencode/ui/context/dialog"
import { Dialog, DialogFooter, DialogHeader, DialogTitleGroup } from "@opencode/ui/dialog"
import { getFilename } from "@opencode/util/path"
import { useLanguage } from "@/runtime/i18n/language"
import { usePlatform } from "@/runtime/platform/platform"
import { usePluginServers } from "@/runtime/plugin/servers"
import { ServerConnection, useServers } from "@/runtime/server/registry"
import { useGlobal } from "@/runtime/server/runtime"
import { useTabs } from "@/shell/tabs/tabs"
import {
  INITIAL_DEEP_LINK_STATE,
  transitionDeepLinks,
  type DeepLink,
  type DeepLinkEffect,
  type DeepLinkEvent,
  type FolderDeepLink,
} from "./machine"
import { promptPreview } from "./prompt-preview"

/** Opens the `opencode://` links the desktop app receives, for as long as the shell lives. */
export function useDeepLinks() {
  const platform = usePlatform()
  const servers = useServers()
  const global = useGlobal()
  const tabs = useTabs()
  const dialog = useDialog()
  const pluginServers = usePluginServers()

  const own = createMemo(() => servers.list.find(ServerConnection.builtin))

  // The app's own server can open projects: connected, with its project list loaded. Tabs opened before the window's
  // tabs hydrate would be replaced by them, and a session lookup can only reach plugin servers once they're listed.
  const ready = createMemo(() => {
    const conn = own()
    const ctx = conn && global.serverCtx(ServerConnection.key(conn))

    if (!tabs.ready() || !pluginServers.ready()) return false

    return !!ctx && ctx.sdk.connection.status() === "connected" && ctx.sync.project.ready()
  })

  const machine = { state: INITIAL_DEEP_LINK_STATE }

  const dispatch = (event: DeepLinkEvent) => {
    const next = transitionDeepLinks(machine.state, event)
    machine.state = next.state
    next.effects.forEach(run)
  }

  // Each link opens after the one before it, so the tabs open in the order the links came and the last one is in front.
  const opening = { last: Promise.resolve() }

  const run = (effect: DeepLinkEffect) => {
    if (effect.type === "ask") return ask(effect)

    open(effect.link)
  }

  // Accepting closes the dialog, which reports a decline as it starts closing; the attempt makes that harmless.
  const ask = (effect: Extract<DeepLinkEffect, { type: "ask" }>) => {
    const attempt = effect.attempt

    void dialog.push(
      () => <DialogOpenDeepLink link={effect.link} onOpen={() => dispatch({ type: "link.accepted", attempt })} />,
      () => dispatch({ type: "link.declined", attempt }),
    )
  }

  const open = (link: DeepLink) => {
    const conn = untrack(own)

    if (!conn) return
    const server = ServerConnection.key(conn)

    opening.last = opening.last.then(() => openLink(server, link))
    // A tab that failed to open must not stop the links after it.
    opening.last = opening.last.catch((error) => console.error("[deep-links] failed to open", error))
  }

  const openLink = async (own: ServerConnection.Key, link: DeepLink) => {
    if (link.type === "session") return openSession(own, link.sessionID)
    const ctx = untrack(() => global.serverCtx(own))

    if (!ctx) return
    // A project that can't be added shows the server's error (`projects.add`); one that can opens in a new session.
    const project = await ctx.projects.add(link.directory)

    if (!project) return

    const prompt = link.type === "new-session" ? link.prompt : undefined

    await tabs.newDraft({ server: own, directory: project.worktree }, prompt)
  }

  // The app's own server first, then the others in list order; the first that has the session opens it.
  const openSession = async (own: ServerConnection.Key, sessionID: string) => {
    const others = untrack(() => servers.list)
      .map(ServerConnection.key)
      .filter((key) => key !== own)

    for (const key of [own, ...others]) {
      const api = untrack(() => global.serverCtx(key))?.sdk.api

      if (!api) continue

      const found = await api.session.get({ sessionID }).then(
        () => true,
        () => false,
      )

      if (found) return tabs.select(tabs.addSessionTab({ server: key, sessionId: sessionID }))
    }

    console.warn("[deep-links] no server has session", sessionID)
  }

  createEffect(() => {
    const event: DeepLinkEvent = ready() ? { type: "server.ready" } : { type: "server.lost" }
    untrack(() => dispatch(event))
  })

  const stop = platform.onDeepLinks?.((urls) => dispatch({ type: "links.received", urls }))

  if (stop) onCleanup(stop)
}

function DialogOpenDeepLink(props: { link: FolderDeepLink; onOpen: () => void }) {
  const dialog = useDialog()
  const language = useLanguage()
  const prompt = createMemo(() => promptPreview(props.link))

  const accept = () => {
    props.onOpen()
    dialog.close()
  }

  return (
    <Dialog fit>
      <DialogHeader>
        <DialogTitleGroup
          title={language.t("deepLink.open.title", { name: getFilename(props.link.directory) })}
          description={
            <div class="flex flex-col gap-2">
              <div>{language.t("deepLink.open.description")}</div>
              <div class="flex flex-col gap-1">
                <span class="text-11-regular text-v2-text-text-faint">{language.t("deepLink.open.folder")}</span>
                <code
                  dir="ltr"
                  class="block w-fit max-w-full rounded-[4px] bg-[color-mix(in_oklch,var(--v2-text-text-base)_8%,transparent)] px-1 py-0.5 font-mono text-xs font-medium leading-4 text-v2-text-text-base break-all"
                >
                  {props.link.directory}
                </code>
              </div>
              <Show when={prompt()}>
                {(text) => (
                  <div class="flex flex-col gap-1">
                    <span class="text-11-regular text-v2-text-text-faint">{language.t("deepLink.open.prompt")}</span>
                    <div
                      dir="auto"
                      class="line-clamp-4 w-full whitespace-pre-wrap break-words rounded-[4px] bg-[color-mix(in_oklch,var(--v2-text-text-base)_8%,transparent)] px-2 py-1 text-v2-text-text-base"
                    >
                      {text()}
                    </div>
                  </div>
                )}
              </Show>
              <div>{language.t("deepLink.open.warning")}</div>
            </div>
          }
        />
      </DialogHeader>
      <DialogFooter>
        {/* Cancel has focus, so a link can't open a folder on a stray Enter. */}
        <Button type="button" variant="neutral" autofocus onClick={() => dialog.close()}>
          {language.t("common.cancel")}
        </Button>
        <Button type="button" variant="contrast" onClick={accept}>
          {language.t("deepLink.open.button")}
        </Button>
      </DialogFooter>
    </Dialog>
  )
}
